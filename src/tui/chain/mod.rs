//! Option chain workspace, laid out as a board: the chain on the left (calls | strike | puts with live LTP,
//! change and OI, optional IV and delta), a chart of the underlying on the top right and a chart of the
//! selected call or put on the bottom right.
//!
//! Keys: Tab / Shift-Tab pane, `z` zoom, `=` dividers, `C` charts on or off. In the chain: Up/Down (j/k)
//! strike, Left/Right (h/l) call/put side, `p` swap side, PgUp/PgDn page, Home/End first/last strike, `a` jump to
//! ATM, `[` / `]` expiry, `g` greeks on/off, `u` another underlying, `r` reload, Enter buy ticket for the
//! selected leg (b / s / c from the shell act on the same leg). The charts take their own keys when focused.
#![allow(clippy::collapsible_if, clippy::large_enum_variant)]

mod calc;
mod data;
mod table;
#[cfg(test)]
mod tests;

use crate::cmd_market::{Expiry, Leg, StrikeRow};
use crate::feed::FeedMode;
use crate::instruments::Instrument;
use crate::tui::chart::ChartPane;
use crate::tui::core::{Cx, FeedState, JobDone, View};
use crate::tui::panes::{Board, Dir, Split};
use crate::tui::widgets;
use calc::*;
use data::{ChainData, Target, fetch};
use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::{Alignment, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use std::collections::HashSet;
use std::time::{Duration, Instant};

/// Charts show beside the chain from this terminal width up (until the user turns them off with `C`).
const CHARTS_MIN_WIDTH: u16 = 120;
/// With `v` the charts may show on narrower terminals, down to this width.
const CHARTS_FORCED_MIN_WIDTH: u16 = 70;
/// The leg chart waits this long after the cursor stops before it loads the new contract.
const LEG_DEBOUNCE: Duration = Duration::from_millis(350);

const PANE_CHAIN: usize = 0;
const PANE_UNDER: usize = 1;
const PANE_LEG: usize = 2;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Side {
    Call,
    Put,
}

enum State {
    Idle,
    Loading,
    Error(String),
    Ready,
}

enum Item {
    Strike(usize),
    Spot,
}

pub struct ChainView {
    state: State,
    target: Option<Target>,
    seq: u64,
    data: Option<ChainData>,
    exp: usize,
    row: usize,
    side: Side,
    top: usize,
    follow: bool,
    center: bool,
    greeks: bool,
    want: Option<(f64, Side)>,
    input: Option<String>,
    subbed: HashSet<(u8, u64, bool)>,
    feed_state: Option<FeedState>,
    // Geometry from the last render, for mouse hit tests and paging.
    rows_visible: usize,
    table_rect: Rect,
    hit_rows: Vec<(u16, usize)>,
    strike_x: (u16, u16),
    tab_hits: Vec<(Rect, usize)>,
    // Board: chain, underlying chart, leg chart.
    board: Board,
    under: ChartPane,
    leg: ChartPane,
    /// The user's `C` choice; None follows the terminal width.
    charts_override: Option<bool>,
    /// Whether the charts have room on the last render.
    show_charts: bool,
    /// Pane rects of the last render (zero when hidden): chain, underlying, leg.
    rects: [Rect; 3],
    /// Instrument keys (exchange, token) last handed to each chart.
    under_req: Option<(u8, u64)>,
    leg_req: Option<(u8, u64)>,
    /// Contract the cursor settled on, and since when (the leg chart loads it after the debounce).
    leg_pending: Option<(Instrument, Instant)>,
    last_width: u16,
}

impl ChainView {
    pub fn new() -> Self {
        ChainView {
            state: State::Idle,
            target: None,
            seq: 0,
            data: None,
            exp: 0,
            row: 0,
            side: Side::Call,
            top: 0,
            follow: true,
            center: false,
            greeks: false,
            want: None,
            input: None,
            subbed: HashSet::new(),
            feed_state: None,
            rows_visible: 10,
            table_rect: Rect::default(),
            hit_rows: vec![],
            strike_x: (0, 0),
            tab_hits: vec![],
            board: Board::new(3, vec![Split::new("chain.main", Dir::H, 55), Split::new("chain.right", Dir::V, 50)]),
            under: ChartPane::new("chain", "under").titled("Underlying"),
            leg: ChartPane::new("chain", "leg").titled("Leg chart"),
            charts_override: None,
            show_charts: false,
            rects: [Rect::ZERO; 3],
            under_req: None,
            leg_req: None,
            leg_pending: None,
            last_width: 0,
        }
    }

    fn load(&mut self, target: Target, cx: &mut Cx) {
        self.seq += 1;
        self.state = State::Loading;
        self.target = Some(target.clone());
        let tag = format!("load:{}", self.seq);
        cx.jobs.spawn("chain", tag, move |app| fetch(app, target));
    }

    fn expiry(&self) -> Option<&Expiry> {
        self.data.as_ref().and_then(|d| d.expiries.get(self.exp))
    }

    fn rows(&self) -> &[StrikeRow] {
        self.expiry().map(|e| e.strikes.as_slice()).unwrap_or(&[])
    }

    fn spot(&self, cx: &Cx) -> f64 {
        let Some(d) = &self.data else { return 0.0 };
        cx.ltp(&d.spot_inst).filter(|x| *x > 0.0).unwrap_or(d.spot)
    }

    /// True when the spot divider belongs before strike `i`.
    fn gap_before(rows: &[StrikeRow], i: usize, spot: f64) -> bool {
        spot > 0.0 && i >= 1 && rows.get(i).map(|r| r.strike >= spot).unwrap_or(false) && rows[i - 1].strike < spot
    }

    fn items(rows: &[StrikeRow], top: usize, n: usize, spot: f64) -> Vec<Item> {
        let mut v = vec![];
        let mut i = top;
        while v.len() < n && i < rows.len() {
            if i > top && Self::gap_before(rows, i, spot) {
                v.push(Item::Spot);
                if v.len() >= n {
                    break;
                }
            }
            v.push(Item::Strike(i));
            i += 1;
        }
        v
    }

    /// Display rows from strike `a` to strike `b` inclusive.
    fn span_rows(rows: &[StrikeRow], a: usize, b: usize, spot: f64) -> usize {
        (a..=b).map(|i| 1 + (i > a && Self::gap_before(rows, i, spot)) as usize).sum()
    }

    fn fix_scroll(&mut self, spot: f64) {
        let n = self.rows().len();
        if n == 0 {
            self.top = 0;
            return;
        }
        let vis = self.rows_visible.max(1);
        self.row = self.row.min(n - 1);
        let rows = self.rows();
        let mut top = self.top.min(n - 1);
        if self.center {
            let mut t = self.row;
            while t > 0 && Self::span_rows(rows, t, self.row, spot) <= vis / 2 {
                t -= 1;
            }
            top = t;
        } else if self.follow {
            if self.row < top {
                top = self.row;
            } else {
                while top < self.row && Self::span_rows(rows, top, self.row, spot) > vis {
                    top += 1;
                }
            }
        }
        while top > 0 && Self::span_rows(rows, top - 1, n - 1, spot) <= vis {
            top -= 1;
        }
        self.top = top;
        self.center = false;
        self.follow = false;
    }

    fn move_row(&mut self, delta: isize) {
        let n = self.rows().len();
        if n == 0 {
            return;
        }
        self.row = (self.row as isize + delta).clamp(0, n as isize - 1) as usize;
        self.follow = true;
    }

    fn set_expiry(&mut self, idx: usize, cx: &Cx) {
        let n = self.data.as_ref().map(|d| d.expiries.len()).unwrap_or(0);
        if n == 0 {
            return;
        }
        self.exp = idx.min(n - 1);
        let spot = self.spot(cx);
        let rows = self.rows();
        self.row = if spot > 0.0 { nearest_index(rows, spot) } else { rows.len() / 2 };
        self.center = true;
    }

    fn leg(&self, side: Side) -> Option<&Leg> {
        let r = self.rows().get(self.row)?;
        match side {
            Side::Call => r.call.as_ref(),
            Side::Put => r.put.as_ref(),
        }
    }

    fn oi_of(cx: &Cx, i: &Instrument) -> Option<f64> {
        cx.tick_of(i).and_then(|t| t.oi)
    }

    fn subscribe(&mut self, cx: &Cx) {
        if self.feed_state != Some(cx.feed_state) {
            self.feed_state = Some(cx.feed_state);
            self.subbed.clear();
        }
        if !cx.feed.is_on() {
            return;
        }
        let Some(d) = &self.data else { return };
        if self.subbed.insert((d.spot_inst.exchange, d.spot_inst.token, false)) {
            cx.feed.sub_inst(&d.spot_inst, FeedMode::MarketData);
        }
        let Some(e) = d.expiries.get(self.exp) else { return };
        let lo = self.top.saturating_sub(4);
        let hi = (self.top + self.rows_visible + 4).min(e.strikes.len());
        let mode = if self.greeks { FeedMode::Greek } else { FeedMode::MarketData };
        for r in e.strikes.get(lo..hi).unwrap_or(&[]) {
            for l in [&r.call, &r.put].into_iter().flatten() {
                if self.subbed.insert((l.inst.exchange, l.inst.token, self.greeks)) {
                    cx.feed.sub_inst(&l.inst, mode);
                }
            }
        }
    }

    /* ---- rendering ---- */

    fn header_lines(&self, cx: &Cx, compact: bool, width: u16) -> Vec<Line<'static>> {
        let t = &cx.theme;
        let Some(d) = &self.data else { return vec![Line::from(Span::styled("No chain loaded", t.muted()))] };
        let spot = self.spot(cx);
        let tick = cx.tick_of(&d.spot_inst);
        let mut l1 = vec![Span::styled(d.label.clone(), t.bold()), Span::raw("  ")];
        if spot > 0.0 {
            l1.push(Span::styled(widgets::money(spot), Style::new().fg(t.fg).add_modifier(Modifier::BOLD)));
            if let Some(ch) = tick.and_then(|x| x.change) {
                let prev = tick.and_then(|x| x.prev_close).filter(|p| *p > 0.0).unwrap_or(spot - ch);
                let p = if prev > 0.0 { ch / prev * 100.0 } else { 0.0 };
                l1.push(Span::raw("  "));
                if width >= 78 {
                    l1.push(widgets::change_span(t, ch, p));
                } else {
                    l1.push(Span::styled(widgets::pct(p), t.signed(ch)));
                }
            }
        } else {
            l1.push(Span::styled("spot n/a", t.muted()));
        }
        if let Some(e) = self.expiry() {
            let dte = days_to(&e.date, now_secs()).map(|n| format!(" · {n}d")).unwrap_or_default();
            l1.push(Span::styled(if width >= 78 { "   Expiry " } else { "   " }, t.muted()));
            l1.push(Span::styled(format!("{}{dte}", short_date(&e.date)), t.bold()));
        }
        let atm_t = if spot > 0.0 && !self.rows().is_empty() { strike_text(self.rows()[nearest_index(self.rows(), spot)].strike) } else { "-".into() };
        l1.push(Span::styled("   ATM ", t.muted()));
        l1.push(Span::styled(atm_t, t.bold()));
        let rows = self.rows();
        let oi = |i: &Instrument| Self::oi_of(cx, i);
        let known = rows.iter().filter(|r| r.call.as_ref().and_then(|l| oi(&l.inst)).is_some() || r.put.as_ref().and_then(|l| oi(&l.inst)).is_some()).count();
        let partial = if known < rows.len() { "*" } else { "" };
        let pcr_t = pcr(rows, &oi).map(|p| format!("{p:.2}{partial}")).unwrap_or_else(|| "-".into());
        let mp_t = max_pain(rows, &oi).map(|k| format!("{}{partial}", strike_text(k))).unwrap_or_else(|| "-".into());
        let mut l2 = vec![
            Span::styled("PCR ", t.muted()),
            Span::styled(pcr_t, t.bold()),
            Span::styled("   Max pain ", t.muted()),
            Span::styled(mp_t, t.bold()),
            Span::styled("   Lot ", t.muted()),
            Span::styled(if d.lot > 0 { d.lot.to_string() } else { "-".into() }, t.bold()),
        ];
        if self.greeks {
            l2.push(Span::styled("   greeks live", t.accent()));
        }
        if compact {
            l1.push(Span::raw("   "));
            l1.extend(l2);
            return vec![Line::from(l1)];
        }
        vec![Line::from(l1), Line::from(l2)]
    }

    fn tabs(&mut self, f: &mut Frame, area: Rect, cx: &Cx) {
        let t = &cx.theme;
        self.tab_hits.clear();
        let Some(d) = &self.data else { return };
        let labels: Vec<String> = d.expiries.iter().map(|e| format!(" {} ", short_date(&e.date))).collect();
        let w = area.width as usize;
        // Slide the window so the selected tab is visible.
        let mut start = 0usize;
        let exp = self.exp.min(labels.len().saturating_sub(1));
        let width_of = |a: usize, b: usize| -> usize { labels[a..=b].iter().map(|l| l.chars().count() + 1).sum() };
        while start < exp && width_of(start, exp) > w.saturating_sub(4) {
            start += 1;
        }
        let mut x = area.x + if start > 0 { 2 } else { 0 };
        let mut spans = vec![];
        if start > 0 {
            spans.push(Span::styled("‹ ", t.muted()));
        }
        for (i, lab) in labels.iter().enumerate().skip(start) {
            let lw = lab.chars().count() as u16;
            if x + lw + 2 > area.x + area.width {
                spans.push(Span::styled("›", t.muted()));
                break;
            }
            let st = if i == self.exp { Style::new().fg(t.on_accent).bg(t.accent).add_modifier(Modifier::BOLD) } else { Style::new().fg(t.fg).bg(t.surface2) };
            spans.push(Span::styled(lab.clone(), st));
            spans.push(Span::raw(" "));
            self.tab_hits.push((Rect { x, y: area.y, width: lw, height: 1 }, i));
            x += lw + 1;
        }
        f.render_widget(Paragraph::new(Line::from(spans)), area);
    }

    fn key_chain(&mut self, key: KeyEvent, cx: &mut Cx) -> bool {
        let page = self.rows_visible.max(2) as isize - 1;
        match key.code {
            KeyCode::Char('u') => {
                self.input = Some(String::new());
            }
            KeyCode::Char('C') => {
                let on = !self.show_charts;
                self.charts_override = Some(on);
                if on && !self.charts_fit(self.last_width) {
                    cx.warn("Too narrow for the charts");
                }
                self.show_charts = self.charts_fit(self.last_width);
                if self.show_charts {
                    self.sync_under(cx);
                    self.sync_leg(Instant::now(), true, cx);
                } else {
                    self.board.focus = PANE_CHAIN;
                }
            }
            KeyCode::Char('r') => {
                if let Some(t) = self.target.clone() {
                    self.load(t, cx);
                }
            }
            _ if !matches!(self.state, State::Ready) => return false,
            KeyCode::Up | KeyCode::Char('k') => self.move_row(-1),
            KeyCode::Down | KeyCode::Char('j') => self.move_row(1),
            KeyCode::PageUp => self.move_row(-page),
            KeyCode::PageDown => self.move_row(page),
            KeyCode::Home => self.move_row(isize::MIN / 2),
            KeyCode::End => self.move_row(isize::MAX / 2),
            KeyCode::Left | KeyCode::Char('h') => self.side = Side::Call,
            KeyCode::Right | KeyCode::Char('l') => self.side = Side::Put,
            KeyCode::Char('p') => self.side = if self.side == Side::Call { Side::Put } else { Side::Call },
            KeyCode::Char('a') => {
                let spot = self.spot(cx);
                if spot > 0.0 {
                    self.row = nearest_index(self.rows(), spot);
                }
                self.center = true;
            }
            KeyCode::Char('[') => {
                let i = self.exp.saturating_sub(1);
                self.set_expiry(i, cx);
            }
            KeyCode::Char(']') => {
                let i = self.exp + 1;
                self.set_expiry(i, cx);
            }
            KeyCode::Char('g') => {
                self.greeks = !self.greeks;
                cx.info(if self.greeks { "Greeks on: live IV and delta" } else { "Greeks off" });
            }
            KeyCode::Enter => match self.selected() {
                Some(i) => cx.ticket(i, 1),
                None => cx.warn("No contract under the cursor"),
            },
            _ => return false,
        }
        true
    }

    fn mouse_chain(&mut self, m: MouseEvent, cx: &mut Cx) -> bool {
        let inside = |r: Rect| m.column >= r.x && m.column < r.x + r.width && m.row >= r.y && m.row < r.y + r.height;
        match m.kind {
            MouseEventKind::ScrollUp | MouseEventKind::ScrollDown if inside(self.table_rect) => {
                let n = self.rows().len() as isize;
                let d = if matches!(m.kind, MouseEventKind::ScrollUp) { -3 } else { 3 };
                self.top = (self.top as isize + d).clamp(0, (n - 1).max(0)) as usize;
                self.follow = false;
                true
            }
            MouseEventKind::Down(MouseButton::Left) => {
                if let Some(i) = self.tab_hits.iter().find(|(r, _)| inside(*r)).map(|x| x.1) {
                    self.set_expiry(i, cx);
                    return true;
                }
                if inside(self.table_rect) {
                    if let Some(i) = self.hit_rows.iter().find(|(y, _)| *y == m.row).map(|x| x.1) {
                        self.row = i;
                        if m.column < self.strike_x.0 {
                            self.side = Side::Call;
                        } else if m.column >= self.strike_x.1 {
                            self.side = Side::Put;
                        }
                        return true;
                    }
                }
                false
            }
            _ => false,
        }
    }

    /* ---- charts ---- */

    fn charts_fit(&self, width: u16) -> bool {
        match self.charts_override {
            Some(on) => on && width >= CHARTS_FORCED_MIN_WIDTH,
            None => width >= CHARTS_MIN_WIDTH,
        }
    }

    /// Charts wanted, with room, and a chain on screen.
    fn charts_up(&self) -> bool {
        self.show_charts && matches!(self.state, State::Ready)
    }

    fn key_of(i: &Instrument) -> (u8, u64) {
        (i.exchange, i.token)
    }

    /// Point the top chart at the underlying (once per underlying).
    fn sync_under(&mut self, cx: &mut Cx) {
        let Some(d) = &self.data else { return };
        let want = Self::key_of(&d.spot_inst);
        if self.show_charts && self.under_req != Some(want) {
            self.under_req = Some(want);
            let inst = d.spot_inst.clone();
            self.under.set_instrument(inst, cx);
        }
    }

    /// Follow the cursor with the leg chart. The contract under the cursor must stay put for `LEG_DEBOUNCE`
    /// before it loads; the first one after a (re)load, or with `now_load`, goes at once.
    fn sync_leg(&mut self, now: Instant, immediate: bool, cx: &mut Cx) {
        if !self.show_charts || !matches!(self.state, State::Ready) {
            return;
        }
        let Some(want) = self.selected() else {
            self.leg_pending = None;
            return;
        };
        let key = Self::key_of(&want);
        if self.leg_req == Some(key) {
            self.leg_pending = None;
            return;
        }
        let since = match &self.leg_pending {
            Some((p, at)) if Self::key_of(p) == key => *at,
            _ => {
                self.leg_pending = Some((want.clone(), now));
                now
            }
        };
        if immediate || self.leg_req.is_none() || now.saturating_duration_since(since) >= LEG_DEBOUNCE {
            self.leg_pending = None;
            self.leg_req = Some(key);
            self.leg.set_instrument(want, cx);
        }
    }

    fn render_chain_pane(&mut self, f: &mut Frame, area: Rect, cx: &Cx) {
        let t = &cx.theme;
        let title = format!("{} option chain", self.data.as_ref().map(|d| d.label.as_str()).unwrap_or(""));
        let note = format!("greeks {}", if self.greeks { "on" } else { "off" });
        let b = widgets::panel_note(t, &title, note, self.board.is_focused(PANE_CHAIN));
        let inner = b.inner(area);
        f.render_widget(b, area);
        self.tab_hits.clear();
        self.hit_rows.clear();
        self.table_rect = Rect::ZERO;
        if inner.height < 4 || inner.width < 20 {
            return;
        }
        let compact = inner.height < 16;
        let head_h = if compact { 1 } else { 2 };
        let tabs_h = (inner.height >= 8) as u16;
        let head = Rect { height: head_h, ..inner };
        let tabs = Rect { y: inner.y + head_h, height: tabs_h, ..inner };
        let table = Rect { y: inner.y + head_h + tabs_h, height: inner.height - head_h - tabs_h, ..inner };
        f.render_widget(Paragraph::new(self.header_lines(cx, compact, inner.width)), head);
        if tabs_h > 0 {
            self.tabs(f, tabs, cx);
        }
        self.render_table(f, table, cx);
    }

    fn render_chart_slot(&mut self, f: &mut Frame, area: Rect, cx: &Cx, which: usize) {
        if area.width < 14 || area.height < 5 {
            let title = if which == PANE_UNDER { "Underlying" } else { "Leg chart" };
            f.render_widget(widgets::panel(&cx.theme, title, self.board.is_focused(which)), area);
            return;
        }
        let focused = self.board.is_focused(which);
        let pane = if which == PANE_UNDER { &mut self.under } else { &mut self.leg };
        pane.render(f, area, cx, focused);
    }

    fn render_input(&self, f: &mut Frame, area: Rect, cx: &Cx) {
        let Some(text) = &self.input else { return };
        let t = &cx.theme;
        let r = widgets::centered(area, 56.min(area.width), 4.min(area.height));
        let inner = widgets::modal_frame(f, r, t, "Underlying");
        let lines = vec![
            Line::from(vec![Span::styled("> ", t.accent()), Span::styled(text.clone(), t.bold()), Span::styled("▏", t.accent())]),
            Line::from(Span::styled("NIFTY, BANKNIFTY, RELIANCE, MCX:GOLD  Enter go, Esc cancel", t.muted())),
        ];
        f.render_widget(Paragraph::new(lines), inner);
    }

    fn key_input(&mut self, key: KeyEvent, cx: &mut Cx) -> bool {
        let Some(text) = self.input.as_mut() else { return false };
        match key.code {
            KeyCode::Esc => self.input = None,
            KeyCode::Enter => {
                let name = text.trim().to_string();
                self.input = None;
                if !name.is_empty() {
                    self.data = None;
                    self.load(Target::Name(name), cx);
                }
            }
            KeyCode::Backspace => {
                text.pop();
            }
            KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) && text.chars().count() < 30 => {
                text.push(c);
            }
            _ => {}
        }
        true
    }
}

impl View for ChainView {
    fn id(&self) -> &'static str {
        "chain"
    }

    fn on_show(&mut self, cx: &mut Cx) {
        if self.target.is_none() {
            self.load(Target::Name("NIFTY".into()), cx);
        }
    }

    fn on_session(&mut self, cx: &mut Cx) {
        if let Some(t) = self.target.clone() {
            if !matches!(self.state, State::Ready) {
                self.load(t, cx);
            }
        }
        for p in [&mut self.under, &mut self.leg] {
            if p.instrument().is_some() {
                p.on_session(cx);
            }
        }
    }

    fn focus(&mut self, inst: Instrument, cx: &mut Cx) {
        if let Some(d) = &self.data {
            if matches!(self.state, State::Ready) && d.spot_inst.exchange == inst.exchange && d.spot_inst.token == inst.token {
                return;
            }
        }
        self.want = match (inst.strike, inst.option_type.as_deref()) {
            (Some(k), Some(o)) => Some((k, if o.eq_ignore_ascii_case("PE") { Side::Put } else { Side::Call })),
            _ => None,
        };
        self.data = None;
        self.load(Target::Inst(inst), cx);
    }

    fn captures_input(&self) -> bool {
        self.input.is_some()
    }

    fn on_job(&mut self, done: JobDone, cx: &mut Cx) {
        // Chart tags look like "under|load:3"; the chain's own are "load:3".
        if self.under.owns(&done) {
            self.under.on_job(done, cx);
            return;
        }
        if self.leg.owns(&done) {
            self.leg.on_job(done, cx);
            return;
        }
        let Some(n) = done.tag.strip_prefix("load:").and_then(|s| s.parse::<u64>().ok()) else { return };
        if n != self.seq {
            return;
        }
        match done.take::<ChainData>() {
            Ok(d) => {
                self.exp = 0;
                self.data = Some(d);
                self.subbed.clear();
                self.state = State::Ready;
                let spot = self.spot(cx);
                let want = self.want.take();
                let rows = self.rows();
                let mut row = if spot > 0.0 { nearest_index(rows, spot) } else { rows.len() / 2 };
                let mut side = self.side;
                if let Some((k, s)) = want {
                    if let Some(i) = rows.iter().position(|r| (r.strike - k).abs() < 1e-6) {
                        row = i;
                        side = s;
                    }
                }
                self.row = row;
                self.side = side;
                self.top = 0;
                self.center = true;
                self.sync_under(cx);
                self.sync_leg(Instant::now(), true, cx);
            }
            Err(e) => {
                self.data = None;
                let mut m = e.to_string();
                if let Some(h) = e.hint() {
                    m.push_str(" · ");
                    m.push_str(&h);
                }
                self.state = State::Error(m);
            }
        }
    }

    fn on_tick(&mut self, exchange: u8, token: u32, cx: &mut Cx) {
        self.under.on_tick(exchange, token, cx);
        self.leg.on_tick(exchange, token, cx);
        // Ticks come far more often than the second timer: they close the debounce on time.
        if self.leg_pending.is_some() {
            self.sync_leg(Instant::now(), false, cx);
        }
    }

    fn on_second(&mut self, cx: &mut Cx) {
        if self.show_charts {
            self.under.on_second(cx);
            self.leg.on_second(cx);
        }
        self.sync_leg(Instant::now(), false, cx);
    }

    fn on_key(&mut self, key: KeyEvent, cx: &mut Cx) -> bool {
        if self.input.is_some() {
            return self.key_input(key, cx);
        }
        if key.modifiers.contains(KeyModifiers::CONTROL) || key.modifiers.contains(KeyModifiers::ALT) {
            return false;
        }
        if self.board.on_key(key) {
            return true;
        }
        let panes = self.charts_up() || self.board.zoom;
        match key.code {
            KeyCode::Tab if panes => {
                self.board.next_pane();
                return true;
            }
            KeyCode::BackTab if panes => {
                self.board.prev_pane();
                return true;
            }
            _ => {}
        }
        if self.charts_up() && !self.board.is_focused(PANE_CHAIN) {
            let used = if self.board.is_focused(PANE_UNDER) { self.under.on_key(key, cx) } else { self.leg.on_key(key, cx) };
            if used {
                return true;
            }
            // Keys that belong to the whole workspace.
            return match key.code {
                KeyCode::Char('u' | 'C' | '[' | ']') => self.key_chain(key, cx),
                _ => false,
            };
        }
        let used = self.key_chain(key, cx);
        if used {
            self.sync_leg(Instant::now(), false, cx);
        }
        used
    }

    fn on_mouse(&mut self, m: MouseEvent, _area: Rect, cx: &mut Cx) -> bool {
        if self.board.on_mouse(m) {
            return true;
        }
        let at = (m.column, m.row).into();
        if matches!(m.kind, MouseEventKind::Down(MouseButton::Left)) {
            if let Some(i) = self.rects.iter().position(|r| r.width > 0 && r.contains(at)) {
                self.board.focus = i;
            }
        }
        if self.charts_up() {
            // A press goes to the chart under the pointer; the rest (wheel, drag, release) to both, and a chart
            // ignores what is not its own.
            let press = matches!(m.kind, MouseEventKind::Down(_));
            let mut used = false;
            if !press || self.rects[PANE_UNDER].contains(at) {
                used |= self.under.on_mouse(m, cx);
            }
            if !press || self.rects[PANE_LEG].contains(at) {
                used |= self.leg.on_mouse(m, cx);
            }
            if used || self.rects[PANE_UNDER].contains(at) || self.rects[PANE_LEG].contains(at) {
                return used;
            }
        }
        self.mouse_chain(m, cx)
    }

    fn selected(&self) -> Option<Instrument> {
        let other = if self.side == Side::Call { Side::Put } else { Side::Call };
        self.leg(self.side).or_else(|| self.leg(other)).map(|l| l.inst.clone())
    }

    fn hints(&self) -> Vec<(&'static str, &'static str)> {
        if self.input.is_some() {
            return vec![("Enter", "load"), ("Esc", "cancel")];
        }
        let mut h = if self.charts_up() && self.board.is_focused(PANE_UNDER) {
            self.under.hints()
        } else if self.charts_up() && self.board.is_focused(PANE_LEG) {
            self.leg.hints()
        } else {
            vec![
                ("↑↓", "strike"),
                ("←→", "call/put"),
                ("[ ]", "expiry"),
                ("g", "greeks"),
                ("u", "underlying"),
                ("a", "ATM"),
                ("Enter", "buy"),
                ("s", "sell"),
                ("c", "chart"),
            ]
        };
        h.push(("C", "charts"));
        if self.charts_up() || self.board.zoom {
            h.push(("Tab", "pane"));
        }
        h.extend(Board::HINTS);
        h
    }

    fn render(&mut self, f: &mut Frame, area: Rect, cx: &Cx) {
        let t = &cx.theme;
        self.rects = [Rect::ZERO; 3];
        self.last_width = area.width;
        self.show_charts = self.charts_fit(area.width);
        if area.width < 20 || area.height < 4 {
            return;
        }
        match &self.state {
            State::Idle | State::Loading => {
                self.board.focus = PANE_CHAIN;
                let b = widgets::panel(t, "Option chain", true);
                let inner = b.inner(area);
                f.render_widget(b, area);
                let what = match &self.target {
                    Some(Target::Name(n)) => format!("option chain for {n}"),
                    Some(Target::Inst(i)) => format!("option chain for {}", i.label()),
                    None => "option chain".into(),
                };
                widgets::loading(f, inner, cx, &what);
            }
            State::Error(m) => {
                self.board.focus = PANE_CHAIN;
                let b = widgets::panel(t, "Option chain", true);
                let inner = b.inner(area);
                f.render_widget(b, area);
                let r = widgets::centered(inner, inner.width, 4.min(inner.height));
                let lines = vec![
                    Line::from(Span::styled(m.clone(), Style::new().fg(t.down))),
                    Line::from(""),
                    Line::from(Span::styled("r retry   u pick another underlying (e.g. NIFTY, BANKNIFTY)", t.muted())),
                ];
                f.render_widget(Paragraph::new(lines).alignment(Alignment::Center).wrap(ratatui::widgets::Wrap { trim: true }), r);
            }
            State::Ready => {
                let (left, top, bottom) = if self.show_charts {
                    let [l, r] = self.board.split(0, area);
                    let [a, b] = self.board.split(1, r);
                    (l, a, b)
                } else {
                    self.board.focus = PANE_CHAIN;
                    (area, Rect::ZERO, Rect::ZERO)
                };
                self.rects = self.board.zoomed(area, [left, top, bottom]);
                if self.rects[PANE_CHAIN].width > 0 {
                    self.render_chain_pane(f, self.rects[PANE_CHAIN], cx);
                } else {
                    self.tab_hits.clear();
                    self.hit_rows.clear();
                    self.table_rect = Rect::ZERO;
                }
                for which in [PANE_UNDER, PANE_LEG] {
                    if self.rects[which].width > 0 {
                        self.render_chart_slot(f, self.rects[which], cx, which);
                    }
                }
                self.board.render_dividers(f, cx);
                self.subscribe(cx);
            }
        }
        self.render_input(f, area, cx);
    }
}
