//! Market workspace: watchlist tabs on the left, quote and depth for the selected symbol on the right, and a market
//! status strip on top.

mod depth;
mod quote;
mod status;

use crate::cmd_market::{self, Wl};
use crate::feed::FeedMode;
use crate::instruments::{self, Instrument, exchange_name};
use crate::tui::core::{Cx, JobDone, View, Ws};
use crate::tui::widgets::{self, compact, price, signed_money};
use crate::util::{self, Row};
use quote::{change_of, lpad, rpad};
use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use std::collections::{HashMap, HashSet, VecDeque};
use std::time::{Duration, Instant};

const FLASH: Duration = Duration::from_millis(600);
const HIST: usize = 120;
const STATUS_EVERY: Duration = Duration::from_secs(60);
const RESUB_EVERY: Duration = Duration::from_secs(45);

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
enum Focus {
    List,
    Quote,
    Depth,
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
    focus: Focus,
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
    quote_rect: Rect,
    depth_rect: Rect,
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
            focus: Focus::List,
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
            quote_rect: Rect::default(),
            depth_rect: Rect::default(),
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
        }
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
        }
    }

    fn on_session(&mut self, cx: &mut Cx) {
        self.load_all(cx);
        self.subscribe(cx);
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
        let page = self.page.max(1) as isize;
        match key.code {
            KeyCode::Up | KeyCode::Char('k') => self.move_sel(-1, cx),
            KeyCode::Down | KeyCode::Char('j') => self.move_sel(1, cx),
            KeyCode::PageUp => self.move_sel(-page, cx),
            KeyCode::PageDown => self.move_sel(page, cx),
            KeyCode::Home | KeyCode::Char('g') => self.set_sel(0, cx),
            KeyCode::End | KeyCode::Char('G') => self.set_sel(usize::MAX, cx),
            KeyCode::Left | KeyCode::Char('[') | KeyCode::Char('h') => self.cycle_tab(-1, cx),
            KeyCode::Right | KeyCode::Char(']') | KeyCode::Char('l') => self.cycle_tab(1, cx),
            KeyCode::Tab => {
                self.focus = match self.focus {
                    Focus::List => Focus::Quote,
                    Focus::Quote => Focus::Depth,
                    Focus::Depth => Focus::List,
                }
            }
            KeyCode::BackTab => {
                self.focus = match self.focus {
                    Focus::List => Focus::Depth,
                    Focus::Quote => Focus::List,
                    Focus::Depth => Focus::Quote,
                }
            }
            KeyCode::Enter => {
                if let Some(i) = self.sel_inst() {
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
                self.subscribe(cx);
                cx.info("Refreshing market data");
            }
            _ => return false,
        }
        true
    }

    fn on_mouse(&mut self, m: MouseEvent, _area: Rect, cx: &mut Cx) -> bool {
        let inside = |r: Rect| m.column >= r.x && m.column < r.x + r.width && m.row >= r.y && m.row < r.y + r.height;
        match m.kind {
            MouseEventKind::ScrollDown if inside(self.left_rect) => self.move_sel(3, cx),
            MouseEventKind::ScrollUp if inside(self.left_rect) => self.move_sel(-3, cx),
            MouseEventKind::Down(MouseButton::Left) => {
                if inside(self.quote_rect) {
                    self.focus = Focus::Quote;
                } else if inside(self.depth_rect) {
                    self.focus = Focus::Depth;
                } else if inside(self.left_rect) {
                    self.focus = Focus::List;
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
                } else {
                    return false;
                }
            }
            _ => return false,
        }
        true
    }

    fn on_job(&mut self, done: JobDone, cx: &mut Cx) {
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

    fn on_tick(&mut self, exchange: u8, token: u32, cx: &mut Cx) {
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
        vec![("↑↓", "move"), ("Enter", "chart"), ("[ ]", "list"), ("a", "add"), ("d", "remove"), ("b/s", "trade"), ("Tab", "focus"), ("r", "refresh")]
    }

    fn render(&mut self, f: &mut Frame, area: Rect, cx: &Cx) {
        let t = &cx.theme;
        if area.width < 4 || area.height < 3 {
            return;
        }
        let [strip, body] = Layout::vertical([Constraint::Length(1), Constraint::Min(1)]).areas(area);
        status::render(f, strip, t, self.status.as_deref(), self.status_failed);

        let (left, right) = if body.width >= 70 {
            let lw = if body.width >= 140 {
                (body.width as u32 * 58 / 100) as u16
            } else if body.width >= 100 {
                (body.width as u32 * 55 / 100) as u16
            } else {
                44
            };
            let [l, r] = Layout::horizontal([Constraint::Length(lw), Constraint::Min(20)]).areas(body);
            (l, Some(r))
        } else {
            (body, None)
        };
        self.render_list(f, left, cx);
        let inst = self.sel_inst();
        match right {
            Some(r) => {
                let ideal: u16 = if r.height >= 28 { 11 } else { 9 };
                let dh = ideal.min(r.height.saturating_sub(8));
                let dh = if dh < 6 {
                    0
                } else if inst.as_ref().map(|i| i.is_index).unwrap_or(false) {
                    3
                } else {
                    dh
                };
                let [q, d] = Layout::vertical([Constraint::Min(1), Constraint::Length(dh)]).areas(r);
                self.quote_rect = q;
                self.depth_rect = d;
                let hist = inst.as_ref().and_then(|i| self.hist.get(&key_of(i)));
                quote::render(f, q, cx, inst.as_ref(), hist, self.focus == Focus::Quote);
                if dh > 0 {
                    depth::render(f, d, cx, inst.as_ref(), self.focus == Focus::Depth);
                }
            }
            None => {
                self.quote_rect = Rect::default();
                self.depth_rect = Rect::default();
            }
        }
    }
}

/* ------------------------------------------------------------------ watchlist panel */

struct Cols {
    sym: usize,
    badge: bool,
    chg: bool,
    open: bool,
    high: bool,
    low: bool,
    vol: bool,
}

const W_LTP: usize = 11;
const W_CHG: usize = 10;
const W_PCT: usize = 8;
const W_X: usize = 11;
const W_VOL: usize = 9;

fn plan_cols(avail: usize) -> Cols {
    // Extras are added in priority order: volume, high, low, open.
    let base = W_LTP + W_CHG + W_PCT + 3;
    let mut c = Cols { sym: 0, badge: false, chg: true, open: false, high: false, low: false, vol: false };
    let mut used = base;
    let min_sym = 12;
    type SetCol = fn(&mut Cols);
    let steps: [(usize, SetCol); 4] = [(W_VOL + 1, |c| c.vol = true), (W_X + 1, |c| c.high = true), (W_X + 1, |c| c.low = true), (W_X + 1, |c| c.open = true)];
    for (w, set) in steps {
        if avail >= used + w + min_sym {
            used += w;
            set(&mut c);
        }
    }
    if avail < base + min_sym {
        c.chg = false;
        used -= W_CHG + 1;
    }
    c.sym = avail.saturating_sub(used);
    c.badge = c.sym >= 14;
    c
}

fn dash(w: usize) -> String {
    rpad("–", w)
}

impl MarketView {
    fn render_list(&mut self, f: &mut Frame, area: Rect, cx: &Cx) {
        let t = &cx.theme;
        let focused = self.focus == Focus::List;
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
        let mut h = String::new();
        h.push_str(&lpad("SYMBOL", cols.sym));
        h.push_str(&format!(" {}", rpad("LTP", W_LTP)));
        if cols.chg {
            h.push_str(&format!(" {}", rpad("CHG", W_CHG)));
        }
        h.push_str(&format!(" {}", rpad("CHG%", W_PCT)));
        if cols.open {
            h.push_str(&format!(" {}", rpad("OPEN", W_X)));
        }
        if cols.high {
            h.push_str(&format!(" {}", rpad("HIGH", W_X)));
        }
        if cols.low {
            h.push_str(&format!(" {}", rpad("LOW", W_X)));
        }
        if cols.vol {
            h.push_str(&format!(" {}", rpad("VOL", W_VOL)));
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
        match tk.and_then(change_of) {
            Some((c, p)) => {
                if cols.chg {
                    spans.push(Span::styled(format!(" {}", rpad(&signed_money(c), W_CHG)), t.signed(c)));
                }
                spans.push(Span::styled(format!(" {}", rpad(&widgets::pct(p), W_PCT)), t.signed(c)));
            }
            None => {
                if cols.chg {
                    spans.push(Span::styled(format!(" {}", dash(W_CHG)), t.faint()));
                }
                spans.push(Span::styled(format!(" {}", dash(W_PCT)), t.faint()));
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
        extra(cols.open, px(tk.and_then(|k| k.open)), W_X, t.base());
        extra(cols.high, px(tk.and_then(|k| k.high)), W_X, t.base());
        extra(cols.low, px(tk.and_then(|k| k.low)), W_X, t.base());
        let vol = if inst.is_index { None } else { tk.and_then(|k| k.volume).filter(|v| *v > 0).map(|v| compact(v as f64)) };
        extra(cols.vol, vol, W_VOL, t.muted());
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

    #[test]
    fn renders_wide() {
        let (mut v, cx) = fixture();
        let s = snap(&mut v, &cx, 160, 45);
        for needle in ["Watchlist", "Indices", "My list", "RELIANCE", "1,284.35", "Market depth", "52W", "Buy", "Spread", "VOL", "OPEN"] {
            assert!(s.contains(needle), "missing {needle}");
        }
    }

    #[test]
    fn renders_mid_and_small() {
        let (mut v, cx) = fixture();
        let s = snap(&mut v, &cx, 120, 32);
        assert!(s.contains("RELIANCE") && s.contains("Market depth") && s.contains("CHG%"));
        let s = snap(&mut v, &cx, 80, 24);
        assert!(s.contains("RELIANCE") && s.contains("LTP") && s.contains("Market depth"));
        v.active = 0;
        let s = snap(&mut v, &cx, 80, 24);
        assert!(s.contains("Nifty 50") && s.contains("Indices have no market depth"));
        assert!(!s.contains("Bid  "));
    }

    #[test]
    fn renders_everywhere_without_panic() {
        let (mut v, cx) = fixture();
        for (w, h) in [(1, 1), (10, 3), (30, 10), (60, 20), (69, 12), (70, 12), (99, 24), (100, 24), (250, 70), (80, 8)] {
            for a in [0, 1] {
                v.active = a;
                let _ = snap(&mut v, &cx, w, h);
            }
        }
        let (mut e, cx2) = (MarketView::new(), test_cx());
        e.active = 1;
        let s = snap(&mut e, &cx2, 120, 30);
        assert!(s.contains("Press a to add"));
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
