//! Market workspace: a trading board. Watchlist tabs (with a TREND sparkline) on the left; a chart that follows the
//! selection, quote and depth, and open orders on the right; and a market status strip on top. `Tab` moves the pane
//! focus, `z` zooms a pane, `=` resizes dividers.

mod depth;
mod orders;
mod quote;
pub mod status;

use crate::cmd_market::{self, Wl};
use crate::feed::FeedMode;
use crate::instruments::{self, Instrument, exchange_name};
use crate::tui::chart::ChartPane;
use crate::tui::core::{Cx, JobDone, View, Ws};
use crate::tui::panes::{Board, Dir, Split};
use crate::tui::widgets::{self, compact, price, signed_money};
use crate::util::{self, Row};
use quote::{change_of, lpad, rpad};
use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use serde_json::Value;
use std::collections::{HashMap, HashSet, VecDeque};
use std::time::{Duration, Instant};

const FLASH: Duration = Duration::from_millis(600);
const HIST: usize = 120;
const STATUS_EVERY: Duration = Duration::from_secs(60);
const RESUB_EVERY: Duration = Duration::from_secs(45);
/// The chart follows the list selection only after it has rested this long.
const CHART_DEBOUNCE: Duration = Duration::from_millis(350);
/// Smallest terminal width that gets the board; narrower shows the watchlist alone.
const BOARD_MIN_WIDTH: u16 = 70;
/// From this width the open orders sit beside the depth; below it they sit under the watchlist (when tall enough).
const ORDERS_BESIDE_WIDTH: u16 = 120;
/// The chart needs this much height in the right column.
const CHART_MIN_HEIGHT: u16 = 18;

/// Board panes, in focus order.
const P_LIST: usize = 0;
const P_CHART: usize = 1;
const P_DEPTH: usize = 2;
const P_ORDERS: usize = 3;

/// (alias for App::resolve, display name, exchange, token). Tokens are the fallback when resolving fails.
const INDICES: [(&str, &str, u8, u64); 7] = [
    ("NIFTY", "Nifty 50", instruments::NSE, 26000),
    ("BANKNIFTY", "Nifty Bank", instruments::NSE, 26009),
    ("FINNIFTY", "Nifty Fin Service", instruments::NSE, 26037),
    ("MIDCPNIFTY", "Nifty Midcap Select", instruments::NSE, 26074),
    ("SENSEX", "Sensex", instruments::BSE, 1),
    ("BANKEX", "Bankex", instruments::BSE, 12),
    ("INDIAVIX", "India VIX", instruments::NSE, 26017),
];

fn index_inst(name: &str, ex: u8, token: u64) -> Instrument {
    Instrument {
        exchange: ex,
        exchange_name: format!("{}_INDICES", exchange_name(ex)),
        token,
        trading_symbol: name.to_string(),
        symbol: name.to_string(),
        name: name.to_string(),
        instrument_type: "INDEX".into(),
        segment: None,
        expiry: None,
        strike: None,
        option_type: None,
        lot_size: 1,
        tick_size: 0.05,
        freeze_qty: None,
        underlying_token: None,
        is_index: true,
        isin: None,
        is_tradable: Some(false),
        alternate_token: None,
        dpr: None,
        surveillance: None,
        trading_unit_factor: None,
        agri: false,
        mtf_eligible: None,
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Indices,
    Local,
    Server,
}

struct Tab {
    name: String,
    kind: Kind,
    items: Vec<Instrument>,
    sel: usize,
    off: usize,
}

struct Flash {
    last: f64,
    at: Option<Instant>,
    up: bool,
}

pub struct MarketView {
    tabs: Vec<Tab>,
    active: usize,
    board: Board,
    chart: ChartPane,
    orders: orders::OrdersPane,
    /// Instrument the chart should show once the selection has rested, and when.
    chart_next: Option<(Instrument, Instant)>,
    /// How many times the chart was pointed at a new instrument (tests).
    chart_loads: u32,
    /// Which panes the last render had room for (before zoom).
    visible: [bool; 4],
    hist: HashMap<(u8, u32), VecDeque<f64>>,
    flash: HashMap<(u8, u32), Flash>,
    keys: HashSet<(u8, u32)>,
    wl_seq: u64,
    idx_seq: u64,
    status_seq: u64,
    add_seq: u64,
    wl_loading: bool,
    wl_at: Option<Instant>,
    status: Option<Vec<status::ExStatus>>,
    status_failed: bool,
    status_at: Option<Instant>,
    sub_at: Instant,
    input: Option<String>,
    resolving: bool,
    // Layout remembered from the last render, for the mouse.
    left_rect: Rect,
    rows_rect: Rect,
    tabs_y: u16,
    tab_hits: Vec<(u16, u16, usize)>,
    /// Pane rects of the last render (after zoom; `Rect::ZERO` when hidden): list, chart, depth, orders.
    rects: [Rect; 4],
    page: usize,
}

fn key_of(i: &Instrument) -> (u8, u32) {
    (i.exchange, i.token as u32)
}

impl MarketView {
    pub fn new() -> Self {
        let indices: Vec<Instrument> = INDICES.iter().map(|(_, n, ex, tok)| index_inst(n, *ex, *tok)).collect();
        let mut v = MarketView {
            tabs: vec![
                Tab { name: "Indices".into(), kind: Kind::Indices, items: indices, sel: 0, off: 0 },
                Tab { name: "My list".into(), kind: Kind::Local, items: load_my_list(), sel: 0, off: 0 },
            ],
            active: 0,
            board: Board::new(
                4,
                vec![
                    Split::new("market.main", Dir::H, 52),
                    Split::new("market.right", Dir::V, 60),
                    Split::new("market.bottom", Dir::H, 50),
                    Split::new("market.left", Dir::V, 68),
                ],
            ),
            chart: ChartPane::new("market", "chart").titled("Chart"),
            orders: orders::OrdersPane::default(),
            chart_next: None,
            chart_loads: 0,
            visible: [true, false, false, false],
            hist: HashMap::new(),
            flash: HashMap::new(),
            keys: HashSet::new(),
            wl_seq: 0,
            idx_seq: 0,
            status_seq: 0,
            add_seq: 0,
            wl_loading: false,
            wl_at: None,
            status: None,
            status_failed: false,
            status_at: None,
            sub_at: Instant::now(),
            input: None,
            resolving: false,
            left_rect: Rect::default(),
            rows_rect: Rect::default(),
            tabs_y: 0,
            tab_hits: vec![],
            rects: [Rect::ZERO; 4],
            page: 10,
        };
        v.rebuild_keys();
        v
    }

    fn rebuild_keys(&mut self) {
        self.keys = self.tabs.iter().flat_map(|t| t.items.iter().map(key_of)).collect();
    }

    fn cur(&self) -> &Tab {
        &self.tabs[self.active.min(self.tabs.len() - 1)]
    }
    fn cur_mut(&mut self) -> &mut Tab {
        let i = self.active.min(self.tabs.len() - 1);
        &mut self.tabs[i]
    }

    fn sel_inst(&self) -> Option<Instrument> {
        let t = self.cur();
        t.items.get(t.sel).cloned()
    }

    /// Subscribe everything on screen (idempotent) and the selected symbol with depth.
    fn subscribe(&mut self, cx: &mut Cx) {
        for i in &self.cur().items {
            cx.feed.sub_inst(i, FeedMode::MarketData);
        }
        self.selection_changed(cx);
        self.sub_at = Instant::now();
    }

    fn selection_changed(&mut self, cx: &mut Cx) {
        if let Some(i) = self.sel_inst() {
            if !i.is_index {
                cx.feed.sub_inst(&i, FeedMode::SnapQuote);
            }
            if let Some(l) = cx.ltp(&i) {
                let h = self.hist.entry(key_of(&i)).or_default();
                if h.is_empty() {
                    h.push_back(l);
                }
            }
            self.chart_follow(i, Instant::now());
        }
    }

    /// Queue the chart for `inst`. Each new selection restarts the wait, so scrolling the list loads one history
    /// (for the row it stops on), not one per row.
    fn chart_follow(&mut self, inst: Instrument, now: Instant) {
        let k = key_of(&inst);
        if self.chart.instrument().map(key_of) == Some(k) {
            self.chart_next = None;
        } else if self.chart_next.as_ref().map(|(i, _)| key_of(i)) != Some(k) {
            self.chart_next = Some((inst, now + CHART_DEBOUNCE));
        }
    }

    /// Point the chart at the queued instrument once its wait is over (`now` is passed in for tests).
    fn settle_chart(&mut self, now: Instant, cx: &mut Cx) {
        if self.chart_next.as_ref().is_some_and(|(_, due)| now >= *due)
            && let Some((inst, _)) = self.chart_next.take()
        {
            self.chart_to(inst, cx);
        }
    }

    fn chart_to(&mut self, inst: Instrument, cx: &mut Cx) {
        self.chart_next = None;
        self.chart_loads += 1;
        self.chart.set_instrument(inst, cx);
    }

    fn load_all(&mut self, cx: &mut Cx) {
        self.load_watchlists(cx);
        self.load_indices(cx);
        self.load_status(cx);
    }

    fn load_watchlists(&mut self, cx: &mut Cx) {
        self.wl_seq += 1;
        self.wl_loading = true;
        cx.jobs.spawn("market", format!("wl:{}", self.wl_seq), cmd_market::watchlists);
    }

    fn load_indices(&mut self, cx: &mut Cx) {
        self.idx_seq += 1;
        cx.jobs.spawn("market", format!("idx:{}", self.idx_seq), |app| {
            let mut out: Vec<(usize, Instrument)> = vec![];
            for (n, (alias, ..)) in INDICES.iter().enumerate() {
                if let Ok(i) = app.resolve(alias) {
                    out.push((n, i));
                }
            }
            Ok(out)
        });
    }

    fn load_status(&mut self, cx: &mut Cx) {
        self.status_seq += 1;
        self.status_at = Some(Instant::now());
        cx.jobs.spawn("market", format!("status:{}", self.status_seq), |app| app.session_rows());
    }

    fn move_sel(&mut self, delta: isize, cx: &mut Cx) {
        let t = self.cur_mut();
        if t.items.is_empty() {
            return;
        }
        let max = t.items.len() - 1;
        let n = (t.sel as isize + delta).clamp(0, max as isize) as usize;
        if n != t.sel {
            t.sel = n;
            self.selection_changed(cx);
        }
    }

    fn set_sel(&mut self, n: usize, cx: &mut Cx) {
        let t = self.cur_mut();
        let n = n.min(t.items.len().saturating_sub(1));
        if n != t.sel {
            t.sel = n;
            self.selection_changed(cx);
        }
    }

    fn switch_tab(&mut self, n: usize, cx: &mut Cx) {
        if n < self.tabs.len() && n != self.active {
            self.active = n;
            self.subscribe(cx);
        }
    }

    fn cycle_tab(&mut self, dir: isize, cx: &mut Cx) {
        let n = self.tabs.len() as isize;
        let next = (self.active as isize + dir).rem_euclid(n) as usize;
        self.switch_tab(next, cx);
    }

    fn add_local(&mut self, inst: Instrument, cx: &mut Cx) {
        let k = key_of(&inst);
        let tab = &mut self.tabs[1];
        let pos = match tab.items.iter().position(|i| key_of(i) == k) {
            Some(p) => p,
            None => {
                tab.items.push(inst);
                tab.items.len() - 1
            }
        };
        tab.sel = pos;
        save_my_list(&tab.items);
        self.active = 1;
        self.rebuild_keys();
        self.subscribe(cx);
    }

    fn apply_watchlists(&mut self, lists: Vec<Wl>) {
        let prev: HashMap<String, usize> = self.tabs.iter().filter(|t| t.kind == Kind::Server).map(|t| (t.name.clone(), t.sel)).collect();
        let active_name = self.cur().name.clone();
        let active_kind = self.cur().kind;
        self.tabs.truncate(2);
        for w in lists {
            let items: Vec<Instrument> = w.stocks.into_iter().map(|(_, i)| i).collect();
            let sel = prev.get(&w.name).copied().unwrap_or(0).min(items.len().saturating_sub(1));
            let name = if w.name.is_empty() { "Watchlist".to_string() } else { w.name };
            self.tabs.push(Tab { name, kind: Kind::Server, items, sel, off: 0 });
        }
        self.active =
            if active_kind == Kind::Server { self.tabs.iter().position(|t| t.name == active_name).unwrap_or(0) } else { self.active.min(self.tabs.len() - 1) };
        self.rebuild_keys();
    }

    fn apply_indices(&mut self, found: Vec<(usize, Instrument)>) {
        let t = &mut self.tabs[0];
        for (n, i) in found {
            if let Some(slot) = t.items.get_mut(n) {
                *slot = i;
            }
        }
        self.rebuild_keys();
    }

    fn submit_input(&mut self, cx: &mut Cx) {
        let Some(text) = self.input.take() else { return };
        let text = text.trim().to_string();
        if text.is_empty() || self.resolving {
            return;
        }
        self.resolving = true;
        self.add_seq += 1;
        cx.jobs.spawn("market", format!("add:{}", self.add_seq), move |app| app.resolve(&text));
    }

    fn remove_selected(&mut self, cx: &mut Cx) {
        if self.cur().kind != Kind::Local {
            cx.info(if self.cur().kind == Kind::Indices {
                "The Indices list is built in"
            } else {
                "Server watchlists are read-only here: use `pf watchlist remove`"
            });
            return;
        }
        let t = self.cur_mut();
        if t.sel < t.items.len() {
            t.items.remove(t.sel);
            t.sel = t.sel.min(t.items.len().saturating_sub(1));
            save_my_list(&t.items);
        }
        self.rebuild_keys();
        self.selection_changed(cx);
    }

    fn handle_input_key(&mut self, key: KeyEvent, cx: &mut Cx) {
        match key.code {
            KeyCode::Esc => self.input = None,
            KeyCode::Enter => self.submit_input(cx),
            KeyCode::Backspace => {
                if let Some(s) = self.input.as_mut() {
                    s.pop();
                }
            }
            KeyCode::Char(c) if !key.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) => {
                if let Some(s) = self.input.as_mut()
                    && s.chars().count() < 40
                {
                    s.push(c);
                }
            }
            _ => {}
        }
    }
}

impl Default for MarketView {
    fn default() -> Self {
        Self::new()
    }
}

impl View for MarketView {
    fn id(&self) -> &'static str {
        "market"
    }

    fn on_show(&mut self, cx: &mut Cx) {
        self.subscribe(cx);
        if self.status_at.is_none() && cx.account.is_some() {
            self.load_all(cx);
            self.orders.load(cx);
        }
        // First visit: no wait, the chart shows the selection at once.
        if self.chart.instrument().is_none()
            && cx.account.is_some()
            && let Some(i) = self.sel_inst()
        {
            self.chart_to(i, cx);
        }
    }

    fn on_session(&mut self, cx: &mut Cx) {
        self.load_all(cx);
        self.orders.load(cx);
        self.subscribe(cx);
        match self.sel_inst() {
            Some(i) => self.chart_to(i, cx),
            None => self.chart.on_session(cx),
        }
    }

    fn focus(&mut self, inst: Instrument, cx: &mut Cx) {
        let k = key_of(&inst);
        for n in 0..self.tabs.len() {
            if let Some(p) = self.tabs[n].items.iter().position(|i| key_of(i) == k) {
                self.active = n;
                self.tabs[n].sel = p;
                self.subscribe(cx);
                return;
            }
        }
        self.add_local(inst, cx);
    }

    fn captures_input(&self) -> bool {
        self.input.is_some()
    }

    fn on_key(&mut self, key: KeyEvent, cx: &mut Cx) -> bool {
        if self.input.is_some() {
            self.handle_input_key(key, cx);
            return true;
        }
        if key.modifiers.contains(KeyModifiers::CONTROL) {
            return false;
        }
        self.settle_chart(Instant::now(), cx);
        if self.board.on_key(key) {
            return true;
        }
        match key.code {
            KeyCode::Tab => {
                self.cycle_pane(1);
                return true;
            }
            KeyCode::BackTab => {
                self.cycle_pane(-1);
                return true;
            }
            _ => {}
        }
        let inst = self.sel_inst();
        match self.board.focus {
            P_CHART if self.chart.on_key(key, cx) => return true,
            P_ORDERS if self.orders.on_key(key, inst.as_ref(), cx) => return true,
            _ => {}
        }
        let page = self.page.max(1) as isize;
        match key.code {
            KeyCode::Up | KeyCode::Char('k') => self.move_sel(-1, cx),
            KeyCode::Down | KeyCode::Char('j') => self.move_sel(1, cx),
            KeyCode::PageUp => self.move_sel(-page, cx),
            KeyCode::PageDown => self.move_sel(page, cx),
            KeyCode::Home | KeyCode::Char('g') => self.set_sel(0, cx),
            KeyCode::End | KeyCode::Char('G') => self.set_sel(usize::MAX, cx),
            KeyCode::Left | KeyCode::Char('[') => self.cycle_tab(-1, cx),
            KeyCode::Right | KeyCode::Char(']') => self.cycle_tab(1, cx),
            // h / l scroll the chart while it has focus; elsewhere they change the list.
            KeyCode::Char('h') if self.board.focus != P_CHART => self.cycle_tab(-1, cx),
            KeyCode::Char('l') if self.board.focus != P_CHART => self.cycle_tab(1, cx),
            KeyCode::Enter => {
                if let Some(i) = inst {
                    cx.goto(Ws::Chart, Some(i));
                }
            }
            KeyCode::Char('a') => {
                if self.resolving {
                    cx.info("Still resolving the last symbol");
                } else {
                    self.input = Some(String::new());
                }
            }
            KeyCode::Char('d') | KeyCode::Delete => self.remove_selected(cx),
            KeyCode::Char('r') => {
                self.load_all(cx);
                self.orders.load(cx);
                self.subscribe(cx);
                cx.info("Refreshing market data");
            }
            _ => return false,
        }
        true
    }

    fn on_mouse(&mut self, m: MouseEvent, _area: Rect, cx: &mut Cx) -> bool {
        self.settle_chart(Instant::now(), cx);
        if self.board.on_mouse(m) {
            return true;
        }
        let at = (m.column, m.row).into();
        let inside = |r: Rect| r.contains(at);
        let inst = self.sel_inst();
        if matches!(m.kind, MouseEventKind::Down(MouseButton::Left))
            && let Some(p) = self.rects.iter().position(|r| inside(*r))
        {
            self.board.focus = p;
        }
        if inside(self.rects[P_CHART]) {
            return self.chart.on_mouse(m, cx) || matches!(m.kind, MouseEventKind::Down(_));
        }
        if inside(self.rects[P_ORDERS]) {
            match m.kind {
                MouseEventKind::ScrollDown => self.orders.scroll(1, inst.as_ref()),
                MouseEventKind::ScrollUp => self.orders.scroll(-1, inst.as_ref()),
                MouseEventKind::Down(MouseButton::Left) => {}
                _ => return false,
            }
            return true;
        }
        match m.kind {
            MouseEventKind::ScrollDown if inside(self.left_rect) => self.move_sel(3, cx),
            MouseEventKind::ScrollUp if inside(self.left_rect) => self.move_sel(-3, cx),
            MouseEventKind::Down(MouseButton::Left) => {
                if inside(self.left_rect) {
                    if m.row == self.tabs_y {
                        let hit = self.tab_hits.iter().find(|(a, b, _)| m.column >= *a && m.column < *b).map(|h| h.2);
                        if let Some(n) = hit {
                            self.switch_tab(n, cx);
                        }
                    } else if inside(self.rows_rect) {
                        let n = self.cur().off + (m.row - self.rows_rect.y) as usize;
                        if n < self.cur().items.len() {
                            self.set_sel(n, cx);
                        }
                    }
                } else if !inside(self.rects[P_DEPTH]) {
                    return false;
                }
            }
            _ => return false,
        }
        true
    }

    fn on_job(&mut self, done: JobDone, cx: &mut Cx) {
        if self.chart.owns(&done) {
            self.chart.on_job(done, cx);
            return;
        }
        if orders::OrdersPane::owns(&done) {
            self.orders.on_job(done, cx);
            return;
        }
        let tag = done.tag.clone();
        let (kind, seq) = tag.split_once(':').map(|(k, s)| (k.to_string(), s.parse::<u64>().unwrap_or(0))).unwrap_or_default();
        match kind.as_str() {
            "wl" => {
                if seq != self.wl_seq {
                    return;
                }
                self.wl_loading = false;
                match done.take::<Vec<Wl>>() {
                    Ok(lists) => {
                        self.wl_at = Some(Instant::now());
                        self.apply_watchlists(lists);
                        self.subscribe(cx);
                    }
                    Err(e) => cx.err(&e),
                }
            }
            "idx" => {
                if seq != self.idx_seq {
                    return;
                }
                if let Ok(found) = done.take::<Vec<(usize, Instrument)>>() {
                    self.apply_indices(found);
                    self.subscribe(cx);
                }
            }
            "status" => {
                if seq != self.status_seq {
                    return;
                }
                match done.take::<Vec<Row>>() {
                    Ok(rows) => {
                        self.status = Some(status::compute(&rows, util::now_ms()));
                        self.status_failed = false;
                    }
                    Err(_) => self.status_failed = true,
                }
            }
            "add" => {
                if seq != self.add_seq {
                    return;
                }
                self.resolving = false;
                match done.take::<Instrument>() {
                    Ok(i) => {
                        cx.success(format!("Added {}", i.id()));
                        self.add_local(i, cx);
                    }
                    Err(e) => cx.err(&e),
                }
            }
            _ => {}
        }
    }

    fn on_user(&mut self, kind: &str, _payload: &Value, cx: &mut Cx) {
        self.orders.on_user(kind, cx);
    }

    fn on_tick(&mut self, exchange: u8, token: u32, cx: &mut Cx) {
        self.chart.on_tick(exchange, token, cx);
        self.settle_chart(Instant::now(), cx);
        let key = (exchange, token);
        if !self.keys.contains(&key) {
            return;
        }
        let Some(ltp) = cx.ticks.get(&key).and_then(|t| t.ltp) else { return };
        let h = self.hist.entry(key).or_default();
        h.push_back(ltp);
        while h.len() > HIST {
            h.pop_front();
        }
        match self.flash.get_mut(&key) {
            Some(f) => {
                if ltp != f.last {
                    f.up = ltp > f.last;
                    f.at = Some(Instant::now());
                    f.last = ltp;
                }
            }
            None => {
                self.flash.insert(key, Flash { last: ltp, at: None, up: true });
            }
        }
    }

    fn on_second(&mut self, cx: &mut Cx) {
        self.chart.on_second(cx);
        self.settle_chart(Instant::now(), cx);
        if cx.account.is_none() {
            return;
        }
        if self.status_at.map(|t| t.elapsed() >= STATUS_EVERY).unwrap_or(false) {
            self.load_status(cx);
        }
        if self.sub_at.elapsed() >= RESUB_EVERY {
            self.subscribe(cx);
        }
    }

    fn selected(&self) -> Option<Instrument> {
        self.sel_inst()
    }

    fn hints(&self) -> Vec<(&'static str, &'static str)> {
        if self.input.is_some() {
            return vec![("Enter", "add"), ("Esc", "cancel")];
        }
        let mut h = match self.board.focus {
            P_CHART => self.chart.hints(),
            P_ORDERS => vec![("↑↓", "scroll"), ("f", "this symbol / all"), ("Enter", "orders")],
            P_DEPTH => vec![("↑↓", "symbol"), ("Enter", "chart")],
            _ => vec![("↑↓", "move"), ("Enter", "chart"), ("[ ]", "list"), ("a", "add"), ("d", "remove")],
        };
        h.extend([("b/s", "trade"), ("Tab", "pane"), ("r", "refresh")]);
        h.extend(Board::HINTS);
        h
    }

    fn render(&mut self, f: &mut Frame, area: Rect, cx: &Cx) {
        let t = &cx.theme;
        if area.width < 4 || area.height < 3 {
            return;
        }
        let [strip, body] = Layout::vertical([Constraint::Length(1), Constraint::Min(1)]).areas(area);
        status::render(f, strip, t, self.status.as_deref(), self.status_failed);

        let inst = self.sel_inst();
        let [list, chart, depth, orders] = self.layout(body);
        self.rects = [list, chart, depth, orders];
        if list.width > 0 {
            self.render_list(f, list, cx);
        } else {
            self.left_rect = Rect::ZERO;
            self.rows_rect = Rect::ZERO;
            self.tab_hits.clear();
        }
        if chart.width > 0 {
            self.chart.render(f, chart, cx, self.board.is_focused(P_CHART));
        }
        if depth.width > 0 {
            depth::render(f, depth, cx, inst.as_ref(), self.board.is_focused(P_DEPTH));
        }
        if orders.width > 0 {
            self.orders.render(f, orders, cx, inst.as_ref(), self.board.is_focused(P_ORDERS));
        }
        self.board.render_dividers(f, cx);
    }
}

impl MarketView {
    /// Next pane that has room (hidden panes are skipped). With a pane zoomed, Tab still moves on.
    fn cycle_pane(&mut self, dir: isize) {
        for _ in 0..self.board.panes {
            if dir > 0 {
                self.board.next_pane();
            } else {
                self.board.prev_pane();
            }
            if self.visible[self.board.focus] {
                return;
            }
        }
    }

    /// Split `body` into the pane rects [list, chart, depth, orders] and remember which panes fit.
    fn layout(&mut self, body: Rect) -> [Rect; 4] {
        let (mut list, mut chart, mut depth, mut orders) = (body, Rect::ZERO, Rect::ZERO, Rect::ZERO);
        let (mut main_r, mut right_r, mut bottom_r, mut left_r) = (Rect::ZERO, Rect::ZERO, Rect::ZERO, Rect::ZERO);
        if body.width >= BOARD_MIN_WIDTH {
            let [l, r] = self.board.split(0, body);
            list = l;
            main_r = body;
            let bottom = if r.height >= CHART_MIN_HEIGHT {
                right_r = r;
                let [c, b] = self.board.split(1, r);
                chart = c;
                b
            } else {
                r
            };
            if body.width >= ORDERS_BESIDE_WIDTH {
                bottom_r = bottom;
                let [d, o] = self.board.split(2, bottom);
                depth = d;
                orders = o;
            } else {
                depth = bottom;
                if l.height >= 24 {
                    left_r = l;
                    let [a, o] = self.board.split(3, l);
                    list = a;
                    orders = o;
                }
            }
        }
        // Splits that are not on screen must not catch the mouse.
        for (i, r) in [(0, main_r), (1, right_r), (2, bottom_r), (3, left_r)] {
            if r == Rect::ZERO {
                self.board.split(i, Rect::ZERO);
            }
        }
        self.visible = [list.width > 0, chart.width > 0, depth.width > 0, orders.width > 0];
        if !self.visible[self.board.focus] {
            self.board.focus = P_LIST;
        }
        self.board.zoomed(body, [list, chart, depth, orders])
    }
}

/* ------------------------------------------------------------------ watchlist panel */

struct Cols {
    sym: usize,
    badge: bool,
    pct: bool,
    chg: bool,
    high: bool,
    low: bool,
    vol: bool,
    trend: bool,
}

const W_LTP: usize = 10;
const W_PCT: usize = 8;
const W_CHG: usize = 9;
const W_X: usize = 10;
const W_VOL: usize = 7;
const W_TREND: usize = 8;
const MIN_SYM: usize = 10;

/// Columns that fit in `avail` cells. LTP and CHG% always stay (CHG% goes only on very narrow lists); the rest are
/// added by priority: CHG, VOL, TREND, HIGH, LOW. The symbol column takes what is left and is never below `MIN_SYM`.
fn plan_cols(avail: usize) -> Cols {
    let mut c = Cols { sym: 0, badge: false, pct: true, chg: false, high: false, low: false, vol: false, trend: false };
    let mut used = W_LTP + W_PCT + 2;
    type SetCol = fn(&mut Cols);
    let steps: [(usize, SetCol); 5] = [
        (W_CHG + 1, |c| c.chg = true),
        (W_VOL + 1, |c| c.vol = true),
        (W_TREND + 1, |c| c.trend = true),
        (W_X + 1, |c| c.high = true),
        (W_X + 1, |c| c.low = true),
    ];
    for (w, set) in steps {
        if avail >= used + w + MIN_SYM {
            used += w;
            set(&mut c);
        }
    }
    if avail < used + MIN_SYM {
        c.pct = false;
        used -= W_PCT + 1;
    }
    c.sym = avail.saturating_sub(used);
    c.badge = c.sym >= 14;
    c
}

/// A sparkline of the last ticks, `w` cells wide: (text, rising). Needs two ticks; the text is padded to `w`.
fn spark(data: &VecDeque<f64>, w: usize) -> Option<(String, bool)> {
    const BARS: [char; 8] = ['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];
    if data.len() < 2 || w == 0 {
        return None;
    }
    let n = data.len();
    // One cell per tick when there are few; otherwise the last tick of each of `w` equal slices.
    let pts: Vec<f64> = if n <= w { data.iter().copied().collect() } else { (0..w).map(|i| data[((i + 1) * n / w).max(1) - 1]).collect() };
    let (mn, mx) = pts.iter().fold((f64::MAX, f64::MIN), |(a, b), v| (a.min(*v), b.max(*v)));
    let mut text: String =
        pts.iter().map(|v| if (mx - mn).abs() < f64::EPSILON { BARS[3] } else { BARS[(((v - mn) / (mx - mn)) * 7.0).round() as usize] }).collect();
    text.extend(std::iter::repeat_n(' ', w - pts.len()));
    Some((text, data.back() >= data.front()))
}

fn dash(w: usize) -> String {
    rpad("–", w)
}

impl MarketView {
    fn render_list(&mut self, f: &mut Frame, area: Rect, cx: &Cx) {
        let t = &cx.theme;
        let focused = self.board.is_focused(P_LIST);
        self.left_rect = area;
        let n = self.cur().items.len();
        let mut note = format!("{n} symbols");
        if self.wl_loading {
            note = format!("{} loading watchlists", widgets::spinner(cx.frame));
        } else if self.cur().kind == Kind::Server
            && let Some(at) = self.wl_at
        {
            note = format!("{n} symbols · updated {}s ago", at.elapsed().as_secs());
        }
        if self.resolving {
            note = format!("{} resolving symbol", widgets::spinner(cx.frame));
        }
        let b = widgets::panel_note(t, "Watchlist", note, focused);
        let inner = b.inner(area);
        f.render_widget(b, area);
        self.rows_rect = Rect::default();
        self.tab_hits.clear();
        if inner.height < 3 || inner.width < 20 {
            return;
        }

        // Tabs row.
        self.tabs_y = inner.y;
        let tabs_area = Rect { height: 1, ..inner };
        let avail = inner.width as usize;
        let widths: Vec<usize> = self.tabs.iter().map(|t| t.name.chars().count() + 3).collect();
        let mut start = 0;
        while start < self.active && widths[start..=self.active].iter().sum::<usize>() > avail.saturating_sub(2) {
            start += 1;
        }
        let mut spans: Vec<Span> = vec![];
        let mut x = inner.x;
        for i in start..self.tabs.len() {
            let w = widths[i] as u16;
            if x + w > inner.x + inner.width {
                spans.push(Span::styled("›", t.muted()));
                break;
            }
            let label = format!(" {} ", self.tabs[i].name);
            let style = if i == self.active {
                if focused {
                    Style::new().fg(t.on_accent).bg(t.accent).add_modifier(Modifier::BOLD)
                } else {
                    Style::new().fg(t.fg).bg(t.surface2).add_modifier(Modifier::BOLD)
                }
            } else {
                t.muted()
            };
            spans.push(Span::styled(label, style));
            spans.push(Span::raw(" "));
            self.tab_hits.push((x, x + w, i));
            x += w;
        }
        f.render_widget(Paragraph::new(Line::from(spans)), tabs_area);

        // Header.
        let cols = plan_cols(avail);
        let hdr_area = Rect { y: inner.y + 1, height: 1, ..inner };
        let mut h = lpad("SYMBOL", cols.sym);
        h.push_str(&format!(" {}", rpad("LTP", W_LTP)));
        for (on, label, w) in [(cols.pct, "CHG%", W_PCT), (cols.chg, "CHG", W_CHG), (cols.high, "HIGH", W_X), (cols.low, "LOW", W_X), (cols.vol, "VOL", W_VOL)]
        {
            if on {
                h.push_str(&format!(" {}", rpad(label, w)));
            }
        }
        if cols.trend {
            h.push_str(&format!(" {}", lpad("TREND", W_TREND)));
        }
        f.render_widget(Paragraph::new(Span::styled(lpad(&h, avail), t.header())), hdr_area);

        // Rows (+ input line at the bottom while adding).
        let input_h = if self.input.is_some() { 1 } else { 0 };
        let rows_h = inner.height.saturating_sub(2 + input_h);
        let rows_area = Rect { y: inner.y + 2, height: rows_h, ..inner };
        self.rows_rect = rows_area;
        self.page = rows_h.max(1) as usize;
        let h = rows_h as usize;
        {
            let tab = self.cur_mut();
            if tab.items.is_empty() {
                tab.off = 0;
            } else {
                tab.sel = tab.sel.min(tab.items.len() - 1);
                if h > 0 {
                    if tab.sel < tab.off {
                        tab.off = tab.sel;
                    } else if tab.sel >= tab.off + h {
                        tab.off = tab.sel + 1 - h;
                    }
                    tab.off = tab.off.min(tab.items.len().saturating_sub(h));
                }
            }
        }
        let tab = self.cur();
        if tab.items.is_empty() {
            let msg = match tab.kind {
                Kind::Local => "Nothing here yet. Press a to add a symbol.",
                Kind::Server => "This watchlist is empty",
                Kind::Indices => "No indices",
            };
            widgets::empty(f, rows_area, t, msg);
        } else {
            let now = Instant::now();
            let lines: Vec<Line> =
                tab.items.iter().enumerate().skip(tab.off).take(h).map(|(i, inst)| self.row_line(cx, inst, &cols, i == tab.sel, now)).collect();
            f.render_widget(Paragraph::new(lines), rows_area);
        }
        if let Some(text) = &self.input {
            let r = Rect { y: inner.y + inner.height - 1, height: 1, ..inner };
            let line = Line::from(vec![
                Span::styled(" Add symbol ", Style::new().fg(t.on_accent).bg(t.accent).add_modifier(Modifier::BOLD)),
                Span::raw(" "),
                Span::styled(text.clone(), t.bold()),
                Span::styled("▏", t.accent()),
                Span::styled("   e.g. TCS, NSE:INFY, NIFTY", t.faint()),
            ]);
            f.render_widget(Paragraph::new(line).style(Style::new().bg(t.surface)), r);
        }
    }

    fn row_line(&self, cx: &Cx, inst: &Instrument, cols: &Cols, selected: bool, now: Instant) -> Line<'static> {
        let t = &cx.theme;
        let tk = cx.tick_of(inst);
        let mut spans: Vec<Span<'static>> = vec![];
        let label = inst.label();
        if cols.badge {
            let lw = cols.sym.saturating_sub(4);
            spans.push(Span::styled(lpad(&label, lw), t.bold()));
            spans.push(Span::styled(format!(" {}", lpad(exchange_name(inst.exchange), 3)), t.faint()));
        } else {
            spans.push(Span::styled(lpad(&label, cols.sym), t.bold()));
        }
        spans.push(Span::raw(" "));
        let ltp = tk.and_then(|k| k.ltp).filter(|x| *x != 0.0);
        let mut ltp_style = t.bold();
        if let (Some(_), Some(fl)) = (ltp, self.flash.get(&key_of(inst)))
            && let Some(at) = fl.at
            && now.duration_since(at) < FLASH
        {
            ltp_style = ltp_style.bg(if fl.up { t.flash_up } else { t.flash_down });
        }
        match ltp {
            Some(l) => spans.push(Span::styled(rpad(&price(l, inst.tick_size), W_LTP), ltp_style)),
            None => spans.push(Span::styled(dash(W_LTP), t.faint())),
        }
        let chg = tk.and_then(change_of);
        if cols.pct {
            match chg {
                Some((c, p)) => spans.push(Span::styled(format!(" {}", rpad(&widgets::pct(p), W_PCT)), t.signed(c))),
                None => spans.push(Span::styled(format!(" {}", dash(W_PCT)), t.faint())),
            }
        }
        if cols.chg {
            match chg {
                Some((c, _)) => spans.push(Span::styled(format!(" {}", rpad(&signed_money(c), W_CHG)), t.signed(c))),
                None => spans.push(Span::styled(format!(" {}", dash(W_CHG)), t.faint())),
            }
        }
        let px = |v: Option<f64>| v.filter(|x| *x != 0.0).map(|x| price(x, inst.tick_size));
        let mut extra = |on: bool, v: Option<String>, w: usize, st: Style| {
            if on {
                spans.push(match v {
                    Some(s) => Span::styled(format!(" {}", rpad(&s, w)), st),
                    None => Span::styled(format!(" {}", dash(w)), t.faint()),
                });
            }
        };
        extra(cols.high, px(tk.and_then(|k| k.high)), W_X, t.base());
        extra(cols.low, px(tk.and_then(|k| k.low)), W_X, t.base());
        let vol = if inst.is_index { None } else { tk.and_then(|k| k.volume).filter(|v| *v > 0).map(|v| compact(v as f64)) };
        extra(cols.vol, vol, W_VOL, t.muted());
        if cols.trend {
            match self.hist.get(&key_of(inst)).and_then(|h| spark(h, W_TREND)) {
                Some((text, up)) => spans.push(Span::styled(format!(" {text}"), Style::new().fg(if up { t.up } else { t.down }))),
                None => spans.push(Span::styled(format!(" {}", lpad("–", W_TREND)), t.faint())),
            }
        }
        let line = Line::from(spans);
        if selected { line.style(t.selected()) } else { line }
    }
}

/* ------------------------------------------------------------------ "My list" on disk */

/// `<config dir>/tui-mylist.json`: the instruments of the local "My list" tab (no secrets).
fn my_list_path() -> std::path::PathBuf {
    crate::config::config_dir().join("tui-mylist.json")
}

fn load_my_list() -> Vec<Instrument> {
    if cfg!(test) {
        return vec![];
    }
    std::fs::read(my_list_path()).ok().and_then(|b| serde_json::from_slice::<Vec<Instrument>>(&b).ok()).unwrap_or_default()
}

/// Written atomically (temp file + rename); failures are ignored (the list still works for this session).
fn save_my_list(items: &[Instrument]) {
    if cfg!(test) {
        return;
    }
    let path = my_list_path();
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Ok(json) = serde_json::to_vec_pretty(items) {
        let tmp = path.with_extension("json.tmp");
        if std::fs::write(&tmp, json).is_ok() {
            let _ = std::fs::rename(&tmp, &path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::feed::{Level, Tick};
    use crate::tui::widgets::{snapshot, test_cx};

    fn stock(token: u64, sym: &str) -> Instrument {
        let mut i = index_inst(sym, instruments::NSE, token);
        i.is_index = false;
        i.instrument_type = "EQ".into();
        i.trading_symbol = format!("{sym}-EQ");
        i.exchange_name = "NSE".into();
        i.isin = Some("INE002A01018".into());
        i
    }

    fn tick(ex: u8, token: u32, ltp: f64, prev: f64) -> Tick {
        Tick {
            kind: "marketdata",
            exchange: ex,
            token,
            time: util::now_ms() - 3000,
            ltp: Some(ltp),
            change: Some(ltp - prev),
            prev_close: Some(prev),
            open: Some(prev + 1.0),
            high: Some(ltp + 5.0),
            low: Some(ltp - 7.0),
            volume: Some(1_234_567),
            avg_price: Some(ltp - 1.0),
            bid: Some(ltp - 0.05),
            ask: Some(ltp + 0.05),
            total_buy_qty: Some(520_000.0),
            total_sell_qty: Some(380_000.0),
            high52: Some(ltp + 400.0),
            low52: Some(ltp - 600.0),
            upper_circuit: Some(ltp * 1.1),
            lower_circuit: Some(ltp * 0.9),
            bids: (0..5).map(|n| Level { price: ltp - 0.05 * (n as f64 + 1.0), qty: 100 + n * 450, orders: 3 }).collect(),
            asks: (0..5).map(|n| Level { price: ltp + 0.05 * (n as f64 + 1.0), qty: 700 - n * 90, orders: 2 }).collect(),
            ..Default::default()
        }
    }

    fn fixture() -> (MarketView, Cx) {
        let mut cx = test_cx();
        let mut v = MarketView::new();
        let rel = stock(2885, "RELIANCE");
        let tcs = stock(11536, "TCS");
        for i in [&rel, &tcs] {
            v.add_local(i.clone(), &mut cx);
        }
        for (n, (_, _, ex, tok)) in INDICES.iter().enumerate() {
            if n != 6 {
                let mut k = tick(*ex, *tok as u32, 24_850.5 + n as f64 * 100.0, 24_800.0 + n as f64 * 100.0);
                k.volume = None;
                k.bid = None;
                k.ask = None;
                k.bids.clear();
                k.asks.clear();
                k.total_buy_qty = None;
                k.total_sell_qty = None;
                cx.ticks.insert((*ex, *tok as u32), k);
            }
        }
        cx.ticks.insert((1, 2885), tick(1, 2885, 1_284.35, 1_290.0));
        cx.ticks.insert((1, 11536), tick(1, 11536, 3_842.1, 3_800.0));
        for k in [(1u8, 2885u32), (1, 11536)] {
            v.on_tick(k.0, k.1, &mut cx);
        }
        let h = v.hist.entry((1, 11536)).or_default();
        for n in 0..60 {
            h.push_back(3_800.0 + (n as f64 * 0.37).sin() * 20.0 + n as f64);
        }
        v.status = Some(vec![
            status::ExStatus { ex: "NSE", state: status::State::Open, detail: "open till 15:30".into() },
            status::ExStatus { ex: "BSE", state: status::State::Open, detail: "open till 15:30".into() },
            status::ExStatus { ex: "NFO", state: status::State::Closed, detail: "closed, opens 09:15".into() },
            status::ExStatus { ex: "MCX", state: status::State::PreOpen, detail: "pre-open, opens 09:00".into() },
        ]);
        (v, cx)
    }

    fn snap(v: &mut MarketView, cx: &Cx, w: u16, h: u16) -> String {
        let s = snapshot(w, h, |f| v.render(f, Rect::new(0, 0, w, h), cx));
        if std::env::var("PF_SNAPSHOT").is_ok() {
            println!("--- {w}x{h}\n{s}");
        }
        s
    }

    fn key(c: KeyCode) -> KeyEvent {
        KeyEvent::new(c, KeyModifiers::NONE)
    }

    fn with_orders(v: &mut MarketView, cx: &mut Cx) {
        cx.account = Some(crate::tui::core::Account { client_id: "AB1234".into(), name: "TEST USER".into(), profile: "default".into(), read_only: true });
        v.orders = orders::OrdersPane::default();
        let rows = |id: &str, sym: &str, side: &str, token: u64, t: i64| {
            serde_json::json!({"omsOrderId": id, "tradingSymbol": sym, "orderSide": side, "orderStatus": "CONFIRMED", "exchange": "NSE",
                "instrumentToken": token, "quantity": 25, "filledQuantity": 0, "price": 3800.5, "exchangeTime": t})
            .as_object()
            .cloned()
            .unwrap()
        };
        v.orders.set_rows(vec![rows("1", "TCS-EQ", "BUY", 11536, 1_780_000_000_000), rows("2", "RELIANCE-EQ", "SELL", 2885, 1_780_000_100_000)]);
    }

    #[test]
    fn layout_160x45_with_fake_data() {
        let (mut v, mut cx) = fixture();
        with_orders(&mut v, &mut cx);
        v.chart.fake("TCS", 300);
        let s = snap(&mut v, &cx, 160, 45);
        for needle in [
            "Watchlist",
            "Indices",
            "My list",
            "RELIANCE",
            "1,284.35",
            "Chart · TCS",
            "Quote & depth",
            "Open orders",
            "2 open",
            "TREND",
            "CHG%",
            "CHG ",
            "HIGH",
            "LOW",
            "VOL",
            "52W",
            "Spread",
            "tick 3s ago",
            "RELIANCE-EQ",
            "Vol",
        ] {
            assert!(s.contains(needle), "missing {needle}\n{s}");
        }
        assert!(s.contains('▁') || s.contains('▂') || s.contains('█'), "trend sparkline\n{s}");
        assert_eq!(v.visible, [true, true, true, true]);
        if let Ok(path) = std::env::var("PF_SNAP_OUT") {
            std::fs::write(path, &s).unwrap();
        }
    }

    #[test]
    fn layout_100x30_stacks_orders_under_the_list() {
        let (mut v, mut cx) = fixture();
        with_orders(&mut v, &mut cx);
        v.chart.fake("TCS", 300);
        let s = snap(&mut v, &cx, 100, 30);
        for needle in ["Watchlist", "TCS", "CHG%", "Chart · TCS", "Quote & depth", "Open orders", "Spread"] {
            assert!(s.contains(needle), "missing {needle}\n{s}");
        }
        assert_eq!(v.visible, [true, true, true, true]);
        // The orders pane sits below the list, in the left column.
        assert!(v.rects[P_ORDERS].y > v.rects[P_LIST].y && v.rects[P_ORDERS].x == v.rects[P_LIST].x);
        // Panes never overlap.
        for i in 0..4 {
            for j in i + 1..4 {
                assert!(!v.rects[i].intersects(v.rects[j]) || v.rects[i] == Rect::ZERO || v.rects[j] == Rect::ZERO, "{i} overlaps {j}");
            }
        }
    }

    #[test]
    fn layout_80x24_drops_orders_and_index_has_no_depth() {
        let (mut v, cx) = fixture();
        let s = snap(&mut v, &cx, 80, 24);
        assert!(s.contains("RELIANCE") && s.contains("LTP") && s.contains("Quote & depth") && s.contains("Chart"));
        assert!(!s.contains("Open orders"));
        assert_eq!(v.visible, [true, true, true, false]);
        v.active = 0;
        let s = snap(&mut v, &cx, 80, 24);
        assert!(s.contains("Nifty 50") && s.contains("Indices have no market depth"));
        assert!(!s.contains("Bid  "));
    }

    #[test]
    fn narrow_terminal_shows_the_list_alone() {
        let (mut v, cx) = fixture();
        let s = snap(&mut v, &cx, 60, 20);
        assert!(s.contains("Watchlist") && !s.contains("Quote & depth"));
        assert_eq!(v.visible, [true, false, false, false]);
    }

    #[test]
    fn renders_everywhere_without_panic() {
        let (mut v, mut cx) = fixture();
        with_orders(&mut v, &mut cx);
        for (w, h) in
            [(1, 1), (10, 3), (30, 10), (60, 20), (69, 12), (70, 12), (99, 24), (100, 24), (119, 40), (120, 17), (120, 40), (250, 70), (80, 8), (160, 9)]
        {
            for a in [0, 1] {
                v.active = a;
                for z in [false, true] {
                    v.board.zoom = z;
                    for focus in 0..4 {
                        v.board.focus = focus;
                        let _ = snap(&mut v, &cx, w, h);
                    }
                }
            }
        }
        v.board.zoom = false;
        let (mut e, cx2) = (MarketView::new(), test_cx());
        e.active = 1;
        let s = snap(&mut e, &cx2, 120, 30);
        assert!(s.contains("Press a to add"));
    }

    #[test]
    fn columns_drop_with_width_and_trend_only_when_it_fits() {
        let names = |c: &Cols| (c.pct, c.chg, c.vol, c.trend, c.high, c.low);
        assert_eq!(names(&plan_cols(79)), (true, true, true, true, true, true));
        let c = plan_cols(50);
        assert!(c.chg && c.vol && !c.trend && !c.high && c.sym >= MIN_SYM);
        let c = plan_cols(36);
        assert!(!c.chg && !c.trend && c.pct && c.sym >= MIN_SYM);
        let c = plan_cols(24);
        assert!(!c.pct && c.sym > 0);
        for w in 10..200 {
            let c = plan_cols(w);
            let used = c.sym
                + W_LTP
                + 1
                + [(c.pct, W_PCT), (c.chg, W_CHG), (c.high, W_X), (c.low, W_X), (c.vol, W_VOL), (c.trend, W_TREND)]
                    .iter()
                    .filter(|x| x.0)
                    .map(|x| x.1 + 1)
                    .sum::<usize>();
            assert!(used <= w.max(W_LTP + 1), "width {w} uses {used}");
        }
    }

    #[test]
    fn spark_scales_and_colours_by_direction() {
        let d = |v: &[f64]| v.iter().copied().collect::<VecDeque<f64>>();
        assert!(spark(&d(&[]), 8).is_none() && spark(&d(&[1.0]), 8).is_none());
        let (t, up) = spark(&d(&[1.0, 2.0, 3.0, 4.0]), 8).unwrap();
        assert!(up);
        assert_eq!(t.chars().count(), 8, "padded to the cell width");
        assert_eq!(t.chars().next(), Some('▁'));
        assert_eq!(t.chars().nth(3), Some('█'));
        assert_eq!(t.chars().nth(4), Some(' '));
        let (t, up) = spark(&d(&[5.0, 4.0, 1.0]), 8).unwrap();
        assert!(!up && t.starts_with('█'));
        let (t, _) = spark(&d(&[7.0, 7.0, 7.0]), 4).unwrap();
        assert_eq!(t.trim_end(), "▄▄▄");
        // More ticks than cells: resampled to exactly the width, newest tick last.
        let long: Vec<f64> = (0..HIST).map(|n| n as f64).collect();
        let (t, up) = spark(&d(&long), 8).unwrap();
        assert!(up && t.chars().count() == 8 && t.ends_with('█') && t.starts_with('▁'));
    }

    #[test]
    fn trend_cell_is_coloured_and_dash_without_history() {
        let (v, cx) = fixture();
        let cols = plan_cols(79);
        let tcs = v.tabs[1].items[1].clone();
        let line = v.row_line(&cx, &tcs, &cols, false, Instant::now());
        let last = line.spans.last().unwrap();
        assert!(last.content.contains('█') || last.content.contains('▇'));
        assert_eq!(last.style.fg, Some(cx.theme.up), "rising history is up coloured");
        let idx = v.tabs[0].items[6].clone();
        let line = v.row_line(&cx, &idx, &cols, false, Instant::now());
        assert!(line.spans.last().unwrap().content.contains('–'));
    }

    #[test]
    fn chart_follows_the_selection_after_it_rests() {
        let (mut v, mut cx) = fixture();
        let t0 = Instant::now();
        v.chart_next = None;
        v.chart_loads = 0;
        // Scroll through the list: one row per key press.
        for _ in 0..3 {
            v.move_sel(-1, &mut cx);
            v.move_sel(1, &mut cx);
        }
        v.settle_chart(t0 + Duration::from_millis(50), &mut cx);
        assert_eq!(v.chart_loads, 0, "still scrolling: nothing loaded");
        assert!(v.chart.instrument().is_none());
        v.settle_chart(t0 + CHART_DEBOUNCE + Duration::from_millis(900), &mut cx);
        assert_eq!(v.chart_loads, 1, "one load, for the row it stopped on");
        assert_eq!(v.chart.instrument().map(|i| i.token), Some(11536));
        // Nothing queued while the chart already shows the selection.
        v.subscribe(&mut cx);
        assert!(v.chart_next.is_none());
        // A new row restarts the wait; moving back before it ends cancels the load.
        v.move_sel(-1, &mut cx);
        assert!(v.chart_next.is_some());
        v.move_sel(1, &mut cx);
        assert!(v.chart_next.is_none());
        assert_eq!(v.chart_loads, 1);
    }

    #[test]
    fn each_new_row_restarts_the_wait() {
        let (mut v, mut cx) = fixture();
        v.chart_to(stock(2885, "RELIANCE"), &mut cx);
        let n = v.chart_loads;
        let t0 = Instant::now();
        v.chart_next = None;
        v.chart_follow(stock(11536, "TCS"), t0);
        let first = v.chart_next.as_ref().unwrap().1;
        v.chart_follow(stock(11536, "TCS"), t0 + Duration::from_millis(200));
        assert_eq!(v.chart_next.as_ref().unwrap().1, first, "same row: wait unchanged");
        v.chart_follow(stock(1594, "INFY"), t0 + Duration::from_millis(200));
        assert!(v.chart_next.as_ref().unwrap().1 > first, "another row: wait restarts");
        v.settle_chart(t0 + Duration::from_secs(5), &mut cx);
        assert_eq!((v.chart_loads, v.chart.instrument().map(|i| i.token)), (n + 1, Some(1594)));
    }

    #[test]
    fn tab_cycles_panes_and_skips_hidden_ones() {
        let (mut v, mut cx) = fixture();
        snap(&mut v, &cx, 160, 45);
        let mut seen = vec![v.board.focus];
        for _ in 0..4 {
            assert!(v.on_key(key(KeyCode::Tab), &mut cx));
            seen.push(v.board.focus);
        }
        assert_eq!(seen, [P_LIST, P_CHART, P_DEPTH, P_ORDERS, P_LIST]);
        assert!(v.on_key(key(KeyCode::BackTab), &mut cx));
        assert_eq!(v.board.focus, P_ORDERS);
        // 80x24 has no orders pane: Tab goes list, chart, depth, list.
        snap(&mut v, &cx, 80, 24);
        v.board.focus = P_LIST;
        let mut seen = vec![];
        for _ in 0..3 {
            v.on_key(key(KeyCode::Tab), &mut cx);
            seen.push(v.board.focus);
        }
        assert_eq!(seen, [P_CHART, P_DEPTH, P_LIST]);
        // A hidden pane cannot keep the focus after a resize.
        v.board.focus = P_CHART;
        snap(&mut v, &cx, 60, 20);
        assert_eq!(v.board.focus, P_LIST);
    }

    #[test]
    fn keys_go_to_the_focused_pane() {
        let (mut v, mut cx) = fixture();
        with_orders(&mut v, &mut cx);
        snap(&mut v, &cx, 160, 45);
        // List focus: chart keys are not taken, l changes the list.
        assert!(!v.on_key(key(KeyCode::Char('v')), &mut cx));
        assert!(!v.on_key(key(KeyCode::Char('+')), &mut cx));
        assert!(v.on_key(key(KeyCode::Char('l')), &mut cx));
        assert_eq!(v.active, 0);
        assert!(v.on_key(key(KeyCode::Char('h')), &mut cx));
        assert_eq!(v.active, 1);
        // Chart focus: v / + / h / l are the chart's; the list keeps up / down.
        v.on_key(key(KeyCode::Tab), &mut cx);
        assert!(v.on_key(key(KeyCode::Char('v')), &mut cx));
        assert!(v.on_key(key(KeyCode::Char('l')), &mut cx));
        assert_eq!(v.active, 1, "l scrolls the chart, not the list");
        let sel = v.tabs[1].sel;
        assert!(v.on_key(key(KeyCode::Up), &mut cx));
        assert_eq!(v.tabs[1].sel, sel - 1);
        // Orders focus: f toggles the scope, j / k scroll the orders, not the list.
        v.on_key(key(KeyCode::Tab), &mut cx);
        v.on_key(key(KeyCode::Tab), &mut cx);
        assert_eq!(v.board.focus, P_ORDERS);
        assert!(!v.orders.scoped);
        assert!(v.on_key(key(KeyCode::Char('f')), &mut cx) && v.orders.scoped);
        let s = snap(&mut v, &cx, 160, 45);
        assert!(s.contains("Open orders · RELIANCE") && s.contains("1 open"), "{s}");
        assert!(v.on_key(key(KeyCode::Char('j')), &mut cx));
        assert_eq!(v.tabs[1].sel, sel - 1);
        // b / s / c / o are never taken: they act on the selected instrument via the shell.
        for c in ['b', 's', 'c', 'o'] {
            for focus in 0..4 {
                v.board.focus = focus;
                assert!(!v.on_key(key(KeyCode::Char(c)), &mut cx), "{c} in pane {focus}");
            }
        }
        assert_eq!(v.selected().map(|i| i.label()), Some("RELIANCE".to_string()));
    }

    #[test]
    fn zoom_and_dividers_use_the_board_keys() {
        let (mut v, mut cx) = fixture();
        snap(&mut v, &cx, 160, 45);
        v.board.focus = P_DEPTH;
        assert!(v.on_key(key(KeyCode::Char('z')), &mut cx) && v.board.zoom);
        let s = snap(&mut v, &cx, 160, 45);
        assert!(s.contains("Quote & depth") && !s.contains("Watchlist") && !s.contains("Chart ·"), "{s}");
        assert_eq!(v.rects[P_DEPTH].width, 160);
        assert!(v.on_key(key(KeyCode::Esc), &mut cx) && !v.board.zoom);
        let pct = v.board.splits[0].pct;
        assert!(v.on_key(key(KeyCode::Char('=')), &mut cx) && v.board.dividers);
        assert!(v.on_key(key(KeyCode::Right), &mut cx));
        assert_eq!(v.board.splits[0].pct, pct + 5);
        assert!(v.on_key(key(KeyCode::Esc), &mut cx));
        // Dragging the main divider with the mouse resizes the list.
        snap(&mut v, &cx, 160, 45);
        let x = v.rects[P_LIST].x + v.rects[P_LIST].width;
        let m = |kind, column| MouseEvent { kind, column, row: 20, modifiers: KeyModifiers::NONE };
        let area = Rect::new(0, 0, 160, 45);
        assert!(v.on_mouse(m(MouseEventKind::Down(MouseButton::Left), x), area, &mut cx));
        assert!(v.on_mouse(m(MouseEventKind::Drag(MouseButton::Left), x + 20), area, &mut cx));
        assert!(v.on_mouse(m(MouseEventKind::Up(MouseButton::Left), x + 20), area, &mut cx));
        assert!(v.board.splits[0].pct > pct + 5);
    }

    #[test]
    fn hints_follow_focus() {
        let (mut v, cx) = fixture();
        snap(&mut v, &cx, 160, 45);
        let has = |v: &MarketView, k: &str| v.hints().iter().any(|h| h.1 == k);
        assert!(has(&v, "add") && !has(&v, "interval") && has(&v, "pane") && has(&v, "zoom"));
        v.board.focus = P_CHART;
        assert!(has(&v, "interval") && !has(&v, "add") && has(&v, "trade"));
        v.board.focus = P_ORDERS;
        assert!(has(&v, "this symbol / all") && !has(&v, "interval"));
        v.board.focus = P_DEPTH;
        assert!(has(&v, "symbol"));
    }

    #[test]
    fn click_focuses_the_pane_under_the_pointer() {
        let (mut v, mut cx) = fixture();
        snap(&mut v, &cx, 160, 45);
        let area = Rect::new(0, 0, 160, 45);
        for p in [P_CHART, P_DEPTH, P_ORDERS, P_LIST] {
            let r = v.rects[p];
            let m = MouseEvent { kind: MouseEventKind::Down(MouseButton::Left), column: r.x + 3, row: r.y + 3, modifiers: KeyModifiers::NONE };
            v.on_mouse(m, area, &mut cx);
            assert_eq!(v.board.focus, p);
        }
    }

    #[test]
    fn order_pushes_and_r_reload_the_open_orders() {
        let (mut v, mut cx) = fixture();
        cx.account = Some(crate::tui::core::Account { client_id: "AB1234".into(), name: "TEST USER".into(), profile: "default".into(), read_only: true });
        let busy = |cx: &Cx| cx.jobs.busy();
        assert!(!busy(&cx));
        v.on_user("position", &Value::Null, &mut cx);
        assert!(!busy(&cx), "only order and trade pushes reload");
        v.on_user("order", &Value::Null, &mut cx);
        assert!(busy(&cx));
        v.orders = orders::OrdersPane::default();
        cx = test_cx();
        cx.account = Some(crate::tui::core::Account { client_id: "AB1234".into(), name: "TEST USER".into(), profile: "default".into(), read_only: true });
        v.on_key(key(KeyCode::Char('r')), &mut cx);
        assert!(busy(&cx));
    }

    #[test]
    fn keys_and_selection() {
        let (mut v, mut cx) = fixture();
        let k = |c| KeyEvent::new(c, KeyModifiers::NONE);
        assert_eq!(v.selected().map(|i| i.label()), Some("TCS".to_string()));
        assert!(v.on_key(k(KeyCode::Up), &mut cx));
        assert_eq!(v.selected().map(|i| i.label()), Some("RELIANCE".to_string()));
        assert!(v.on_key(k(KeyCode::Char(']')), &mut cx));
        assert!(v.on_key(k(KeyCode::Char('[')), &mut cx));
        assert!(v.on_key(k(KeyCode::Char('d')), &mut cx));
        assert_eq!(v.tabs[1].items.len(), 1);
        assert!(!v.on_key(k(KeyCode::Char('b')), &mut cx));
        assert!(v.on_key(k(KeyCode::Enter), &mut cx));
        assert!(cx.req_goto.is_some());
        assert!(v.on_key(k(KeyCode::Char('a')), &mut cx));
        assert!(v.captures_input());
        for c in "tcs".chars() {
            v.on_key(k(KeyCode::Char(c)), &mut cx);
        }
        let s = snap(&mut v, &cx, 120, 32);
        assert!(s.contains("Add symbol") && s.contains("tcs"));
        v.on_key(k(KeyCode::Esc), &mut cx);
        assert!(!v.captures_input());
    }

    #[test]
    fn focus_adds_missing() {
        let (mut v, mut cx) = fixture();
        v.focus(stock(1594, "INFY"), &mut cx);
        assert_eq!(v.active, 1);
        assert_eq!(v.selected().map(|i| i.token), Some(1594));
        v.focus(stock(2885, "RELIANCE"), &mut cx);
        assert_eq!(v.tabs[1].items.len(), 3);
    }

    #[test]
    fn flash_tracks_direction() {
        let (mut v, mut cx) = fixture();
        if let Some(t) = cx.ticks.get_mut(&(1, 2885)) {
            t.ltp = Some(1300.0);
        }
        v.on_tick(1, 2885, &mut cx);
        let f = v.flash.get(&(1, 2885)).expect("flash entry");
        assert!(f.up && f.at.is_some());
        assert!(v.hist.get(&(1, 2885)).map(|h| h.len()).unwrap_or(0) >= 2);
    }
}
