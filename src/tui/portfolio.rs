//! Portfolio workspace: a summary strip over a resizable board of four panes.
//!
//! ```text
//! ┌ Portfolio: invested · current value · day P&L · total P&L ┐
//! ├ Positions ───────────┬ Holdings ─────────────────────────┤
//! ├ Funds (Available / Utilised grid) ─┬ Exposure ─────────────┤
//! ```
//!
//! Tab / Shift-Tab (or a click) moves focus; `z` zooms the focused pane, `=` resizes, dividers drag.
//! Every action works in the focused pane. Data loads in jobs (sequence numbers in the tag drop stale
//! results); prices come live from the feed hub.

mod funds;
pub(crate) mod model;
pub(crate) mod table;

use crate::error::Error;
use crate::feed::FeedMode;
use crate::instruments::Instrument;
use crate::out::money;
use crate::planner;
use crate::tui::core::{Cx, JobDone, View, Ws};
use crate::tui::panes::{Board, Dir, Split};
use crate::tui::theme::Theme;
use crate::tui::widgets::{self, bar, compact, panel, panel_note, pct, signed_money};
use crate::wire::{self, Holding};
use funds::GridRow;
use model::{HoldSort, HoldView, PosItem, hold_totals, hold_view, margin_split, pos_order, pos_totals, sort_order, sort_positions};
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

/// Pane numbers: the order Tab walks them in.
const POS: usize = 0;
const HOLD: usize = 1;
const FUNDS: usize = 2;
const EXPO: usize = 3;
const PANES: usize = 4;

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
    board: Board,
    pos: Slot<Vec<PosItem>>,
    hold: Slot<Vec<Holding>>,
    funds: Slot<Vec<(String, f64)>>,
    /// Display order of holdings (indices into `hold.data`), fixed until a reload or a sort change.
    order: Vec<usize>,
    sort: HoldSort,
    /// Positions grouped by product (`u`).
    grouped: bool,
    /// Cursor per pane (row index; for Funds, the first visible line).
    sel: [usize; PANES],
    off: [usize; PANES],
    page: [usize; PANES],
    ro: bool,
    last_frame: u64,
    // hit areas from the last render
    pane_rects: [Rect; PANES],
    rows_rects: [Rect; PANES],
}

impl PortfolioView {
    pub fn new() -> Self {
        let splits = vec![Split::new("portfolio.main", Dir::V, 56), Split::new("portfolio.top", Dir::H, 46), Split::new("portfolio.bottom", Dir::H, 62)];
        PortfolioView {
            board: Board::new(PANES, splits),
            pos: Slot::new(),
            hold: Slot::new(),
            funds: Slot::new(),
            order: vec![],
            sort: HoldSort::Value,
            grouped: false,
            sel: [0; PANES],
            off: [0; PANES],
            page: [10; PANES],
            ro: false,
            last_frame: 0,
            pane_rects: [Rect::ZERO; PANES],
            rows_rects: [Rect::ZERO; PANES],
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

    fn fi(&self) -> usize {
        self.board.focus.min(PANES - 1)
    }

    fn funds_rows(&self) -> usize {
        self.funds.data.as_deref().map_or(0, |r| {
            let g = funds::grid(r);
            if g.split { g.rows().len() } else { g.available.len().max(g.utilised.len()) + 1 }
        })
    }

    fn len(&self, pane: usize) -> usize {
        match pane {
            POS => self.pos.data.as_ref().map_or(0, Vec::len),
            HOLD => self.order.len(),
            FUNDS => self.funds_rows(),
            _ => 0,
        }
    }

    fn mv_in(&mut self, pane: usize, to: i64) {
        let n = self.len(pane);
        self.sel[pane] = if n == 0 { 0 } else { to.clamp(0, n as i64 - 1) as usize };
    }

    fn mv(&mut self, to: i64) {
        self.mv_in(self.fi(), to);
    }

    fn step_in(&mut self, pane: usize, d: i64) {
        let cur = self.sel[pane] as i64;
        self.mv_in(pane, cur.saturating_add(d));
    }

    fn step(&mut self, d: i64) {
        self.step_in(self.fi(), d);
    }

    fn selected_pos(&self) -> Option<&PosItem> {
        let d = self.pos.data.as_ref()?;
        let o = pos_order(d, self.grouped);
        d.get(*o.get(self.sel[POS])?)
    }

    fn selected_holding(&self) -> Option<&Holding> {
        let i = *self.order.get(self.sel[HOLD])?;
        self.hold.data.as_ref()?.get(i)
    }

    fn focus_pane(&mut self, pane: usize) {
        self.board.focus = pane.min(PANES - 1);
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

    /// Keep the cursor on the same position across reloads and regroupings.
    fn pos_loaded(&mut self, v: Vec<PosItem>) {
        let key = self.selected_pos().map(|p| (p.ex, p.token, p.product.clone()));
        let o = pos_order(&v, self.grouped);
        let found = key.and_then(|k| o.iter().position(|i| (v[*i].ex, v[*i].token, v[*i].product.clone()) == k));
        self.pos.data = Some(v);
        if let Some(i) = found {
            self.sel[POS] = i;
        }
        self.sel[POS] = self.sel[POS].min(o.len().saturating_sub(1));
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
                        self.pos_loaded(v);
                        self.pos.err = None;
                        self.pos.at = Some(Instant::now());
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
                        self.sel[HOLD] = self.sel[HOLD].min(self.order.len().saturating_sub(1));
                    }
                    Err(e) => self.hold.err = Some(Self::fail_text(&e)),
                }
                self.subscribe(cx);
            }
            "funds" if seq == self.funds.seq => {
                self.funds.loading = false;
                match done.take::<FundsLoad>() {
                    Ok(FundsLoad(v)) => {
                        self.funds.data = Some(v);
                        self.funds.err = None;
                        self.funds.at = Some(Instant::now());
                        self.sel[FUNDS] = self.sel[FUNDS].min(self.funds_rows().saturating_sub(1));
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
        if self.board.on_key(key) {
            return true;
        }
        let pane = self.fi();
        match key.code {
            KeyCode::Char(']') | KeyCode::Tab => self.board.next_pane(),
            KeyCode::Char('[') | KeyCode::BackTab => self.board.prev_pane(),
            KeyCode::Down | KeyCode::Char('j') => self.step(1),
            KeyCode::Up | KeyCode::Char('k') => self.step(-1),
            KeyCode::PageDown => self.step(self.page[pane] as i64),
            KeyCode::PageUp => self.step(-(self.page[pane] as i64)),
            KeyCode::Home | KeyCode::Char('g') => self.mv(0),
            KeyCode::End | KeyCode::Char('G') => self.mv(i64::MAX / 2),
            KeyCode::Char('r') => {
                self.load_all(cx);
                cx.info("Refreshing portfolio");
            }
            KeyCode::Enter if pane == POS || pane == HOLD => match self.selected() {
                Some(i) => cx.goto(Ws::Chart, Some(i)),
                None => return false,
            },
            KeyCode::Char('x') if pane == POS => self.exit_one(cx),
            KeyCode::Char('X') if pane == POS => self.exit_all(cx),
            KeyCode::Char('v') if pane == POS => self.convert(cx),
            KeyCode::Char('u') if pane == POS => {
                self.grouped = !self.grouped;
                cx.info(if self.grouped { "Positions grouped by product" } else { "Positions ungrouped" });
                self.mv(0);
            }
            KeyCode::Char('o' | 'S') if pane == HOLD => {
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
        if self.board.on_mouse(m) {
            return true;
        }
        let inside = |r: Rect| m.column >= r.x && m.column < r.x + r.width && m.row >= r.y && m.row < r.y + r.height;
        let Some(pane) = (0..PANES).find(|i| inside(self.pane_rects[*i])) else { return false };
        match m.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                self.focus_pane(pane);
                let r = self.rows_rects[pane];
                if (pane == POS || pane == HOLD) && inside(r) {
                    let i = self.off[pane] + (m.row - r.y) as usize;
                    if i < self.len(pane) {
                        self.mv_in(pane, i as i64);
                    }
                }
                true
            }
            MouseEventKind::ScrollDown => {
                self.step_in(pane, 3);
                true
            }
            MouseEventKind::ScrollUp => {
                self.step_in(pane, -3);
                true
            }
            _ => false,
        }
    }

    fn selected(&self) -> Option<Instrument> {
        match self.fi() {
            POS => self.selected_pos().and_then(PosItem::instrument),
            HOLD => self.selected_holding().and_then(model::holding_instrument),
            _ => None,
        }
    }

    fn hints(&self) -> Vec<(&'static str, &'static str)> {
        if let Some(m) = self.board.mode_hint() {
            return vec![("=", m)];
        }
        let mut h = vec![("Tab", "pane")];
        match self.fi() {
            POS => {
                h.extend([("j/k", "move"), ("Enter", "chart")]);
                if self.ro {
                    h.push(("read-only", "orders disabled"));
                } else {
                    h.extend([("x", "exit"), ("X", "exit all"), ("v", "convert"), ("b/s", "buy/sell")]);
                }
                h.push(("u", "group"));
            }
            HOLD => {
                h.extend([("j/k", "move"), ("Enter", "chart"), ("o", "sort")]);
                if !self.ro {
                    h.push(("b/s", "buy/sell"));
                }
            }
            FUNDS => h.push(("j/k", "scroll")),
            _ => {}
        }
        h.push(("r", "refresh"));
        h.extend(Board::HINTS);
        h
    }

    fn render(&mut self, f: &mut Frame, area: Rect, cx: &Cx) {
        self.ro = cx.read_only;
        self.last_frame = cx.frame;
        self.pane_rects = [Rect::ZERO; PANES];
        self.rows_rects = [Rect::ZERO; PANES];
        let strip_h = if area.height >= 16 { 3 } else { 1 };
        let [strip, body] = Layout::vertical([Constraint::Length(strip_h), Constraint::Min(1)]).areas(area);
        self.render_strip(f, strip, cx);
        let [top, bottom] = self.board.split(0, body);
        let [pos, hold] = self.board.split(1, top);
        let [funds, expo] = self.board.split(2, bottom);
        let rects = self.board.zoomed(body, [pos, hold, funds, expo]);
        self.pane_rects = rects;
        for (i, r) in rects.into_iter().enumerate() {
            if r.width == 0 || r.height == 0 {
                continue;
            }
            match i {
                POS => self.render_positions(f, r, cx),
                HOLD => self.render_holdings(f, r, cx),
                FUNDS => self.render_funds(f, r, cx),
                _ => self.render_expo(f, r, cx),
            }
        }
        self.board.render_dividers(f, cx);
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

fn clip(s: &str, w: usize) -> String {
    if s.chars().count() <= w { s.to_string() } else { s.chars().take(w.saturating_sub(1)).chain(std::iter::once('…')).collect() }
}

struct TableSpec<'a> {
    title: &'a str,
    note: String,
    cols: &'a [Col],
    rows: Vec<Vec<Cell>>,
    dim: Vec<bool>,
    totals: Option<Vec<Cell>>,
}

/// One figure of the summary strip.
struct Metric {
    label: &'static str,
    n: Option<f64>,
    signed: bool,
    sub: Option<(String, Style)>,
}

impl PortfolioView {
    fn render_strip(&self, f: &mut Frame, area: Rect, cx: &Cx) {
        let t = &cx.theme;
        let busy = self.pos.loading || self.hold.loading || self.funds.loading;
        let inner = if area.height >= 3 {
            let note = if busy { format!("{} updating", widgets::spinner(cx.frame)) } else { self.pos.age() };
            let b = if note.is_empty() { panel(t, "Portfolio", false) } else { panel_note(t, "Portfolio", note, false) };
            let inner = b.inner(area);
            f.render_widget(b, area);
            inner
        } else {
            area
        };
        if inner.height == 0 || inner.width == 0 {
            return;
        }
        let pt = self.pos.data.as_ref().map(|d| pos_totals(d, &|p| Self::live_pos(cx, p)));
        let ht = self.hold.data.as_ref().map(|_| hold_totals(&self.hold_views(cx)));
        let sum = |a: Option<f64>, b: Option<f64>| match (a, b) {
            (None, None) => None,
            (a, b) => Some(a.unwrap_or(0.0) + b.unwrap_or(0.0)),
        };
        let muted = |s: String| Some((s, t.muted()));
        let metrics = [
            Metric {
                label: "Invested",
                n: ht.as_ref().map(|h| h.invested),
                signed: false,
                sub: ht.as_ref().and_then(|_| muted(format!("{} holdings", self.hold.data.as_ref().map_or(0, Vec::len)))),
            },
            Metric { label: "Current", n: ht.as_ref().map(|h| h.value), signed: false, sub: ht.as_ref().map(|h| (pct(h.pnl_pct), t.signed(h.pnl))) },
            Metric {
                label: "Day P&L",
                n: sum(pt.as_ref().map(|p| p.mtm), ht.as_ref().map(|h| h.day)),
                signed: true,
                sub: pt.as_ref().and_then(|p| muted(format!("{} open", p.open))),
            },
            Metric { label: "Total P&L", n: sum(pt.as_ref().map(|p| p.mtm), ht.as_ref().map(|h| h.pnl)), signed: true, sub: None },
        ];
        let cols = Layout::horizontal([Constraint::Ratio(1, 4); 4]).split(inner);
        for (m, r) in metrics.iter().zip(cols.iter()) {
            f.render_widget(Paragraph::new(Self::metric_line(t, m, r.width as usize)), *r);
        }
    }

    fn metric_line(t: &Theme, m: &Metric, w: usize) -> Line<'static> {
        let label = format!(" {} ", m.label);
        let avail = w.saturating_sub(label.chars().count() + 1);
        let (val, st) = match m.n {
            None => ("—".to_string(), t.muted()),
            Some(n) if m.signed => (signed_fit(n, avail), t.signed(n)),
            Some(n) => (fit_money(n, avail), t.bold()),
        };
        let mut spans = vec![Span::styled(label.clone(), t.muted()), Span::styled(val.clone(), st.add_modifier(Modifier::BOLD))];
        if let Some((s, sst)) = &m.sub
            && label.chars().count() + val.chars().count() + 1 + s.chars().count() < w
        {
            spans.push(Span::raw(" "));
            spans.push(Span::styled(s.clone(), *sst));
        }
        Line::from(spans)
    }

    /// Panel + header + rows + totals; stores the hit area for the mouse.
    fn draw_table(&mut self, f: &mut Frame, area: Rect, cx: &Cx, pane: usize, spec: TableSpec) {
        let t = &cx.theme;
        let b = panel_note(t, spec.title, spec.note, self.board.is_focused(pane));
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
        self.page[pane] = rh.max(1);
        let n = spec.rows.len();
        let sel = self.sel[pane].min(n.saturating_sub(1));
        let mut off = self.off[pane].min(n.saturating_sub(rh));
        if sel < off {
            off = sel;
        } else if rh > 0 && sel >= off + rh {
            off = sel + 1 - rh;
        }
        self.off[pane] = off;
        self.rows_rects[pane] = Rect { x: inner.x, y: inner.y + 1, width: inner.width, height: rh as u16 };
        let focused = self.board.is_focused(pane);
        for (k, cells) in spec.rows.iter().enumerate().skip(off).take(rh) {
            // The cursor row is bright only in the focused pane; elsewhere it is a quiet marker.
            let base = if k == sel && focused {
                t.selected()
            } else if k == sel {
                Style::new().bg(t.surface2)
            } else {
                Style::new()
            };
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
    #[allow(clippy::too_many_arguments)] // a pane's whole state, passed flat
    fn state_panel(f: &mut Frame, area: Rect, cx: &Cx, title: &str, focused: bool, loading: bool, has_data: bool, err: &Option<String>) -> bool {
        if has_data {
            return false;
        }
        let t = &cx.theme;
        let b = panel(t, title, focused);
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

    /// Panel note from parts, skipping empty ones; a narrow pane keeps only the first part.
    fn note(mut parts: Vec<String>, err: &Option<String>, age: String, width: u16) -> String {
        if width < 56 {
            parts.truncate(1);
            if err.is_some() {
                parts.push("refresh failed".into());
            }
        } else {
            if err.is_some() {
                parts.push("refresh failed".into());
            }
            parts.push(age);
        }
        parts.retain(|p| !p.is_empty());
        parts.join(" · ")
    }

    #[allow(clippy::too_many_arguments)] // a pane's whole state, passed flat
    fn empty_panel(&self, f: &mut Frame, area: Rect, cx: &Cx, pane: usize, title: &str, note: String, msg: &str) {
        let b = panel_note(&cx.theme, title, note, self.board.is_focused(pane));
        let inner = b.inner(area);
        f.render_widget(b, area);
        widgets::empty(f, inner, &cx.theme, msg);
    }

    fn render_positions(&mut self, f: &mut Frame, area: Rect, cx: &Cx) {
        let t = &cx.theme;
        let focused = self.board.is_focused(POS);
        if Self::state_panel(f, area, cx, "Positions", focused, self.pos.loading, self.pos.data.is_some(), &self.pos.err) {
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
        let spec = {
            let items = self.pos.data.as_deref().unwrap_or(&[]);
            let live = |p: &PosItem| Self::live_pos(cx, p);
            let tot = pos_totals(items, &live);
            let mut parts = vec![format!("{} open", tot.open), format!("{} closed", tot.closed)];
            if self.grouped {
                parts.insert(0, "by product".into());
            }
            let note = Self::note(parts, &self.pos.err, self.pos.age(), area.width);
            if items.is_empty() {
                return self.empty_panel(f, area, cx, POS, "Positions", note, "No positions today");
            }
            let mut rows = vec![];
            let mut dim = vec![];
            for i in pos_order(items, self.grouped) {
                let p = &items[i];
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
            TableSpec { title: "Positions", note, cols: &cols, rows, dim, totals: Some(totals) }
        };
        self.draw_table(f, area, cx, POS, spec);
    }

    fn render_holdings(&mut self, f: &mut Frame, area: Rect, cx: &Cx) {
        let t = &cx.theme;
        let focused = self.board.is_focused(HOLD);
        if Self::state_panel(f, area, cx, "Holdings", focused, self.hold.loading, self.hold.data.is_some(), &self.hold.err) {
            return;
        }
        let views = self.hold_views(cx);
        let tot = hold_totals(&views);
        let hs = self.hold.data.as_deref().unwrap_or(&[]);
        let note = Self::note(vec![format!("{} holdings", hs.len()), format!("sort: {} (o)", self.sort.label())], &self.hold.err, self.hold.age(), area.width);
        if hs.is_empty() {
            return self.empty_panel(f, area, cx, HOLD, "Holdings", note, "No holdings");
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
        self.draw_table(f, area, cx, HOLD, TableSpec { title: "Holdings", note, cols: &cols, rows, dim: vec![], totals: Some(totals) });
    }

    fn render_funds(&mut self, f: &mut Frame, area: Rect, cx: &Cx) {
        let t = &cx.theme;
        let focused = self.board.is_focused(FUNDS);
        if Self::state_panel(f, area, cx, "Funds", focused, self.funds.loading, self.funds.data.is_some(), &self.funds.err) {
            return;
        }
        let grid = funds::grid(self.funds.data.as_deref().unwrap_or(&[]));
        let note = Self::note(vec![], &self.funds.err, self.funds.age(), area.width);
        let b = panel_note(t, "Funds", note, focused);
        let inner = b.inner(area);
        f.render_widget(b, area);
        if grid.is_empty() {
            widgets::empty(f, inner, t, "No fund details returned");
            return;
        }
        if inner.height < 2 || inner.width < 12 {
            return;
        }
        let w = inner.width as usize;
        let side_by_side = !grid.split && w >= 66;
        let lines: Vec<Line> = if side_by_side {
            // Flat data: Available on the left, Utilised on the right, so the width is used.
            let hw = (w - 2) / 2;
            let vw = 15.min(hw.saturating_sub(12));
            let col = |head: &'static str, items: &[funds::FundLine], k: usize| -> Vec<Span<'static>> {
                if k == 0 {
                    let gap = hw.saturating_sub(head.len() + 1 + 6);
                    return vec![
                        Span::styled(format!(" {head}"), Style::new().fg(t.accent).add_modifier(Modifier::BOLD)),
                        Span::styled(format!("{}{:>6}", " ".repeat(gap), "Amount"), t.faint()),
                    ];
                }
                match items.get(k - 1) {
                    Some(l) => Self::fund_item(t, l, hw.saturating_sub(vw + 2), vw, false),
                    None => vec![Span::raw(" ".repeat(hw))],
                }
            };
            let n = grid.available.len().max(grid.utilised.len()) + 1;
            (0..n)
                .map(|k| {
                    let mut left = col("Available", &grid.available, k);
                    let used: usize = left.iter().map(|s| s.content.chars().count()).sum();
                    left.push(Span::raw(" ".repeat(hw.saturating_sub(used) + 2)));
                    left.extend(if grid.utilised.is_empty() { vec![] } else { col("Utilised", &grid.utilised, k) });
                    Line::from(left)
                })
                .collect()
        } else {
            let ncols = if grid.split { 3 } else { 1 };
            let vw = (w.saturating_sub(10) / ncols).clamp(6, 15);
            let lw = w.saturating_sub(ncols * (vw + 1)).max(4);
            let mut lines: Vec<Line> = vec![];
            for r in grid.rows() {
                match r {
                    GridRow::Gap => lines.push(Line::raw("")),
                    GridRow::Head(h) => lines.push(Line::from(Span::styled(format!(" {h}"), Style::new().fg(t.accent).add_modifier(Modifier::BOLD)))),
                    GridRow::Item(l) => lines.push(Line::from(Self::fund_item(t, l, lw.saturating_sub(1), vw, grid.split))),
                }
            }
            lines
        };
        // pinned column titles (stacked grid only; side-by-side puts them in the section heads)
        let titled = !side_by_side;
        if titled {
            let ncols = if grid.split { 3 } else { 1 };
            let vw = (w.saturating_sub(10) / ncols).clamp(6, 15);
            let lw = w.saturating_sub(ncols * (vw + 1)).max(4);
            let titles: &[&str] = if grid.split { &["Equity", "Commodity", "All"] } else { &["Amount"] };
            let mut head = vec![Span::raw(" ".repeat(lw))];
            head.extend(titles.iter().map(|s| Span::styled(format!(" {:>vw$}", clip(s, vw)), t.header())));
            f.render_widget(Paragraph::new(Line::from(head).style(t.header())), Rect { height: 1, ..inner });
        }
        let top = u16::from(titled);
        let rh = (inner.height - top) as usize;
        self.page[FUNDS] = rh.max(1);
        let off = self.sel[FUNDS].min(lines.len().saturating_sub(rh));
        self.sel[FUNDS] = off;
        self.off[FUNDS] = off;
        for (k, line) in lines.into_iter().skip(off).take(rh).enumerate() {
            f.render_widget(Paragraph::new(line), Rect { x: inner.x, y: inner.y + top + k as u16, width: inner.width, height: 1 });
        }
    }

    /// One fund line: label in `lw` cells, then the value column(s), each `vw` wide. Total width 1 + lw + ncols * (vw + 1).
    fn fund_item(t: &Theme, l: &funds::FundLine, lw: usize, vw: usize, split: bool) -> Vec<Span<'static>> {
        let mut spans = vec![Span::styled(format!(" {:<lw$}", clip(&l.label, lw)), t.muted())];
        let vals: Vec<Option<f64>> = if split { vec![l.eq, l.com, l.all] } else { vec![l.all.or(l.eq).or(l.com)] };
        for v in vals {
            let (text, st) = match v {
                None => (String::new(), Style::new()),
                Some(n) if n == 0.0 => (money(n, 2), t.faint()),
                Some(n) if l.is_pnl() => (signed_money(n), t.signed(n)),
                Some(n) => (money(n, 2), Style::new().fg(t.fg)),
            };
            spans.push(Span::styled(format!(" {:>vw$}", clip(&text, vw)), st));
        }
        spans
    }

    /// Margin use, P&L by segment and the largest holdings, as bars.
    fn render_expo(&mut self, f: &mut Frame, area: Rect, cx: &Cx) {
        let t = &cx.theme;
        let b = panel(t, "Exposure", self.board.is_focused(EXPO));
        let inner = b.inner(area);
        f.render_widget(b, area);
        if inner.height == 0 || inner.width < 14 {
            return;
        }
        if self.pos.data.is_none() && self.hold.data.is_none() && self.funds.data.is_none() {
            if self.pos.loading || self.hold.loading || self.funds.loading {
                widgets::loading(f, inner, cx, "Loading exposure");
            } else {
                widgets::empty(f, inner, t, "Nothing to show yet");
            }
            return;
        }
        let w = inner.width as usize;
        let head = |s: &str| Line::from(Span::styled(s.to_string(), Style::new().fg(t.accent).add_modifier(Modifier::BOLD)));
        let mut lines: Vec<Line> = vec![];

        // margin use
        if let Some(rows) = self.funds.data.as_deref() {
            let ms = margin_split(rows);
            let color = if ms.util < 0.6 {
                t.up
            } else if ms.util < 0.85 {
                t.warn
            } else {
                t.down
            };
            lines.push(head("Margin used"));
            let bw = w.saturating_sub(8) as u16;
            let filled = bar(ms.util, bw);
            let track = "░".repeat((bw as usize).saturating_sub(filled.chars().count()));
            lines.push(Line::from(vec![
                Span::styled(filled, Style::new().fg(color)),
                Span::styled(track, t.faint()),
                Span::styled(format!(" {:>5.1}%", ms.util * 100.0), Style::new().fg(color)),
            ]));
            lines.push(Line::from(vec![
                Span::styled("Free ", t.muted()),
                Span::styled(fit_money(ms.avail, w.saturating_sub(24).max(8)), t.bold()),
                Span::styled("  Used ", t.muted()),
                Span::styled(fit_money(ms.used, w.saturating_sub(24).max(8)), t.bold()),
            ]));
        }

        // P&L by segment (exchange)
        if let Some(items) = self.pos.data.as_deref() {
            let mut seg: Vec<(String, f64, usize)> = vec![];
            for p in items {
                let m = p.mtm(Self::live_pos(cx, p));
                match seg.iter_mut().find(|s| s.0 == p.exchange) {
                    Some(s) => {
                        s.1 += m;
                        s.2 += usize::from(p.is_open());
                    }
                    None => seg.push((p.exchange.clone(), m, usize::from(p.is_open()))),
                }
            }
            seg.sort_by(|a, b| b.1.abs().total_cmp(&a.1.abs()));
            if !seg.is_empty() {
                if !lines.is_empty() {
                    lines.push(Line::raw(""));
                }
                lines.push(head("P&L by segment"));
                let max = seg.iter().map(|s| s.1.abs()).fold(0.0, f64::max);
                let vw = 12usize.min(w / 2);
                let bw = w.saturating_sub(5 + vw + 2).min(24) as u16;
                for (ex, m, open) in seg {
                    let b = bar(if max > 0.0 { m.abs() / max } else { 0.0 }, bw);
                    let pad = " ".repeat((bw as usize).saturating_sub(b.chars().count()));
                    lines.push(Line::from(vec![
                        Span::styled(format!("{:<5}", clip(&ex, 5)), t.muted()),
                        Span::styled(b, t.signed(m)),
                        Span::raw(pad),
                        Span::styled(format!(" {:>vw$}", signed_fit(m, vw)), t.signed(m)),
                        Span::styled(if open > 0 { format!(" {open}") } else { String::new() }, t.faint()),
                    ]));
                }
            }
        }

        // largest holdings
        if self.hold.data.is_some() {
            let views = self.hold_views(cx);
            let tot = hold_totals(&views);
            let hs = self.hold.data.as_deref().unwrap_or(&[]);
            let mut top: Vec<(&str, f64)> = views.iter().filter_map(|v| hs.get(v.idx).map(|h| (h.trading_symbol.trim_end_matches("-EQ"), v.value))).collect();
            top.sort_by(|a, b| b.1.total_cmp(&a.1));
            top.truncate(5);
            if !top.is_empty() && tot.value > 0.0 {
                if !lines.is_empty() {
                    lines.push(Line::raw(""));
                }
                lines.push(head("Largest holdings"));
                let bw = w.saturating_sub(10 + 7).min(24) as u16;
                for (sym, v) in top {
                    let share = v / tot.value;
                    lines.push(Line::from(vec![
                        Span::styled(format!("{:<9}", clip(sym, 9)), t.muted()),
                        Span::styled(bar(share, bw), t.accent()),
                        Span::styled(format!(" {:>5.1}%", share * 100.0), t.muted()),
                    ]));
                }
            }
        }

        if lines.is_empty() {
            widgets::empty(f, inner, t, "No exposure to show");
            return;
        }
        for (k, line) in lines.into_iter().take(inner.height as usize).enumerate() {
            f.render_widget(Paragraph::new(line), Rect { x: inner.x, y: inner.y + k as u16, width: inner.width, height: 1 });
        }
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
        // splits persist process-wide in tests: start every view from the default layout
        for s in &mut v.board.splits {
            s.reset();
        }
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
            println!("--- focus {} {w}x{h}\n{s}", v.board.focus);
        }
        s
    }

    fn click(v: &mut PortfolioView, cx: &mut Cx, x: u16, y: u16) -> bool {
        v.on_mouse(MouseEvent { kind: MouseEventKind::Down(MouseButton::Left), column: x, row: y, modifiers: KeyModifiers::NONE }, Rect::default(), cx)
    }

    #[test]
    fn layout_160x45_has_every_pane() {
        let mut cx = test_cx();
        cx.ticks.insert((1, 2885), Tick { ltp: Some(2930.0), ..Default::default() });
        let mut v = loaded();
        let s = shot(&mut v, &cx, 160, 45);
        for want in [
            "Portfolio",
            "Invested",
            "Total P&L",
            "Positions",
            "Holdings",
            "Funds",
            "Exposure",
            "RELIANCE",
            "HDFCBANK",
            "Opening Balance",
            "Available",
            "Utilised",
            "P&L by segment",
            "Margin used",
        ] {
            assert!(s.contains(want), "missing {want}\n{s}");
        }
        // panes do not overlap: positions sits left of holdings, funds below both
        let [p, h, fu, e] = v.pane_rects;
        assert!(p.right() <= h.x && p.y == h.y && p.height == h.height);
        assert!(fu.y >= p.bottom() && fu.right() <= e.x && fu.y == e.y);
        assert_eq!(p.x, 0);
        assert!(h.right() <= 160 && e.right() <= 160 && fu.bottom() <= 45 && e.bottom() <= 45);
        // totals are present in both tables
        assert!(s.matches("TOTAL").count() >= 2, "{s}");
    }

    #[test]
    fn layout_100x30_degrades_cleanly() {
        let cx = test_cx();
        let mut v = loaded();
        let s = shot(&mut v, &cx, 100, 30);
        for want in ["Positions", "Holdings", "Funds", "RELIANCE"] {
            assert!(s.contains(want), "missing {want}\n{s}");
        }
        for r in v.pane_rects {
            assert!(r.right() <= 100 && r.bottom() <= 30);
        }
    }

    #[test]
    fn tiny_sizes_do_not_panic() {
        let cx = test_cx();
        for (w, h) in [(250, 70), (120, 32), (80, 24), (60, 14), (40, 8), (20, 4), (10, 3), (1, 1)] {
            for zoom in [false, true] {
                for focus in 0..PANES {
                    let mut v = loaded();
                    v.board.zoom = zoom;
                    v.board.focus = focus;
                    shot(&mut v, &cx, w, h);
                }
            }
        }
    }

    #[test]
    fn funds_grid_reads_like_the_reference() {
        let cx = test_cx();
        let mut v = loaded();
        v.funds.data = Some(
            [
                ("Opening Balance (Equity)", 100000.0),
                ("Opening Balance (Commodity)", 25000.0),
                ("Pay In", 500.0),
                ("SPAN (Commodity)", 4000.0),
                ("Margin Used", 9000.0),
            ]
            .iter()
            .map(|(k, n)| (k.to_string(), *n))
            .collect(),
        );
        let s = shot(&mut v, &cx, 160, 45);
        assert!(s.contains("Equity") && s.contains("Commodity") && s.contains("1,00,000.00") && s.contains("25,000.00"), "{s}");
        // flat data shows a single amount column
        v.funds.data = Some(fund_rows());
        let s = shot(&mut v, &cx, 160, 45);
        assert!(s.contains("Amount") && !s.contains("Commodity"), "{s}");
    }

    #[test]
    fn live_tick_changes_pnl() {
        let mut cx = test_cx();
        let mut v = loaded();
        let a = shot(&mut v, &cx, 160, 45);
        assert!(a.contains("+1,550.00"), "{a}");
        cx.ticks.insert((1, 2885), Tick { ltp: Some(2900.0), ..Default::default() });
        let b = shot(&mut v, &cx, 160, 45);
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
        let s = shot(&mut v, &cx, 120, 32);
        assert!(s.contains("No positions today") && s.contains("No holdings") && s.contains("No fund details"), "{s}");
    }

    #[test]
    fn focus_moves_with_tab_and_mouse() {
        let mut cx = test_cx();
        let mut v = loaded();
        shot(&mut v, &cx, 160, 45);
        assert_eq!(v.board.focus, POS);
        assert!(v.on_key(key(KeyCode::Tab), &mut cx));
        assert_eq!(v.board.focus, HOLD);
        assert!(v.on_key(key(KeyCode::Tab), &mut cx) && v.on_key(key(KeyCode::Tab), &mut cx));
        assert_eq!(v.board.focus, EXPO);
        assert!(v.on_key(key(KeyCode::Tab), &mut cx));
        assert_eq!(v.board.focus, POS, "wraps");
        assert!(v.on_key(key(KeyCode::BackTab), &mut cx));
        assert_eq!(v.board.focus, EXPO);
        // a click inside a pane focuses it
        let h = v.pane_rects[HOLD];
        assert!(click(&mut v, &mut cx, h.x + 5, h.y + 1));
        assert_eq!(v.board.focus, HOLD);
        let fu = v.pane_rects[FUNDS];
        assert!(click(&mut v, &mut cx, fu.x + 3, fu.y + 2));
        assert_eq!(v.board.focus, FUNDS);
    }

    #[test]
    fn zoom_gives_the_focused_pane_the_body() {
        let mut cx = test_cx();
        let mut v = loaded();
        v.on_key(key(KeyCode::Tab), &mut cx); // holdings
        assert!(v.on_key(key(KeyCode::Char('z')), &mut cx));
        let s = shot(&mut v, &cx, 160, 45);
        assert!(v.pane_rects[HOLD].width == 160 && v.pane_rects[POS] == Rect::ZERO, "{:?}", v.pane_rects);
        assert!(s.contains("HDFCBANK") && !s.contains("Exposure"), "{s}");
        // Tab moves the zoom to the next pane
        v.on_key(key(KeyCode::Tab), &mut cx);
        let s = shot(&mut v, &cx, 160, 45);
        assert!(s.contains("Opening Balance") && !s.contains("HDFCBANK"), "{s}");
        assert!(v.on_key(key(KeyCode::Esc), &mut cx));
        assert!(!v.board.zoom);
    }

    #[test]
    fn dividers_drag_and_keys_resize() {
        let mut cx = test_cx();
        let mut v = loaded();
        shot(&mut v, &cx, 160, 45);
        let (p, h) = (v.pane_rects[POS], v.pane_rects[HOLD]);
        // grab the vertical divider between Positions and Holdings and drag it right
        assert!(click(&mut v, &mut cx, h.x, p.y + 3));
        let drag = MouseEvent { kind: MouseEventKind::Drag(MouseButton::Left), column: 100, row: p.y + 3, modifiers: KeyModifiers::NONE };
        assert!(v.on_mouse(drag, Rect::default(), &mut cx));
        let up = MouseEvent { kind: MouseEventKind::Up(MouseButton::Left), ..drag };
        assert!(v.on_mouse(up, Rect::default(), &mut cx));
        shot(&mut v, &cx, 160, 45);
        assert!(v.pane_rects[POS].width > p.width, "{:?}", v.pane_rects);
        assert_eq!(v.board.focus, POS, "a divider drag does not move focus");
        // `=` enters divider mode, which swallows keys and changes the hints
        assert!(v.on_key(key(KeyCode::Char('=')), &mut cx));
        assert!(v.hints().iter().any(|h| h.1.contains("Tab next divider")));
        assert!(v.on_key(key(KeyCode::Char('x')), &mut cx), "swallowed");
        assert!(cx.req_modal.is_none());
        v.on_key(key(KeyCode::Esc), &mut cx);
        for s in &mut v.board.splits {
            s.reset();
        }
    }

    #[test]
    fn keys_navigate_the_focused_pane() {
        let mut cx = test_cx();
        let mut v = loaded();
        assert!(v.on_key(key(KeyCode::Down), &mut cx));
        assert_eq!(v.sel[POS], 1);
        assert!(v.on_key(key(KeyCode::Char('G')), &mut cx));
        assert_eq!(v.sel[POS], 3);
        assert!(v.on_key(key(KeyCode::Char('g')), &mut cx));
        assert_eq!(v.sel[POS], 0);
        assert_eq!(v.sel[HOLD], 0);
        v.on_key(key(KeyCode::Tab), &mut cx);
        assert!(v.on_key(key(KeyCode::Char('j')), &mut cx));
        assert_eq!((v.sel[POS], v.sel[HOLD]), (0, 1), "only the focused pane moved");
        // 'o' on positions falls through to the shell (option chain)
        v.board.focus = POS;
        assert!(!v.on_key(key(KeyCode::Char('o')), &mut cx));
        assert!(v.selected().is_some());
        assert!(v.on_key(key(KeyCode::Enter), &mut cx));
        assert!(cx.req_goto.is_some());
    }

    #[test]
    fn actions_go_to_the_focused_pane() {
        let mut cx = test_cx();
        let mut v = loaded();
        // holdings: x / X / v do nothing, sort changes the order
        v.board.focus = HOLD;
        for c in ['x', 'X', 'v'] {
            assert!(!v.on_key(key(KeyCode::Char(c)), &mut cx));
        }
        assert!(cx.req_modal.is_none());
        assert!(v.on_key(key(KeyCode::Char('o')), &mut cx));
        assert_eq!(v.sort, HoldSort::Pnl);
        assert_eq!(v.selected().map(|i| i.token), v.selected_holding().map(|h| h.token));
        // enter opens the holding's chart
        assert!(v.on_key(key(KeyCode::Enter), &mut cx));
        assert_eq!(cx.req_goto.take().and_then(|g| g.1).map(|i| i.token), v.selected_holding().map(|h| h.token));
        // funds: no sort, no exit, no chart, and nothing is selected
        v.board.focus = FUNDS;
        assert!(!v.on_key(key(KeyCode::Char('o')), &mut cx) && !v.on_key(key(KeyCode::Char('x')), &mut cx));
        assert!(!v.on_key(key(KeyCode::Enter), &mut cx) && v.selected().is_none());
        assert_eq!(v.sort, HoldSort::Pnl);
        // positions: sort key is not taken
        v.board.focus = POS;
        assert!(v.on_key(key(KeyCode::Char('x')), &mut cx));
        assert!(cx.req_modal.is_some());
        assert_eq!(v.sort, HoldSort::Pnl);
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
        v.sel[POS] = 3; // INFY, closed
        v.on_key(key(KeyCode::Char('x')), &mut cx);
        assert!(cx.req_modal.is_none());
    }

    #[test]
    fn group_by_product_keeps_the_cursor_on_its_position() {
        let mut cx = test_cx();
        let mut v = loaded();
        v.sel[POS] = 1; // NIFTY option, NRML
        let before = v.selected_pos().map(|p| p.symbol.clone());
        assert!(v.on_key(key(KeyCode::Char('u')), &mut cx));
        assert!(v.grouped);
        let s = shot(&mut v, &cx, 160, 45);
        assert!(s.contains("by product"), "{s}");
        // grouped order is CNC, MIS, MIS, NRML: the cursor index starts over at the top
        assert_eq!(v.selected_pos().map(|p| p.product.as_str()), Some("CNC"));
        // a reload while grouped keeps the cursor on the same position
        v.sel[POS] = 3;
        let key_before = v.selected_pos().map(|p| p.symbol.clone());
        v.pos_loaded(position_items());
        assert_eq!(v.selected_pos().map(|p| p.symbol.clone()), key_before);
        assert!(before.is_some());
        // group is a positions key only
        v.board.focus = HOLD;
        assert!(!v.on_key(key(KeyCode::Char('u')), &mut cx));
    }

    #[test]
    fn hints_follow_focus() {
        let mut v = loaded();
        let has = |v: &PortfolioView, k: &str| v.hints().iter().any(|h| h.0 == k);
        assert!(has(&v, "x") && has(&v, "u") && has(&v, "z") && has(&v, "="));
        v.board.focus = HOLD;
        assert!(has(&v, "o") && !has(&v, "x"));
        v.board.focus = FUNDS;
        assert!(!has(&v, "o") && !has(&v, "x") && !has(&v, "Enter") && has(&v, "r"));
        v.board.focus = EXPO;
        assert!(has(&v, "Tab") && !has(&v, "j/k"));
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
    fn mouse_selects_row_in_either_table() {
        let mut cx = test_cx();
        let mut v = loaded();
        shot(&mut v, &cx, 160, 45);
        let r = v.rows_rects[POS];
        assert!(click(&mut v, &mut cx, r.x + 2, r.y + 2));
        assert_eq!(v.sel[POS], 2);
        let r = v.rows_rects[HOLD];
        assert!(click(&mut v, &mut cx, r.x + 2, r.y + 1));
        assert_eq!((v.board.focus, v.sel[HOLD]), (HOLD, 1));
        assert_eq!(v.sel[POS], 2, "the other table keeps its cursor");
        // the wheel scrolls the pane under the pointer
        let m = MouseEvent { kind: MouseEventKind::ScrollUp, column: r.x + 2, row: r.y + 1, modifiers: KeyModifiers::NONE };
        assert!(v.on_mouse(m, Rect::default(), &mut cx));
        assert_eq!(v.sel[HOLD], 0);
    }

    #[test]
    fn funds_scroll_with_keys() {
        let mut cx = test_cx();
        let mut v = loaded();
        v.board.focus = FUNDS;
        // a short pane: the grid does not fit, so j scrolls it
        shot(&mut v, &cx, 100, 22);
        v.on_key(key(KeyCode::Char('j')), &mut cx);
        v.on_key(key(KeyCode::Char('j')), &mut cx);
        assert_eq!(v.sel[FUNDS], 2);
        shot(&mut v, &cx, 100, 22);
        assert!(v.sel[FUNDS] <= v.funds_rows());
    }
}
