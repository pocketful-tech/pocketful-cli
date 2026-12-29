//! Portfolio workspace: summary cards, then Positions | Holdings | Funds.
//! Data loads in jobs (sequence numbers in the tag drop stale results); prices come live from the feed hub.

mod model;
mod table;

use crate::error::Error;
use crate::feed::FeedMode;
use crate::instruments::Instrument;
use crate::out::money;
use crate::planner;
use crate::tui::core::{Cx, JobDone, View, Ws};
use crate::tui::theme::Theme;
use crate::tui::widgets::{self, bar, compact, panel, panel_note, pct, signed_money};
use crate::wire::{self, Holding};
use model::{HoldSort, HoldTotals, HoldView, PosItem, hold_totals, hold_view, margin_split, pos_totals, sort_order, sort_positions};
use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::{Alignment, Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use std::collections::HashMap;
use std::time::{Duration, Instant};
use table::{Cell, Col, cell, col, flex};

const ID: &str = "portfolio";
const POLL: Duration = Duration::from_secs(30);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Tab {
    Positions,
    Holdings,
    Funds,
}
impl Tab {
    const ALL: [Tab; 3] = [Tab::Positions, Tab::Holdings, Tab::Funds];
    fn label(self) -> &'static str {
        match self {
            Tab::Positions => "Positions",
            Tab::Holdings => "Holdings",
            Tab::Funds => "Funds",
        }
    }
    fn step(self, d: i32) -> Tab {
        let i = Tab::ALL.iter().position(|t| *t == self).unwrap_or(0) as i32;
        Tab::ALL[(i + d).rem_euclid(3) as usize]
    }
}

/// One loadable slice of data. `seq` ignores results of superseded requests.
struct Slot<T> {
    data: Option<T>,
    loading: bool,
    err: Option<String>,
    seq: u64,
    at: Option<Instant>,
    /// A push arrived while a load was in flight: load again when it lands.
    dirty: bool,
}
impl<T> Slot<T> {
    fn new() -> Slot<T> {
        Slot { data: None, loading: false, err: None, seq: 0, at: None, dirty: false }
    }
    fn begin(&mut self) -> u64 {
        self.seq += 1;
        self.loading = true;
        self.seq
    }
    fn age(&self) -> String {
        match self.at {
            Some(t) => {
                let s = t.elapsed().as_secs();
                if s < 2 {
                    "just now".into()
                } else if s < 90 {
                    format!("{s}s ago")
                } else {
                    format!("{}m ago", s / 60)
                }
            }
            None => String::new(),
        }
    }
}

struct PosLoad(Vec<PosItem>);
struct HoldLoad(Vec<Holding>);
struct FundsLoad(Vec<(String, f64)>);

pub struct PortfolioView {
    tab: Tab,
    pos: Slot<Vec<PosItem>>,
    hold: Slot<Vec<Holding>>,
    funds: Slot<Vec<(String, f64)>>,
    /// Display order of holdings (indices into `hold.data`), fixed until a reload or a sort change.
    order: Vec<usize>,
    sort: HoldSort,
    sel: [usize; 3],
    off: [usize; 3],
    page: usize,
    ro: bool,
    last_frame: u64,
    // hit areas from the last render
    tab_rects: Vec<(Tab, Rect)>,
    rows_rect: Rect,
}

impl PortfolioView {
    pub fn new() -> Self {
        PortfolioView {
            tab: Tab::Positions,
            pos: Slot::new(),
            hold: Slot::new(),
            funds: Slot::new(),
            order: vec![],
            sort: HoldSort::Value,
            sel: [0; 3],
            off: [0; 3],
            page: 10,
            ro: false,
            last_frame: 0,
            tab_rects: vec![],
            rows_rect: Rect::default(),
        }
    }

    /* ------------------------------------------------------------ loading */

    fn load_all(&mut self, cx: &mut Cx) {
        self.load_pos(cx);
        self.load_hold(cx);
        self.load_funds(cx);
    }

    fn load_pos(&mut self, cx: &mut Cx) {
        let seq = self.pos.begin();
        let known: HashMap<(u8, u64), Instrument> = self.pos.data.iter().flatten().filter_map(|p| p.inst.clone().map(|i| ((p.ex, p.token), i))).collect();
        cx.jobs.spawn(ID, format!("pos:{seq}"), move |app| {
            let rows = app.positions()?;
            let mut out = vec![];
            for r in &rows {
                let key = crate::instruments::parse_exchange(r.get("exchange"))
                    .map(|e| (e.0, crate::util::num(r.get("instrumentToken").or_else(|| r.get("token"))) as u64));
                let inst = match key.and_then(|k| known.get(&k)) {
                    Some(i) => Some(i.clone()),
                    None => app.inst_of_row(r).ok(),
                };
                if let Some(p) = PosItem::from_row(r, inst) {
                    out.push(p);
                }
            }
            sort_positions(&mut out);
            Ok(PosLoad(out))
        });
    }

    fn load_hold(&mut self, cx: &mut Cx) {
        let seq = self.hold.begin();
        cx.jobs.spawn(ID, format!("hold:{seq}"), |app| Ok(HoldLoad(crate::cmd_account::holdings_list(app)?.0)));
    }

    fn load_funds(&mut self, cx: &mut Cx) {
        let seq = self.funds.begin();
        cx.jobs.spawn(ID, format!("funds:{seq}"), |app| Ok(FundsLoad(app.funds()?)));
    }

    fn fail_text(e: &Error) -> String {
        match e.kind() {
            "MissingSession" | "SessionExpired" => "Sign in to see your portfolio (run `pf login`)".into(),
            _ => match e.hint() {
                Some(h) => format!("{e} - {h}"),
                None => e.to_string(),
            },
        }
    }

    fn hold_ex(h: &Holding) -> Option<u8> {
        crate::instruments::parse_exchange(Some(&serde_json::Value::from(h.exchange.clone()))).map(|e| e.0)
    }

    fn subscribe(&self, cx: &Cx) {
        for p in self.pos.data.iter().flatten() {
            cx.feed.sub(p.ex, p.token, FeedMode::MarketData);
        }
        for h in self.hold.data.iter().flatten() {
            if let Some(ex) = Self::hold_ex(h) {
                cx.feed.sub(ex, h.token, FeedMode::MarketData);
            }
        }
    }

    /* ------------------------------------------------------------ live data */

    fn live_pos(cx: &Cx, p: &PosItem) -> Option<f64> {
        cx.tick(p.ex, p.token).and_then(|t| t.ltp)
    }

    fn hold_live(cx: &Cx, h: &Holding) -> Option<f64> {
        cx.tick(Self::hold_ex(h)?, h.token).and_then(|t| t.ltp)
    }

    fn hold_views(&self, cx: &Cx) -> Vec<HoldView> {
        self.hold.data.iter().flatten().enumerate().map(|(i, h)| hold_view(i, h, Self::hold_live(cx, h))).collect()
    }

    fn resort(&mut self, cx: &Cx) {
        let views = self.hold_views(cx);
        self.order = match &self.hold.data {
            Some(h) => sort_order(h, &views, self.sort),
            None => vec![],
        };
    }

    /* ------------------------------------------------------------ navigation */

    fn ti(&self) -> usize {
        self.tab as usize
    }

    fn len(&self) -> usize {
        match self.tab {
            Tab::Positions => self.pos.data.as_ref().map_or(0, Vec::len),
            Tab::Holdings => self.order.len(),
            Tab::Funds => self.funds.data.as_ref().map_or(0, Vec::len),
        }
    }

    fn mv(&mut self, to: i64) {
        let n = self.len();
        let i = self.ti();
        self.sel[i] = if n == 0 { 0 } else { to.clamp(0, n as i64 - 1) as usize };
    }

    fn step(&mut self, d: i64) {
        let cur = self.sel[self.ti()] as i64;
        self.mv(cur.saturating_add(d));
    }

    fn selected_pos(&self) -> Option<&PosItem> {
        self.pos.data.as_ref()?.get(self.sel[0])
    }

    fn selected_holding(&self) -> Option<&Holding> {
        let i = *self.order.get(self.sel[1])?;
        self.hold.data.as_ref()?.get(i)
    }

    /* ------------------------------------------------------------ actions */

    fn exit_one(&mut self, cx: &mut Cx) {
        let Some(p) = self.selected_pos() else { return };
        if !p.is_open() {
            cx.info(format!("{} is already closed", p.display_symbol()));
            return;
        }
        if !p.can_square_off() {
            cx.warn("A short CNC position cannot be squared off here");
            return;
        }
        let item = planner::SquareOff { exchange: p.exchange.clone(), token: p.token, net: p.wire_net, product: p.product.clone() };
        let lines = vec![
            format!("{} {} {}", if p.units > 0.0 { "SELL" } else { "BUY" }, money(p.units.abs(), 0), p.display_symbol()),
            format!("{} · {} · position {}", p.exchange, p.product, if p.units > 0.0 { "long" } else { "short" }),
            String::new(),
            "Order type: MARKET (executes at the best available price).".into(),
        ];
        Self::confirm_exit(cx, "Exit position", lines, false, vec![item]);
    }

    fn exit_all(&mut self, cx: &mut Cx) {
        let open: Vec<&PosItem> = self.pos.data.iter().flatten().filter(|p| p.can_square_off()).collect();
        if open.is_empty() {
            cx.info("No open positions to exit");
            return;
        }
        let mut lines = vec![format!("Square off {} open position{} at MARKET:", open.len(), if open.len() == 1 { "" } else { "s" }), String::new()];
        for p in open.iter().take(8) {
            lines.push(format!("  {} {} {} ({})", if p.units > 0.0 { "SELL" } else { "BUY" }, money(p.units.abs(), 0), p.display_symbol(), p.product));
        }
        if open.len() > 8 {
            lines.push(format!("  ... and {} more", open.len() - 8));
        }
        lines.push(String::new());
        lines.push("Every order is a MARKET order. This cannot be undone.".into());
        let items =
            open.iter().map(|p| planner::SquareOff { exchange: p.exchange.clone(), token: p.token, net: p.wire_net, product: p.product.clone() }).collect();
        Self::confirm_exit(cx, "EXIT ALL POSITIONS", lines, true, items);
    }

    fn confirm_exit(cx: &mut Cx, title: &str, lines: Vec<String>, danger: bool, items: Vec<planner::SquareOff>) {
        cx.confirm(title.to_string(), lines, danger, move |cx| {
            cx.jobs.spawn(ID, "act:exit", move |app| {
                let c = app.session()?;
                let plan = planner::plan_square_off(&items, &c).ok_or_else(|| Error::other("NothingToDo", "No open position to square off"))?;
                app.send(&plan)?;
                Ok(())
            });
        });
    }

    fn convert(&mut self, cx: &mut Cx) {
        let Some(p) = self.selected_pos() else { return };
        if !p.is_open() {
            cx.info(format!("{} is already closed", p.display_symbol()));
            return;
        }
        let to = wire::convert_target(&p.product, &p.exchange).to_string();
        let to = match wire::product_to_wire(&to, &p.exchange) {
            Ok(t) => t.to_string(),
            Err(e) => return cx.warn(e),
        };
        if to.eq_ignore_ascii_case(&p.product) {
            cx.info(format!("The position is already {to}"));
            return;
        }
        let conv = planner::Convert {
            exchange: p.exchange.clone(),
            token: p.token,
            product: p.product.clone(),
            new_product: to.clone(),
            net: p.wire_net,
            multiplier: p.multiplier,
            units: None,
            carried_forward: p.carried,
        };
        if let Err(e) = planner::plan_convert(&conv, "") {
            cx.err(&e);
            return;
        }
        let lines = vec![
            format!("Convert {} {} from {} to {}", money(p.units.abs(), 0), p.display_symbol(), p.product, to),
            format!("{} · whole position · no order is placed", p.exchange),
            String::new(),
            "Margin requirements change with the product.".into(),
        ];
        cx.confirm(format!("Convert to {to}"), lines, false, move |cx| {
            cx.jobs.spawn(ID, "act:convert", move |app| {
                let c = app.session()?;
                let plan = planner::plan_convert(&conv, &c)?;
                app.send(&plan)?;
                Ok(())
            });
        });
    }

    fn act_done(&mut self, done: JobDone, cx: &mut Cx) {
        let what = if done.tag.ends_with("convert") { "Conversion" } else { "Square-off" };
        match done.take::<()>() {
            Ok(()) => cx.success(format!("{what} sent")),
            Err(e) if e.kind() == "OutcomeUnknown" => {
                cx.warn(format!("{what}: outcome unknown, the request may have gone through. Check Orders and Positions before retrying."))
            }
            Err(e) => cx.err(&e),
        }
        self.load_pos(cx);
        self.load_funds(cx);
    }
}

impl View for PortfolioView {
    fn id(&self) -> &'static str {
        ID
    }

    fn on_show(&mut self, cx: &mut Cx) {
        self.load_all(cx);
    }

    fn on_session(&mut self, cx: &mut Cx) {
        self.load_all(cx);
    }

    fn on_user(&mut self, kind: &str, _payload: &serde_json::Value, cx: &mut Cx) {
        if kind == "position" || kind == "trade" {
            if self.pos.loading {
                self.pos.dirty = true;
            } else {
                self.load_pos(cx);
            }
        }
    }

    fn on_second(&mut self, cx: &mut Cx) {
        let shown = cx.frame.wrapping_sub(self.last_frame) <= 3;
        let idle = !self.pos.loading && !self.hold.loading && !self.funds.loading;
        if shown && idle && self.pos.at.is_none_or(|t| t.elapsed() >= POLL) {
            self.load_all(cx);
        }
    }

    fn on_job(&mut self, done: JobDone, cx: &mut Cx) {
        let tag = done.tag.clone();
        let (kind, seq) = match tag.split_once(':') {
            Some((k, n)) => (k.to_string(), n.parse::<u64>().unwrap_or(0)),
            None => (tag.clone(), 0),
        };
        match kind.as_str() {
            "act" => self.act_done(done, cx),
            "pos" if seq == self.pos.seq => {
                self.pos.loading = false;
                match done.take::<PosLoad>() {
                    Ok(PosLoad(v)) => {
                        let key = self.selected_pos().map(|p| (p.ex, p.token, p.product.clone()));
                        self.pos.data = Some(v);
                        self.pos.err = None;
                        self.pos.at = Some(Instant::now());
                        // keep the cursor on the same position across reloads
                        if let (Some(k), Some(d)) = (key, self.pos.data.as_ref())
                            && let Some(i) = d.iter().position(|p| (p.ex, p.token, p.product.clone()) == k)
                        {
                            self.sel[0] = i;
                        }
                        if self.tab == Tab::Positions {
                            self.mv(self.sel[0] as i64);
                        } else {
                            let n = self.pos.data.as_ref().map_or(0, Vec::len);
                            self.sel[0] = self.sel[0].min(n.saturating_sub(1));
                        }
                    }
                    Err(e) => self.pos.err = Some(Self::fail_text(&e)),
                }
                self.subscribe(cx);
                if std::mem::take(&mut self.pos.dirty) {
                    self.load_pos(cx);
                }
            }
            "hold" if seq == self.hold.seq => {
                self.hold.loading = false;
                match done.take::<HoldLoad>() {
                    Ok(HoldLoad(v)) => {
                        self.hold.data = Some(v);
                        self.hold.err = None;
                        self.hold.at = Some(Instant::now());
                        self.resort(cx);
                        self.sel[1] = self.sel[1].min(self.order.len().saturating_sub(1));
                    }
                    Err(e) => self.hold.err = Some(Self::fail_text(&e)),
                }
                self.subscribe(cx);
            }
            "funds" if seq == self.funds.seq => {
                self.funds.loading = false;
                match done.take::<FundsLoad>() {
                    Ok(FundsLoad(v)) => {
                        self.sel[2] = self.sel[2].min(v.len().saturating_sub(1));
                        self.funds.data = Some(v);
                        self.funds.err = None;
                        self.funds.at = Some(Instant::now());
                    }
                    Err(e) => self.funds.err = Some(Self::fail_text(&e)),
                }
            }
            _ => {} // stale
        }
    }

    fn on_key(&mut self, key: KeyEvent, cx: &mut Cx) -> bool {
        if key.modifiers.contains(KeyModifiers::CONTROL) || key.modifiers.contains(KeyModifiers::ALT) {
            return false;
        }
        match key.code {
            KeyCode::Char(']') | KeyCode::Tab => self.tab = self.tab.step(1),
            KeyCode::Char('[') | KeyCode::BackTab => self.tab = self.tab.step(-1),
            KeyCode::Down | KeyCode::Char('j') => self.step(1),
            KeyCode::Up | KeyCode::Char('k') => self.step(-1),
            KeyCode::PageDown => self.step(self.page as i64),
            KeyCode::PageUp => self.step(-(self.page as i64)),
            KeyCode::Home | KeyCode::Char('g') => self.mv(0),
            KeyCode::End | KeyCode::Char('G') => self.mv(i64::MAX / 2),
            KeyCode::Char('r') => {
                self.load_all(cx);
                cx.info("Refreshing portfolio");
            }
            KeyCode::Enter if self.tab != Tab::Funds => match self.selected() {
                Some(i) => cx.goto(Ws::Chart, Some(i)),
                None => return false,
            },
            KeyCode::Char('x') if self.tab == Tab::Positions => self.exit_one(cx),
            KeyCode::Char('X') if self.tab == Tab::Positions => self.exit_all(cx),
            KeyCode::Char('v') if self.tab == Tab::Positions => self.convert(cx),
            KeyCode::Char('o') if self.tab == Tab::Holdings => {
                self.sort = self.sort.next();
                self.resort(cx);
                self.mv(0);
                cx.info(format!("Holdings sorted by {}", self.sort.label()));
            }
            _ => return false,
        }
        true
    }

    fn on_mouse(&mut self, m: MouseEvent, _area: Rect, _cx: &mut Cx) -> bool {
        let inside = |r: Rect| m.column >= r.x && m.column < r.x + r.width && m.row >= r.y && m.row < r.y + r.height;
        match m.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                if let Some((t, _)) = self.tab_rects.iter().find(|(_, r)| inside(*r)).copied() {
                    self.tab = t;
                    return true;
                }
                if inside(self.rows_rect) {
                    let i = self.off[self.ti()] + (m.row - self.rows_rect.y) as usize;
                    if i < self.len() {
                        self.mv(i as i64);
                    }
                    return true;
                }
                false
            }
            MouseEventKind::ScrollDown => {
                self.step(3);
                true
            }
            MouseEventKind::ScrollUp => {
                self.step(-3);
                true
            }
            _ => false,
        }
    }

    fn selected(&self) -> Option<Instrument> {
        match self.tab {
            Tab::Positions => self.selected_pos().and_then(PosItem::instrument),
            Tab::Holdings => self.selected_holding().and_then(model::holding_instrument),
            Tab::Funds => None,
        }
    }

    fn hints(&self) -> Vec<(&'static str, &'static str)> {
        let mut h = vec![("[ ]", "tab"), ("j/k", "move"), ("Enter", "chart"), ("r", "refresh")];
        match self.tab {
            Tab::Positions => {
                if self.ro {
                    h.push(("read-only", "orders disabled"));
                } else {
                    h.extend([("x", "exit"), ("X", "exit all"), ("v", "convert")]);
                }
            }
            Tab::Holdings => h.push(("o", "sort")),
            Tab::Funds => {}
        }
        h
    }

    fn render(&mut self, f: &mut Frame, area: Rect, cx: &Cx) {
        self.ro = cx.read_only;
        self.last_frame = cx.frame;
        self.tab_rects.clear();
        self.rows_rect = Rect::default();
        let show_cards = area.height >= 14;
        let [cards, tabs, body] = Layout::vertical([Constraint::Length(if show_cards { 4 } else { 0 }), Constraint::Length(1), Constraint::Min(1)]).areas(area);
        if show_cards {
            self.render_cards(f, cards, cx);
        }
        self.render_tabs(f, tabs, cx);
        match self.tab {
            Tab::Positions => self.render_positions(f, body, cx),
            Tab::Holdings => self.render_holdings(f, body, cx),
            Tab::Funds => self.render_funds(f, body, cx),
        }
    }
}

/* ------------------------------------------------------------------ drawing */

fn fit_money(n: f64, w: usize) -> String {
    let full = money(n, 2);
    if full.chars().count() <= w {
        full
    } else {
        let c = compact(n);
        if c.chars().count() <= w { c } else { money(n, 0) }
    }
}

fn signed_fit(n: f64, w: usize) -> String {
    let full = signed_money(n);
    if full.chars().count() <= w { full } else { format!("{}{}", if n > 0.0 { "+" } else { "" }, compact(n)) }
}

fn card(f: &mut Frame, r: Rect, t: &Theme, title: &str, big: String, big_style: Style, sub: Vec<Span<'static>>) {
    let b = panel(t, title, false);
    let inner = b.inner(r);
    f.render_widget(b, r);
    if inner.height == 0 {
        return;
    }
    let lines = vec![Line::from(Span::styled(big, big_style.add_modifier(Modifier::BOLD))), Line::from(sub)];
    f.render_widget(Paragraph::new(lines), inner);
}

struct TableSpec<'a> {
    title: &'a str,
    note: String,
    cols: &'a [Col],
    rows: Vec<Vec<Cell>>,
    dim: Vec<bool>,
    totals: Option<Vec<Cell>>,
}

impl PortfolioView {
    fn render_cards(&self, f: &mut Frame, area: Rect, cx: &Cx) {
        let t = &cx.theme;
        let rects = Layout::horizontal([Constraint::Ratio(1, 5); 5]).split(area);
        let iw = rects[0].width.saturating_sub(2) as usize;
        let dash = || ("—".to_string(), t.muted());
        let muted = |s: String| Span::styled(s, t.muted());
        let narrow = iw < 20;
        let ttl = |long: &'static str, short: &'static str| if narrow { short } else { long };

        let pt = self.pos.data.as_ref().map(|d| pos_totals(d, &|p| Self::live_pos(cx, p)));
        let hv = self.hold.data.as_ref().map(|_| self.hold_views(cx));
        let ht: Option<HoldTotals> = hv.as_ref().map(|v| hold_totals(v));

        let (big, st) = pt.as_ref().map_or_else(dash, |p| (signed_fit(p.mtm, iw), t.signed(p.mtm)));
        let sub = pt
            .as_ref()
            .map(|p| vec![muted(if narrow { format!("{} open", p.open) } else { format!("{} open · {} closed", p.open, p.closed) })])
            .unwrap_or_default();
        card(f, rects[0], t, "Day P&L", big, st, sub);

        let total = match (&pt, &ht) {
            (None, None) => None,
            (a, b) => Some(a.as_ref().map_or(0.0, |p| p.mtm) + b.as_ref().map_or(0.0, |h| h.pnl)),
        };
        let (big, st) = total.map_or_else(dash, |n| (signed_fit(n, iw), t.signed(n)));
        card(f, rects[1], t, "Total P&L", big, st, vec![muted(if narrow { "pos + hold".into() } else { "positions + holdings".into() })]);

        let (big, st) = ht.as_ref().map_or_else(dash, |h| (fit_money(h.value, iw), t.bold()));
        let sub = ht
            .as_ref()
            .map(|h| vec![muted(if narrow { String::new() } else { format!("inv {} ", compact(h.invested)) }), Span::styled(pct(h.pnl_pct), t.signed(h.pnl))])
            .unwrap_or_default();
        card(f, rects[2], t, "Holdings", big, st, sub);

        let (big, st) = ht.as_ref().map_or_else(dash, |h| (signed_fit(h.day, iw), t.signed(h.day)));
        let sub = ht
            .as_ref()
            .map(|h| vec![Span::styled(pct(h.day_pct), t.signed(h.day)), muted(if narrow { String::new() } else { " today".into() })])
            .unwrap_or_default();
        card(f, rects[3], t, ttl("Holdings day", "Day (hold)"), big, st, sub);

        let ms = self.funds.data.as_ref().map(|r| margin_split(r));
        let (big, st) = ms.as_ref().map_or_else(dash, |m| (fit_money(m.avail, iw), t.bold()));
        let sub = ms
            .as_ref()
            .map(|m| vec![muted(if narrow { format!("used {:.0}%", m.util * 100.0) } else { format!("used {} · {:.0}%", compact(m.used), m.util * 100.0) })])
            .unwrap_or_default();
        card(f, rects[4], t, ttl("Available margin", "Margin"), big, st, sub);
    }

    fn render_tabs(&mut self, f: &mut Frame, area: Rect, cx: &Cx) {
        let t = &cx.theme;
        let mut spans = vec![Span::raw(" ")];
        let mut x = area.x + 1;
        for tab in Tab::ALL {
            let n = match tab {
                Tab::Positions => self.pos.data.as_ref().map(|d| d.iter().filter(|p| p.is_open()).count()),
                Tab::Holdings => self.hold.data.as_ref().map(Vec::len),
                Tab::Funds => None,
            };
            let label = match n {
                Some(n) => format!(" {} {} ", tab.label(), n),
                None => format!(" {} ", tab.label()),
            };
            let w = label.chars().count() as u16;
            let st =
                if tab == self.tab { Style::new().fg(t.on_accent).bg(t.accent).add_modifier(Modifier::BOLD) } else { Style::new().fg(t.muted).bg(t.surface2) };
            self.tab_rects.push((tab, Rect { x, y: area.y, width: w.min(area.width.saturating_sub(x - area.x)), height: 1 }));
            spans.push(Span::styled(label, st));
            spans.push(Span::raw(" "));
            x = x.saturating_add(w + 1);
        }
        f.render_widget(Paragraph::new(Line::from(spans)), area);
        if self.pos.loading || self.hold.loading || self.funds.loading {
            f.render_widget(Paragraph::new(Span::styled(format!("{} updating ", widgets::spinner(cx.frame)), t.accent())).alignment(Alignment::Right), area);
        }
    }

    /// Panel + header + rows + totals; stores the hit area for the mouse.
    fn draw_table(&mut self, f: &mut Frame, area: Rect, cx: &Cx, spec: TableSpec) {
        let t = &cx.theme;
        let b = panel_note(t, spec.title, spec.note, true);
        let inner = b.inner(area);
        f.render_widget(b, area);
        if inner.height < 2 || inner.width < 10 {
            return;
        }
        let cols = spec.cols;
        let vis = table::visible(cols, inner.width);
        f.render_widget(Paragraph::new(table::header_line(t, cols, &vis)), Rect { height: 1, ..inner });
        let foot = u16::from(spec.totals.is_some() && inner.height >= 4);
        let rh = inner.height.saturating_sub(1 + foot) as usize;
        let ti = self.ti();
        self.page = rh.max(1);
        let n = spec.rows.len();
        let sel = self.sel[ti].min(n.saturating_sub(1));
        let mut off = self.off[ti].min(n.saturating_sub(rh));
        if sel < off {
            off = sel;
        } else if rh > 0 && sel >= off + rh {
            off = sel + 1 - rh;
        }
        self.off[ti] = off;
        self.rows_rect = Rect { x: inner.x, y: inner.y + 1, width: inner.width, height: rh as u16 };
        for (k, cells) in spec.rows.iter().enumerate().skip(off).take(rh) {
            let base = if k == sel { t.selected() } else { Style::new() };
            let mut line = table::row_line(cols, &vis, cells, base);
            if spec.dim.get(k).copied().unwrap_or(false) {
                line = line.patch_style(Style::new().fg(t.faint));
            }
            f.render_widget(Paragraph::new(line), Rect { x: inner.x, y: inner.y + 1 + (k - off) as u16, width: inner.width, height: 1 });
        }
        if let (Some(tot), 1) = (spec.totals, foot) {
            let line = table::row_line(cols, &vis, &tot, t.header());
            f.render_widget(Paragraph::new(line), Rect { x: inner.x, y: inner.y + inner.height - 1, width: inner.width, height: 1 });
        }
    }

    /// Loading / error placeholder when there is no data yet. Returns true when it drew one.
    fn state_panel(f: &mut Frame, area: Rect, cx: &Cx, title: &str, loading: bool, has_data: bool, err: &Option<String>) -> bool {
        if has_data {
            return false;
        }
        let t = &cx.theme;
        let b = panel(t, title, true);
        let inner = b.inner(area);
        f.render_widget(b, area);
        if loading {
            widgets::loading(f, inner, cx, &format!("Loading {}", title.to_lowercase()));
        } else if let Some(e) = err {
            widgets::empty(f, inner, t, e);
            if inner.height > 2 {
                let r = Rect { y: inner.y + inner.height / 2 + 1, height: 1, ..inner };
                f.render_widget(Paragraph::new(Span::styled("Press r to retry", t.faint())).alignment(Alignment::Center), r);
            }
        } else {
            widgets::empty(f, inner, t, "Nothing loaded yet. Press r to refresh.");
        }
        true
    }

    /// Panel note from parts, skipping empty ones.
    fn note(mut parts: Vec<String>, err: &Option<String>, age: String) -> String {
        if err.is_some() {
            parts.push("refresh failed".into());
        }
        parts.push(age);
        parts.retain(|p| !p.is_empty());
        parts.join(" · ")
    }

    fn empty_panel(f: &mut Frame, area: Rect, cx: &Cx, title: &str, note: String, msg: &str) {
        let b = panel_note(&cx.theme, title, note, true);
        let inner = b.inner(area);
        f.render_widget(b, area);
        widgets::empty(f, inner, &cx.theme, msg);
    }

    fn render_positions(&mut self, f: &mut Frame, area: Rect, cx: &Cx) {
        let t = &cx.theme;
        if Self::state_panel(f, area, cx, "Positions", self.pos.loading, self.pos.data.is_some(), &self.pos.err) {
            return;
        }
        let items = self.pos.data.take().unwrap_or_default();
        let live = |p: &PosItem| Self::live_pos(cx, p);
        let tot = pos_totals(&items, &live);
        let note = Self::note(vec![format!("{} open", tot.open), format!("{} closed", tot.closed)], &self.pos.err, self.pos.age());
        if items.is_empty() {
            self.pos.data = Some(items);
            Self::empty_panel(f, area, cx, "Positions", note, "No open positions today");
            return;
        }
        let cols = [
            flex("SYMBOL", 18),
            col("PROD", 5, false, 1),
            col("QTY", 9, true, 0),
            col("AVG", 10, true, 3),
            col("LTP", 10, true, 1),
            col("P&L", 12, true, 0),
            col("P&L%", 8, true, 2),
        ];
        let mut rows = vec![];
        let mut dim = vec![];
        for p in &items {
            let l = live(p);
            let (mtm, pc) = (p.mtm(l), p.pnl_pct(l));
            let open = p.is_open();
            let prod_style = Style::new().fg(match p.product.as_str() {
                "MIS" => t.warn,
                "CNC" => t.info,
                _ => t.accent,
            });
            let qty = if open { cell(money(p.units, 0), t.side(p.side())) } else { cell("0", t.faint()) };
            let ltp = p.ltp(l);
            rows.push(vec![
                vec![Span::styled(p.display_symbol().to_string(), t.bold()), Span::styled(format!(" {}", p.exchange), t.muted())],
                cell(p.product.clone(), prod_style),
                qty,
                cell(if open && p.avg > 0.0 { money(p.avg, 2) } else { String::new() }, Style::new()),
                cell(if ltp > 0.0 { money(ltp, 2) } else { String::new() }, Style::new()),
                cell(signed_money(mtm), t.signed(mtm)),
                cell(pct(pc), t.signed(pc)),
            ]);
            dim.push(!open);
        }
        let bold = |n: f64| t.signed(n).add_modifier(Modifier::BOLD).bg(t.surface2);
        let totals = vec![cell("TOTAL", t.header()), vec![], vec![], vec![], vec![], cell(signed_money(tot.mtm), bold(tot.mtm)), vec![]];
        self.pos.data = Some(items);
        self.draw_table(f, area, cx, TableSpec { title: "Positions", note, cols: &cols, rows, dim, totals: Some(totals) });
    }

    fn render_holdings(&mut self, f: &mut Frame, area: Rect, cx: &Cx) {
        let t = &cx.theme;
        if Self::state_panel(f, area, cx, "Holdings", self.hold.loading, self.hold.data.is_some(), &self.hold.err) {
            return;
        }
        let views = self.hold_views(cx);
        let hs = self.hold.data.take().unwrap_or_default();
        let tot = hold_totals(&views);
        let note = Self::note(vec![format!("{} holdings", hs.len()), format!("sort: {} (o)", self.sort.label())], &self.hold.err, self.hold.age());
        if hs.is_empty() {
            self.hold.data = Some(hs);
            Self::empty_panel(f, area, cx, "Holdings", note, "No holdings in your demat account");
            return;
        }
        let cols = [
            flex("SYMBOL", 14),
            col("QTY", 8, true, 2),
            col("AVG", 10, true, 4),
            col("LTP", 10, true, 1),
            col("VALUE", 12, true, 0),
            col("P&L", 12, true, 0),
            col("P&L%", 8, true, 2),
            col("DAY%", 8, true, 3),
            col("ALLOCATION", 15, false, 5),
        ];
        let max_share = views.iter().map(|v| v.value).fold(0.0, f64::max);
        let mut rows = vec![];
        for i in &self.order {
            let (Some(v), Some(h)) = (views.get(*i), hs.get(*i)) else { continue };
            let share = if tot.value > 0.0 { v.value / tot.value } else { 0.0 };
            let rel = if max_share > 0.0 { v.value / max_share } else { 0.0 };
            let b = bar(rel, 8);
            let pad = 8usize.saturating_sub(b.chars().count());
            rows.push(vec![
                cell(h.trading_symbol.trim_end_matches("-EQ").to_string(), t.bold()),
                cell(money(h.quantity, 0), Style::new()),
                cell(money(h.avg, 2), Style::new()),
                cell(if v.ltp > 0.0 { money(v.ltp, 2) } else { String::new() }, Style::new()),
                cell(money(v.value, 2), Style::new()),
                cell(signed_money(v.pnl), t.signed(v.pnl)),
                cell(pct(v.pnl_pct), t.signed(v.pnl)),
                cell(if h.prev_close > 0.0 { pct(v.day_pct) } else { String::new() }, t.signed(v.day_pct)),
                vec![Span::styled(b, t.accent()), Span::raw(" ".repeat(pad)), Span::styled(format!(" {:>5.1}%", share * 100.0), t.muted())],
            ]);
        }
        let bold = |n: f64| t.signed(n).add_modifier(Modifier::BOLD).bg(t.surface2);
        let totals = vec![
            cell("TOTAL", t.header()),
            vec![],
            vec![],
            vec![],
            cell(money(tot.value, 2), t.header().fg(t.fg)),
            cell(signed_money(tot.pnl), bold(tot.pnl)),
            cell(pct(tot.pnl_pct), bold(tot.pnl)),
            cell(pct(tot.day_pct), bold(tot.day)),
            vec![],
        ];
        self.hold.data = Some(hs);
        self.draw_table(f, area, cx, TableSpec { title: "Holdings", note, cols: &cols, rows, dim: vec![], totals: Some(totals) });
    }

    fn render_funds(&mut self, f: &mut Frame, area: Rect, cx: &Cx) {
        let t = &cx.theme;
        if Self::state_panel(f, area, cx, "Funds", self.funds.loading, self.funds.data.is_some(), &self.funds.err) {
            return;
        }
        let rows = self.funds.data.take().unwrap_or_default();
        let ms = margin_split(&rows);
        let note = Self::note(vec![], &self.funds.err, self.funds.age());
        let [util, list] = Layout::vertical([Constraint::Length(if area.height >= 12 { 5 } else { 0 }), Constraint::Min(1)]).areas(area);
        if util.height > 0 {
            let b = panel(t, "Margin utilisation", false);
            let inner = b.inner(util);
            f.render_widget(b, util);
            let color = if ms.util < 0.6 {
                t.up
            } else if ms.util < 0.85 {
                t.warn
            } else {
                t.down
            };
            let w = inner.width.saturating_sub(8);
            let filled = bar(ms.util, w);
            let track = "░".repeat((w as usize).saturating_sub(filled.chars().count()));
            let l1 = Line::from(vec![
                Span::styled("Available ", t.muted()),
                Span::styled(money(ms.avail, 2), t.bold()),
                Span::styled("   Used ", t.muted()),
                Span::styled(money(ms.used, 2), t.bold()),
            ]);
            let l2 = Line::from(vec![
                Span::styled(filled, Style::new().fg(color)),
                Span::styled(track, t.faint()),
                Span::styled(format!(" {:>5.1}%", ms.util * 100.0), Style::new().fg(color)),
            ]);
            f.render_widget(Paragraph::new(vec![l1, l2]), inner);
        }
        let b = panel_note(t, "Funds", note, true);
        let inner = b.inner(list);
        f.render_widget(b, list);
        if rows.is_empty() {
            widgets::empty(f, inner, t, "No fund details returned");
            self.funds.data = Some(rows);
            return;
        }
        let rh = inner.height as usize;
        self.page = rh.max(1);
        let sel = self.sel[2].min(rows.len() - 1);
        let mut off = self.off[2].min(rows.len().saturating_sub(rh));
        if sel < off {
            off = sel;
        } else if rh > 0 && sel >= off + rh {
            off = sel + 1 - rh;
        }
        self.off[2] = off;
        self.rows_rect = Rect { height: rh as u16, ..inner };
        let lw = rows.iter().map(|(k, _)| k.chars().count()).max().unwrap_or(10).min(inner.width as usize / 2);
        let vw = (inner.width as usize).saturating_sub(lw + 2).min(24);
        for (k, (name, v)) in rows.iter().enumerate().skip(off).take(rh) {
            let pnl = model::is_pnl_key(name);
            let vs = if pnl { signed_money(*v) } else { money(*v, 2) };
            let st = if pnl { t.signed(*v) } else { t.bold() };
            let label: String = name.chars().take(lw).collect();
            let line = Line::from(vec![Span::styled(format!(" {label:<lw$}"), t.muted()), Span::styled(format!("{vs:>vw$}"), st)]).style(if k == sel {
                t.selected()
            } else {
                Style::new()
            });
            f.render_widget(Paragraph::new(line), Rect { x: inner.x, y: inner.y + (k - off) as u16, width: inner.width, height: 1 });
        }
        self.funds.data = Some(rows);
    }
}

/* ------------------------------------------------------------------ tests */

#[cfg(test)]
mod tests {
    use super::model::fixtures::*;
    use super::*;
    use crate::feed::Tick;
    use crate::tui::widgets::{snapshot, test_cx};

    fn loaded() -> PortfolioView {
        let mut v = PortfolioView::new();
        v.pos.data = Some(position_items());
        v.hold.data = Some(holdings());
        v.funds.data = Some(fund_rows());
        let cx = test_cx();
        v.resort(&cx);
        v
    }

    fn key(c: KeyCode) -> KeyEvent {
        KeyEvent::new(c, KeyModifiers::NONE)
    }

    fn shot(v: &mut PortfolioView, cx: &Cx, w: u16, h: u16) -> String {
        let s = snapshot(w, h, |f| v.render(f, f.area(), cx));
        if std::env::var_os("PF_SNAPSHOT").is_some() {
            println!("--- {:?} {w}x{h}\n{s}", v.tab);
        }
        s
    }

    #[test]
    fn snapshots_all_tabs_all_sizes() {
        let mut cx = test_cx();
        cx.ticks.insert((1, 2885), Tick { ltp: Some(2930.0), ..Default::default() });
        for (w, h) in [(160, 45), (120, 32), (80, 24), (250, 70), (60, 14), (40, 8)] {
            let mut v = loaded();
            for tab in Tab::ALL {
                v.tab = tab;
                let s = shot(&mut v, &cx, w, h);
                if w >= 80 && h >= 24 {
                    match tab {
                        Tab::Positions => assert!(s.contains("RELIANCE") && s.contains("TOTAL") && s.contains("Day P&L"), "{s}"),
                        Tab::Holdings => assert!(s.contains("HDFCBANK") && s.contains("TOTAL"), "{s}"),
                        Tab::Funds => assert!(s.contains("Opening Balance") && s.contains("Margin utilisation"), "{s}"),
                    }
                }
            }
        }
    }

    #[test]
    fn live_tick_changes_pnl() {
        let mut cx = test_cx();
        let mut v = loaded();
        let a = shot(&mut v, &cx, 120, 32);
        assert!(a.contains("+1,550.00"), "{a}");
        cx.ticks.insert((1, 2885), Tick { ltp: Some(2900.0), ..Default::default() });
        let b = shot(&mut v, &cx, 120, 32);
        assert!(!b.contains("+1,550.00"), "{b}");
    }

    #[test]
    fn states_loading_error_empty() {
        let cx = test_cx();
        let mut v = PortfolioView::new();
        v.pos.loading = true;
        assert!(shot(&mut v, &cx, 100, 30).contains("Loading"));
        v.pos.loading = false;
        v.pos.err = Some("Sign in to see your portfolio".into());
        let s = shot(&mut v, &cx, 100, 30);
        assert!(s.contains("Sign in") && s.contains("retry"), "{s}");
        v.pos.err = None;
        v.pos.data = Some(vec![]);
        v.hold.data = Some(vec![]);
        v.funds.data = Some(vec![]);
        assert!(shot(&mut v, &cx, 100, 30).contains("No open positions"));
        v.tab = Tab::Holdings;
        assert!(shot(&mut v, &cx, 100, 30).contains("No holdings"));
        v.tab = Tab::Funds;
        assert!(shot(&mut v, &cx, 100, 30).contains("No fund details"));
    }

    #[test]
    fn keys_navigate_and_switch() {
        let mut cx = test_cx();
        let mut v = loaded();
        assert!(v.on_key(key(KeyCode::Down), &mut cx));
        assert_eq!(v.sel[0], 1);
        assert!(v.on_key(key(KeyCode::Char('G')), &mut cx));
        assert_eq!(v.sel[0], 3);
        assert!(v.on_key(key(KeyCode::Char('g')), &mut cx));
        assert_eq!(v.sel[0], 0);
        assert!(v.on_key(key(KeyCode::Tab), &mut cx));
        assert_eq!(v.tab, Tab::Holdings);
        assert!(v.on_key(key(KeyCode::Char('o')), &mut cx));
        assert_eq!(v.sort, HoldSort::Pnl);
        assert!(v.on_key(key(KeyCode::Char('[')), &mut cx));
        assert_eq!(v.tab, Tab::Positions);
        // 'o' on positions falls through to the shell (option chain)
        assert!(!v.on_key(key(KeyCode::Char('o')), &mut cx));
        assert!(v.selected().is_some());
        assert!(v.on_key(key(KeyCode::Enter), &mut cx));
        assert!(cx.req_goto.is_some());
    }

    #[test]
    fn exit_opens_confirm_and_respects_read_only() {
        let mut cx = test_cx();
        let mut v = loaded();
        v.on_key(key(KeyCode::Char('x')), &mut cx);
        assert!(cx.req_modal.is_some(), "confirm opens");
        cx.req_modal = None;
        v.on_key(key(KeyCode::Char('X')), &mut cx);
        assert!(cx.req_modal.is_some());
        cx.req_modal = None;
        v.on_key(key(KeyCode::Char('v')), &mut cx);
        assert!(cx.req_modal.is_some());
        cx.req_modal = None;
        cx.read_only = true;
        v.on_key(key(KeyCode::Char('x')), &mut cx);
        assert!(cx.req_modal.is_none());
        assert!(!cx.toasts.is_empty());
        shot(&mut v, &cx, 100, 30);
        assert!(v.hints().iter().any(|h| h.0 == "read-only"));
    }

    #[test]
    fn closed_position_cannot_exit() {
        let mut cx = test_cx();
        let mut v = loaded();
        v.sel[0] = 3; // INFY, closed
        v.on_key(key(KeyCode::Char('x')), &mut cx);
        assert!(cx.req_modal.is_none());
    }

    #[test]
    fn stale_results_are_ignored() {
        let mut cx = test_cx();
        let mut v = PortfolioView::new();
        let _ = v.pos.begin();
        let _ = v.pos.begin(); // seq 2
        let done = JobDone { owner: ID, tag: "pos:1".into(), result: Ok(Box::new(PosLoad(position_items()))) };
        v.on_job(done, &mut cx);
        assert!(v.pos.data.is_none() && v.pos.loading);
        let done = JobDone { owner: ID, tag: "pos:2".into(), result: Ok(Box::new(PosLoad(position_items()))) };
        v.on_job(done, &mut cx);
        assert!(v.pos.data.is_some() && !v.pos.loading);
    }

    #[test]
    fn outcome_unknown_warns() {
        let mut cx = test_cx();
        let mut v = PortfolioView::new();
        let done = JobDone { owner: ID, tag: "act:exit".into(), result: Err(Error::hinted("OutcomeUnknown", "timeout", "check")) };
        v.on_job(done, &mut cx);
        assert!(cx.toasts.iter().any(|t| t.text.contains("outcome unknown")));
    }

    #[test]
    fn mouse_selects_row() {
        let mut cx = test_cx();
        let mut v = loaded();
        shot(&mut v, &cx, 120, 32);
        let r = v.rows_rect;
        let m = MouseEvent { kind: MouseEventKind::Down(MouseButton::Left), column: r.x + 2, row: r.y + 2, modifiers: KeyModifiers::NONE };
        assert!(v.on_mouse(m, Rect::default(), &mut cx));
        assert_eq!(v.sel[0], 2);
        let tab = v.tab_rects[1];
        let m = MouseEvent { kind: MouseEventKind::Down(MouseButton::Left), column: tab.1.x + 1, row: tab.1.y, modifiers: KeyModifiers::NONE };
        v.on_mouse(m, Rect::default(), &mut cx);
        assert_eq!(v.tab, Tab::Holdings);
    }
}
