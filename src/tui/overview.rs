//! Overview workspace: summary cards, positions, holdings, indices, Nifty 50 movers and an account strip.
//!
//! Movers come from the broker's screener (`POST v1/screeners/gainersloser`, `{"index": "nifty_50"}`, a plain read) and are
//! re-ranked with live ticks. Everything else reuses the Portfolio and Orders calls and models.

mod model;
#[cfg(test)]
mod tests;

use crate::error::Error;
use crate::feed::FeedMode;
use crate::instruments::{self, Instrument};
use crate::tui::core::{Cx, JobDone, View, Ws};
use crate::tui::panes::{Board, Dir, Split};
use crate::tui::portfolio::model::{HoldSort, PosItem, hold_view, holding_instrument, margin_split, sort_order, sort_positions};
use crate::tui::portfolio::table::{Cell, Col, cell, col, flex, header_line, row_line, visible};
use crate::tui::theme::Theme;
use crate::tui::widgets::{self, compact, money, panel, panel_note, pct, signed_money};
use crate::wire::Holding;
use model::{Mover, Summary, indices, open_orders, parse_movers, rank_movers, summary, tick_move};
use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::{Alignment, Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use std::time::{Duration, Instant};

const ID: &str = "overview";
const POLL: Duration = Duration::from_secs(30);
const MOVERS_POLL: Duration = Duration::from_secs(120);
/// Rows kept per movers list.
const MOVERS_N: usize = 10;

// Pane numbers (focus order).
const POS: usize = 0;
const HOLD: usize = 1;
const IDX: usize = 2;
const MOV: usize = 3;

/* ------------------------------------------------------------------ loaded data */

struct Slot<T> {
    data: Option<T>,
    loading: bool,
    err: Option<String>,
    seq: u64,
    at: Option<Instant>,
}
impl<T> Slot<T> {
    fn new() -> Slot<T> {
        Slot { data: None, loading: false, err: None, seq: 0, at: None }
    }
    fn begin(&mut self) -> u64 {
        self.seq += 1;
        self.loading = true;
        self.seq
    }
    fn stale(&self, every: Duration) -> bool {
        !self.loading && self.at.is_none_or(|t| t.elapsed() >= every)
    }
    fn finish(&mut self, r: Result<T, Error>) {
        self.loading = false;
        match r {
            Ok(v) => {
                self.data = Some(v);
                self.err = None;
                self.at = Some(Instant::now());
            }
            Err(e) => self.err = Some(fail_text(&e)),
        }
    }
}

fn fail_text(e: &Error) -> String {
    match e.kind() {
        "MissingSession" | "SessionExpired" => "Sign in to see this".into(),
        _ => match e.hint() {
            Some(h) => format!("{e} - {h}"),
            None => e.to_string(),
        },
    }
}

struct PosLoad(Vec<PosItem>);
struct HoldLoad(Vec<Holding>);
struct FundsLoad(Vec<(String, f64)>);
struct MoversLoad(Vec<Mover>);
struct OrdersLoad {
    open: usize,
    gtt: Option<usize>,
}

/* ------------------------------------------------------------------ view */

pub struct OverviewView {
    board: Board,
    pos: Slot<Vec<PosItem>>,
    hold: Slot<Vec<Holding>>,
    /// Display order of holdings (indices into `hold.data`), fixed until the next load.
    hold_order: Vec<usize>,
    funds: Slot<Vec<(String, f64)>>,
    orders: Slot<usize>,
    gtt: Option<usize>,
    movers: Slot<Vec<Mover>>,
    indices: Vec<(&'static str, Instrument)>,
    sel: [usize; 4],
    off: [usize; 4],
    /// Movers: 0 = gainers, 1 = losers.
    mcol: usize,
    dirty: bool,
    last_frame: u64,
    signed_in: bool,
    /// Live-ranked movers from the last render (what `selected` and clicks refer to).
    ranked: (Vec<Mover>, Vec<Mover>),
    // Hit areas from the last render: data rows of positions, holdings, indices; movers: gainers, losers.
    rows: [Rect; 3],
    mrows: [Rect; 2],
    pane_rects: [Rect; 4],
}

impl OverviewView {
    pub fn new() -> Self {
        OverviewView {
            board: Board::new(
                4,
                vec![Split::new("overview.rows", Dir::V, 55), Split::new("overview.top", Dir::H, 50), Split::new("overview.bottom", Dir::H, 40)],
            ),
            pos: Slot::new(),
            hold: Slot::new(),
            hold_order: vec![],
            funds: Slot::new(),
            orders: Slot::new(),
            gtt: None,
            movers: Slot::new(),
            indices: indices(),
            sel: [0; 4],
            off: [0; 4],
            mcol: 0,
            dirty: false,
            last_frame: 0,
            signed_in: false,
            ranked: (vec![], vec![]),
            rows: [Rect::ZERO; 3],
            mrows: [Rect::ZERO; 2],
            pane_rects: [Rect::ZERO; 4],
        }
    }

    /// Forget everything an earlier session loaded (keeps pane layout and focus).
    fn reset(&mut self) {
        self.pos = Slot::new();
        self.hold = Slot::new();
        self.hold_order.clear();
        self.funds = Slot::new();
        self.orders = Slot::new();
        self.gtt = None;
        self.movers = Slot::new();
        self.sel = [0; 4];
        self.off = [0; 4];
        self.ranked = (vec![], vec![]);
        self.dirty = false;
    }

    /* ------------------------------------------------------------ loading */

    fn load_all(&mut self, cx: &mut Cx) {
        self.dirty = false;
        self.load_pos(cx);
        self.load_hold(cx);
        self.load_funds(cx);
        self.load_orders(cx);
        if self.movers.stale(MOVERS_POLL) {
            self.load_movers(cx);
        }
    }

    fn load_pos(&mut self, cx: &mut Cx) {
        let seq = self.pos.begin();
        cx.jobs.spawn(ID, format!("pos:{seq}"), |app| {
            let mut out = vec![];
            for r in &app.positions()? {
                let inst = app.inst_of_row(r).ok();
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

    fn load_orders(&mut self, cx: &mut Cx) {
        let seq = self.orders.begin();
        cx.jobs.spawn(ID, format!("orders:{seq}"), |app| {
            let open = open_orders(&app.orders(true)?);
            // GTT is optional: an account without it must not blank the strip.
            let gtt = app.gtts().ok().map(|g| g.len());
            Ok(OrdersLoad { open, gtt })
        });
    }

    fn load_movers(&mut self, cx: &mut Cx) {
        let seq = self.movers.begin();
        cx.jobs.spawn(ID, format!("movers:{seq}"), |app| {
            let d = app.api().post("v1/screeners/gainersloser", &serde_json::json!({"index": "nifty_50"}))?;
            Ok(MoversLoad(parse_movers(&d)))
        });
    }

    fn subscribe(&self, cx: &Cx) {
        for (_, i) in &self.indices {
            cx.feed.sub_inst(i, FeedMode::MarketData);
        }
        for p in self.pos.data.iter().flatten() {
            cx.feed.sub(p.ex, p.token, FeedMode::MarketData);
        }
        for h in self.hold.data.iter().flatten() {
            if let Some(ex) = hold_ex(h) {
                cx.feed.sub(ex, h.token, FeedMode::MarketData);
            }
        }
        for m in self.movers.data.iter().flatten() {
            cx.feed.sub(m.ex, m.token, FeedMode::MarketData);
        }
    }

    fn summary(&self, cx: &Cx) -> Option<Summary> {
        let (pos, hold) = (self.pos.data.as_ref()?, self.hold.data.as_ref()?);
        Some(summary(pos, hold, self.funds.data.as_deref(), &|p| cx.tick(p.ex, p.token).and_then(|t| t.ltp), &|h| {
            hold_ex(h).and_then(|ex| cx.tick(ex, h.token)).and_then(|t| t.ltp)
        }))
    }

    fn live_movers(&self, cx: &Cx) -> (Vec<Mover>, Vec<Mover>) {
        let all: Vec<Mover> = self.movers.data.iter().flatten().map(|m| m.live(cx.tick(m.ex, m.token))).collect();
        rank_movers(&all, MOVERS_N)
    }

    /* ------------------------------------------------------------ selection */

    fn pane_len(&self, pane: usize) -> usize {
        match pane {
            POS => self.pos.data.as_ref().map_or(0, Vec::len),
            HOLD => self.hold_order.len(),
            IDX => self.indices.len(),
            _ if self.mcol == 0 => self.ranked.0.len(),
            _ => self.ranked.1.len(),
        }
    }

    fn step(&mut self, delta: i64) {
        let p = self.board.focus;
        let n = self.pane_len(p);
        self.sel[p] = (self.sel[p] as i64).saturating_add(delta).clamp(0, n.saturating_sub(1) as i64) as usize;
    }

    fn switch_col(&mut self, col: usize) {
        if self.board.focus == MOV && self.mcol != col {
            self.mcol = col;
            self.off[MOV] = 0;
            self.step(0);
        }
    }

    fn instrument_at(&self, pane: usize) -> Option<Instrument> {
        let i = self.sel[pane];
        match pane {
            POS => self.pos.data.as_ref()?.get(i)?.instrument(),
            HOLD => self.hold.data.as_ref()?.get(*self.hold_order.get(i)?).and_then(holding_instrument),
            IDX => self.indices.get(i).map(|x| x.1.clone()),
            _ => {
                let list = if self.mcol == 0 { &self.ranked.0 } else { &self.ranked.1 };
                list.get(i)?.instrument()
            }
        }
    }

    fn open_selected(&mut self, cx: &mut Cx) {
        match self.instrument_at(self.board.focus) {
            Some(i) => cx.goto(Ws::Chart, Some(i)),
            None => cx.info("Nothing selected yet"),
        }
    }

    /// Pane under a screen position, and (column, row) inside it when the position is on a data row.
    fn hit(&self, col: u16, row: u16) -> Option<(usize, Option<(usize, usize)>)> {
        let at = (col, row).into();
        let pane = (0..4).find(|p| self.pane_rects[*p].contains(at))?;
        let on_rows = |r: Rect, off: usize| r.contains(at).then(|| (row - r.y) as usize + off);
        let hit_row = if pane == MOV {
            (0..2).find_map(|c| on_rows(self.mrows[c], self.off[MOV]).map(|r| (c, r)))
        } else {
            on_rows(self.rows[pane], self.off[pane]).map(|r| (0, r))
        };
        Some((pane, hit_row))
    }
}

fn hold_ex(h: &Holding) -> Option<u8> {
    instruments::parse_exchange(Some(&serde_json::Value::from(h.exchange.clone()))).map(|e| e.0)
}

/// Keep `sel` inside the window of `rows` lines starting at `off`.
fn scroll(sel: usize, off: usize, rows: usize) -> usize {
    if rows == 0 {
        0
    } else if sel < off {
        sel
    } else if sel >= off + rows {
        sel + 1 - rows
    } else {
        off
    }
}

impl View for OverviewView {
    fn id(&self) -> &'static str {
        ID
    }

    fn on_show(&mut self, cx: &mut Cx) {
        if cx.account.is_none() {
            return;
        }
        self.subscribe(cx);
        if self.dirty || self.pos.stale(POLL) || self.hold.stale(POLL) {
            self.load_all(cx);
        } else if self.movers.stale(MOVERS_POLL) {
            self.load_movers(cx);
        }
    }

    fn on_session(&mut self, cx: &mut Cx) {
        // A new session may be another account: drop what the old one loaded.
        self.reset();
        if cx.account.is_some() {
            self.subscribe(cx);
            self.load_all(cx);
        }
    }

    fn on_second(&mut self, cx: &mut Cx) {
        let shown = cx.frame.wrapping_sub(self.last_frame) <= 3;
        if !shown || cx.account.is_none() {
            return;
        }
        let idle = !self.pos.loading && !self.hold.loading && !self.funds.loading && !self.orders.loading;
        if idle && (self.dirty || self.pos.at.is_none_or(|t| t.elapsed() >= POLL)) {
            self.load_all(cx);
        } else if self.movers.stale(MOVERS_POLL) {
            self.load_movers(cx);
        }
    }

    fn on_user(&mut self, kind: &str, _payload: &serde_json::Value, _cx: &mut Cx) {
        if matches!(kind, "order" | "trade" | "position") {
            self.dirty = true;
        }
    }

    fn on_job(&mut self, done: JobDone, cx: &mut Cx) {
        let (kind, seq) = match done.tag.split_once(':') {
            Some((k, n)) => (k.to_string(), n.parse::<u64>().unwrap_or(0)),
            None => (done.tag.clone(), 0),
        };
        match kind.as_str() {
            "pos" if seq == self.pos.seq => {
                let key = self.instrument_at(POS).map(|i| (i.exchange, i.token));
                self.pos.finish(done.take::<PosLoad>().map(|l| l.0));
                if let (Some(k), Some(d)) = (key, self.pos.data.as_ref())
                    && let Some(i) = d.iter().position(|p| (p.ex, p.token) == k)
                {
                    self.sel[POS] = i;
                }
                self.sel[POS] = self.sel[POS].min(self.pane_len(POS).saturating_sub(1));
            }
            "hold" if seq == self.hold.seq => {
                self.hold.finish(done.take::<HoldLoad>().map(|l| l.0));
                let live = |h: &Holding| hold_ex(h).and_then(|ex| cx.tick(ex, h.token)).and_then(|t| t.ltp);
                if let Some(h) = self.hold.data.as_ref() {
                    let views: Vec<_> = h.iter().enumerate().map(|(i, x)| hold_view(i, x, live(x))).collect();
                    self.hold_order = sort_order(h, &views, HoldSort::Value);
                }
                self.sel[HOLD] = self.sel[HOLD].min(self.pane_len(HOLD).saturating_sub(1));
            }
            "funds" if seq == self.funds.seq => self.funds.finish(done.take::<FundsLoad>().map(|l| l.0)),
            "orders" if seq == self.orders.seq => {
                let r = done.take::<OrdersLoad>().map(|l| {
                    self.gtt = l.gtt;
                    l.open
                });
                self.orders.finish(r);
            }
            "movers" if seq == self.movers.seq => self.movers.finish(done.take::<MoversLoad>().map(|l| l.0)),
            _ => {} // stale
        }
        self.subscribe(cx);
    }

    fn on_key(&mut self, key: KeyEvent, cx: &mut Cx) -> bool {
        if key.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) {
            return false;
        }
        if cx.account.is_none() {
            if key.code == KeyCode::Enter {
                crate::tui::login::open_login(cx);
                return true;
            }
            return false;
        }
        if self.board.on_key(key) {
            return true;
        }
        match key.code {
            KeyCode::Tab => self.board.next_pane(),
            KeyCode::BackTab => self.board.prev_pane(),
            KeyCode::Down | KeyCode::Char('j') => self.step(1),
            KeyCode::Up | KeyCode::Char('k') => self.step(-1),
            KeyCode::PageDown => self.step(10),
            KeyCode::PageUp => self.step(-10),
            KeyCode::Home | KeyCode::Char('g') => self.step(i64::MIN / 2),
            KeyCode::End | KeyCode::Char('G') => self.step(i64::MAX / 2),
            KeyCode::Left | KeyCode::Char('h') => self.switch_col(0),
            KeyCode::Right | KeyCode::Char('l') => self.switch_col(1),
            KeyCode::Enter => self.open_selected(cx),
            KeyCode::Char('r') => self.load_all(cx),
            _ => return false,
        }
        true
    }

    fn on_mouse(&mut self, m: MouseEvent, _area: Rect, cx: &mut Cx) -> bool {
        if cx.account.is_none() {
            return false;
        }
        if self.board.on_mouse(m) {
            return true;
        }
        match m.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                let Some((pane, row)) = self.hit(m.column, m.row) else { return false };
                self.board.focus = pane;
                if let Some((c, r)) = row {
                    if pane == MOV {
                        self.mcol = c;
                    }
                    self.sel[pane] = r.min(self.pane_len(pane).saturating_sub(1));
                }
                true
            }
            MouseEventKind::ScrollDown | MouseEventKind::ScrollUp => {
                let Some((pane, _)) = self.hit(m.column, m.row) else { return false };
                self.board.focus = pane;
                self.step(if m.kind == MouseEventKind::ScrollDown { 1 } else { -1 });
                true
            }
            _ => false,
        }
    }

    fn selected(&self) -> Option<Instrument> {
        if !self.signed_in {
            return None;
        }
        self.instrument_at(self.board.focus)
    }

    fn hints(&self) -> Vec<(&'static str, &'static str)> {
        if !self.signed_in {
            return vec![("Enter", "sign in")];
        }
        let mut h = vec![("Tab", "pane"), ("j/k", "move"), ("Enter", "chart")];
        if self.board.focus == MOV {
            h.push(("h/l", "gainers / losers"));
        }
        h.push(("r", "refresh"));
        h.extend(Board::HINTS);
        h
    }

    fn render(&mut self, f: &mut Frame, area: Rect, cx: &Cx) {
        self.last_frame = cx.frame;
        self.signed_in = cx.account.is_some();
        self.rows = [Rect::ZERO; 3];
        self.mrows = [Rect::ZERO; 2];
        self.pane_rects = [Rect::ZERO; 4];
        let t = &cx.theme;
        if !self.signed_in {
            render_signed_out(f, area, t);
            return;
        }
        let strip_h = if area.height >= 24 { 3 } else { 1 };
        let cards_h = if area.height >= 20 { 4 } else { 0 };
        let [cards, mid, strip] = Layout::vertical([Constraint::Length(cards_h), Constraint::Min(1), Constraint::Length(strip_h)]).areas(area);
        if cards_h > 0 {
            self.render_cards(f, cards, cx);
        }
        let [top, bottom] = self.board.split(0, mid);
        let [pos, hold] = self.board.split(1, top);
        let [idx, mov] = self.board.split(2, bottom);
        let rects = self.board.zoomed(mid, [pos, hold, idx, mov]);
        self.ranked = self.live_movers(cx);
        self.sel[MOV] = self.sel[MOV].min(self.pane_len(MOV).saturating_sub(1));
        for (p, r) in rects.iter().enumerate() {
            if r.width < 4 || r.height < 3 {
                continue;
            }
            self.pane_rects[p] = *r;
            match p {
                POS => self.render_positions(f, *r, cx),
                HOLD => self.render_holdings(f, *r, cx),
                IDX => self.render_indices(f, *r, cx),
                _ => self.render_movers(f, *r, cx),
            }
        }
        self.board.render_dividers(f, cx);
        self.render_strip(f, strip, cx);
    }
}

/* ------------------------------------------------------------------ drawing */

fn render_signed_out(f: &mut Frame, area: Rect, t: &Theme) {
    let b = panel(t, "Overview", true);
    let inner = b.inner(area);
    f.render_widget(b, area);
    let lines = vec![
        Line::from(Span::styled("Sign in to see your portfolio, orders and market movers", t.bold())),
        Line::from(""),
        Line::from(vec![Span::styled(" Enter ", Style::new().fg(t.on_accent).bg(t.accent).add_modifier(Modifier::BOLD)), Span::styled("  sign in", t.muted())]),
    ];
    let h = (lines.len() as u16).min(inner.height);
    let r = Rect { y: inner.y + inner.height.saturating_sub(h) / 2, height: h, ..inner };
    f.render_widget(Paragraph::new(lines).alignment(Alignment::Center), r);
}

fn rupees(n: f64, narrow: bool) -> String {
    if narrow { format!("₹{}", compact(n)) } else { format!("₹{}", money(n)) }
}

fn signed_rupees(n: f64, narrow: bool) -> String {
    let sign = if n < 0.0 {
        "-"
    } else if n > 0.0 {
        "+"
    } else {
        ""
    };
    format!("{sign}{}", rupees(n.abs(), narrow))
}

fn money_int(n: f64) -> String {
    crate::out::money(n, 0)
}

impl OverviewView {
    fn render_cards(&self, f: &mut Frame, area: Rect, cx: &Cx) {
        let t = &cx.theme;
        let sm = self.summary(cx);
        let cols = Layout::horizontal([Constraint::Ratio(1, 4); 4]).split(area);
        let narrow = cols[0].width < 22;
        let dash = || ("—".to_string(), t.muted(), String::new());
        let pnl = |v: f64, p: f64| (signed_rupees(v, narrow), t.signed(v).add_modifier(Modifier::BOLD), pct(p));
        let cards: [(&str, (String, Style, String)); 4] = [
            ("Portfolio value", sm.as_ref().map_or_else(dash, |s| (rupees(s.value, narrow), t.bold(), format!("invested {}", rupees(s.invested, true))))),
            ("Day P&L", sm.as_ref().map_or_else(dash, |s| pnl(s.day, s.day_pct))),
            ("Total P&L", sm.as_ref().map_or_else(dash, |s| pnl(s.total, s.total_pct))),
            (
                "Available funds",
                match (sm.as_ref().and_then(|s| s.funds), self.funds.data.as_deref()) {
                    (Some(v), Some(rows)) => (rupees(v, narrow), t.bold(), format!("margin used {}", rupees(margin_split(rows).used, true))),
                    _ => dash(),
                },
            ),
        ];
        for (r, (title, (value, style, sub))) in cols.iter().zip(cards) {
            let b = panel(t, title, false);
            let inner = b.inner(*r);
            f.render_widget(b, *r);
            let lines = vec![Line::from(Span::styled(value, style)), Line::from(Span::styled(sub, t.muted()))];
            f.render_widget(Paragraph::new(lines).alignment(Alignment::Right), inner);
        }
    }

    /// Message in place of a table (loading, failed, empty). True when it drew one.
    fn placeholder(f: &mut Frame, inner: Rect, cx: &Cx, slot: (bool, &Option<String>, bool), empty: &str) -> bool {
        let (loading, err, has_rows) = slot;
        match (err, loading, has_rows) {
            (Some(e), _, _) => widgets::empty(f, inner, &cx.theme, e),
            (None, true, false) => widgets::loading(f, inner, cx, "Loading"),
            (None, _, false) => widgets::empty(f, inner, &cx.theme, empty),
            _ => return false,
        }
        true
    }

    fn render_positions(&mut self, f: &mut Frame, r: Rect, cx: &Cx) {
        let t = &cx.theme;
        let focused = self.board.is_focused(POS);
        let live = |p: &PosItem| cx.tick(p.ex, p.token).and_then(|t| t.ltp);
        let list = self.pos.data.as_deref().unwrap_or(&[]);
        let open = list.iter().filter(|p| p.is_open()).count();
        let title = format!("Positions ({open})");
        let b =
            if list.is_empty() { panel(t, &title, focused) } else { panel_note(t, &title, signed_money(list.iter().map(|p| p.mtm(live(p))).sum()), focused) };
        let inner = b.inner(r);
        f.render_widget(b, r);
        if Self::placeholder(f, inner, cx, (self.pos.loading, &self.pos.err, !list.is_empty()), "No positions today") {
            return;
        }
        const C: [Col; 6] =
            [flex("SYMBOL", 10), col("QTY", 6, true, 3), col("AVG", 10, true, 4), col("LTP", 10, true, 1), col("P&L", 11, true, 0), col("P&L%", 8, true, 2)];
        let rows: Vec<Vec<Cell>> = list
            .iter()
            .map(|p| {
                let l = live(p);
                let mtm = p.mtm(l);
                let qty = if p.units == 0.0 { cell("0", t.faint()) } else { cell(money_int(p.units), t.side(p.side())) };
                let name = if p.is_open() { t.bold() } else { t.muted() };
                vec![
                    vec![Span::styled(p.display_symbol().to_string(), name), Span::styled(format!(" {}", p.product), t.faint())],
                    qty,
                    cell(money(p.avg), t.muted()),
                    cell(money(p.ltp(l)), t.base()),
                    cell(signed_money(mtm), t.signed(mtm)),
                    cell(pct(p.pnl_pct(l)), t.signed(mtm)),
                ]
            })
            .collect();
        self.rows[POS] = draw_table(f, inner, t, &C, &rows, self.sel[POS], &mut self.off[POS], focused);
    }

    fn render_holdings(&mut self, f: &mut Frame, r: Rect, cx: &Cx) {
        let t = &cx.theme;
        let focused = self.board.is_focused(HOLD);
        let list = self.hold.data.as_deref().unwrap_or(&[]);
        let live = |h: &Holding| hold_ex(h).and_then(|ex| cx.tick(ex, h.token)).and_then(|t| t.ltp);
        let views: Vec<_> = list.iter().enumerate().map(|(i, h)| hold_view(i, h, live(h))).collect();
        let title = format!("Holdings ({})", list.len());
        let b = if list.is_empty() { panel(t, &title, focused) } else { panel_note(t, &title, signed_money(views.iter().map(|v| v.pnl).sum()), focused) };
        let inner = b.inner(r);
        f.render_widget(b, r);
        if Self::placeholder(f, inner, cx, (self.hold.loading, &self.hold.err, !list.is_empty()), "No holdings") {
            return;
        }
        const C: [Col; 7] = [
            flex("SYMBOL", 10),
            col("QTY", 6, true, 4),
            col("AVG", 10, true, 5),
            col("LTP", 10, true, 1),
            col("DAY%", 8, true, 2),
            col("P&L", 12, true, 0),
            col("P&L%", 8, true, 3),
        ];
        let rows: Vec<Vec<Cell>> = self
            .hold_order
            .iter()
            .filter_map(|i| Some((list.get(*i)?, views.get(*i)?)))
            .map(|(h, v)| {
                vec![
                    cell(h.trading_symbol.trim_end_matches("-EQ").to_string(), t.bold()),
                    cell(money_int(h.quantity), t.muted()),
                    cell(money(h.avg), t.muted()),
                    cell(money(v.ltp), t.base()),
                    cell(pct(v.day_pct), t.signed(v.day_pct)),
                    cell(signed_money(v.pnl), t.signed(v.pnl)),
                    cell(pct(v.pnl_pct), t.signed(v.pnl)),
                ]
            })
            .collect();
        self.rows[HOLD] = draw_table(f, inner, t, &C, &rows, self.sel[HOLD], &mut self.off[HOLD], focused);
    }

    fn render_indices(&mut self, f: &mut Frame, r: Rect, cx: &Cx) {
        let t = &cx.theme;
        let focused = self.board.is_focused(IDX);
        let b = panel(t, "Indices", focused);
        let inner = b.inner(r);
        f.render_widget(b, r);
        const C: [Col; 4] = [flex("INDEX", 10), col("LTP", 11, true, 0), col("CHG", 9, true, 2), col("CHG%", 8, true, 1)];
        let rows: Vec<Vec<Cell>> = self
            .indices
            .iter()
            .map(|(label, i)| match cx.tick_of(i).and_then(tick_move) {
                Some((ltp, chg, p)) => {
                    vec![cell(*label, t.bold()), cell(money(ltp), t.base()), cell(signed_money(chg), t.signed(chg)), cell(pct(p), t.signed(chg))]
                }
                None => vec![cell(*label, t.bold()), cell("—", t.muted()), cell("", t.muted()), cell("", t.muted())],
            })
            .collect();
        self.rows[IDX] = draw_table(f, inner, t, &C, &rows, self.sel[IDX], &mut self.off[IDX], focused);
    }

    fn render_movers(&mut self, f: &mut Frame, r: Rect, cx: &Cx) {
        let t = &cx.theme;
        let focused = self.board.is_focused(MOV);
        let b = panel_note(t, "Movers · Nifty 50", "live".to_string(), focused);
        let inner = b.inner(r);
        f.render_widget(b, r);
        if Self::placeholder(f, inner, cx, (self.movers.loading, &self.movers.err, self.movers.data.is_some()), "No movers yet") {
            return;
        }
        // Side by side when wide enough, else stacked.
        let (g, l) = if inner.width >= 56 {
            let half = (inner.width - 2) / 2;
            (Rect { width: half, ..inner }, Rect { x: inner.x + half + 2, width: inner.width - half - 2, ..inner })
        } else {
            let h = inner.height / 2;
            (Rect { height: h, ..inner }, Rect { y: inner.y + h, height: inner.height - h, ..inner })
        };
        const C: [Col; 4] = [flex("SYMBOL", 8), col("LTP", 10, true, 1), col("CHG%", 8, true, 0), col("VOL", 9, true, 2)];
        let lists = [(g, &self.ranked.0, "GAINERS", t.up, "No gainers"), (l, &self.ranked.1, "LOSERS", t.down, "No losers")];
        for (c, (area, list, label, color, none)) in lists.into_iter().enumerate() {
            if area.height < 2 {
                continue;
            }
            let (head, body) = (Rect { height: 1, ..area }, Rect { y: area.y + 1, height: area.height - 1, ..area });
            let active = focused && self.mcol == c;
            let mark = if active { "▸" } else { " " };
            f.render_widget(Paragraph::new(Span::styled(format!("{mark}{label}"), Style::new().fg(color).add_modifier(Modifier::BOLD))), head);
            if list.is_empty() {
                widgets::empty(f, body, t, none);
                continue;
            }
            let rows: Vec<Vec<Cell>> = list
                .iter()
                .map(|m| {
                    let vol = if m.volume > 0.0 { compact(m.volume).replace(' ', "") } else { String::new() };
                    vec![cell(m.symbol.clone(), t.bold()), cell(money(m.ltp), t.base()), cell(pct(m.pct), t.signed(m.pct)), cell(vol, t.muted())]
                })
                .collect();
            let sel = if self.mcol == c { self.sel[MOV] } else { usize::MAX };
            self.mrows[c] = draw_table(f, body, t, &C, &rows, sel, &mut self.off[MOV], active);
        }
    }

    fn render_strip(&self, f: &mut Frame, r: Rect, cx: &Cx) {
        let t = &cx.theme;
        let n = |v: Option<usize>| v.map_or("—".to_string(), |x| x.to_string());
        let pos_txt = match self.pos.data.as_deref() {
            Some(p) => format!("{} ({} open)", p.len(), p.iter().filter(|x| x.is_open()).count()),
            None => "—".into(),
        };
        let items =
            [("Positions", pos_txt), ("Open orders", n(self.orders.data)), ("Holdings", n(self.hold.data.as_ref().map(Vec::len))), ("GTT", n(self.gtt))];
        let mut spans = vec![Span::raw(" ")];
        if let Some(h) = self.board.mode_hint() {
            spans.push(Span::styled(h, t.accent()));
        }
        let shown: &[_] = if self.board.mode_hint().is_some() { &[] } else { &items };
        for (i, (k, v)) in shown.iter().enumerate() {
            if i > 0 {
                spans.push(Span::styled("   │   ", t.faint()));
            }
            spans.push(Span::styled(format!("{k} "), t.muted()));
            spans.push(Span::styled(v.clone(), t.bold()));
        }
        if r.height >= 3 {
            let b = panel(t, "Account", false);
            let inner = b.inner(r);
            f.render_widget(b, r);
            f.render_widget(Paragraph::new(Line::from(spans)), inner);
        } else {
            f.render_widget(Paragraph::new(Line::from(spans)).style(Style::new().bg(t.surface)), r);
        }
    }
}

/// A table: header line, then the rows from `off` that fit (selection kept in view). Returns the rect of the data rows.
#[allow(clippy::too_many_arguments)] // one call per pane; a struct would only rename the arguments
fn draw_table(f: &mut Frame, area: Rect, t: &Theme, cols: &[Col], rows: &[Vec<Cell>], sel: usize, off: &mut usize, focused: bool) -> Rect {
    if area.height < 2 || area.width == 0 {
        return Rect::ZERO;
    }
    let vis = visible(cols, area.width);
    f.render_widget(Paragraph::new(header_line(t, cols, &vis)), Rect { height: 1, ..area });
    let body = Rect { y: area.y + 1, height: area.height - 1, ..area };
    if sel != usize::MAX {
        *off = scroll(sel, (*off).min(rows.len().saturating_sub(1)), body.height as usize);
    }
    let lines: Vec<Line> = rows
        .iter()
        .enumerate()
        .skip(*off)
        .take(body.height as usize)
        .map(|(i, cells)| row_line(cols, &vis, cells, if focused && i == sel { t.selected() } else { Style::new() }))
        .collect();
    let shown = lines.len() as u16;
    f.render_widget(Paragraph::new(lines), body);
    Rect { height: shown, ..body }
}
