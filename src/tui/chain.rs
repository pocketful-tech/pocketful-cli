//! Option chain workspace: mirrored calls | strike | puts table with OI bars, live ticks for visible legs only,
//! expiry tabs, PCR / max pain header, and a spot divider line.
//!
//! Keys: Up/Down (j/k) strike, Left/Right (h/l) call/put side, PgUp/PgDn page, Home/End first/last strike,
//! `a` jump to ATM, `[` / `]` expiry, `g` greeks on/off, `u` another underlying, `r` reload, Enter buy ticket
//! for the selected leg (b / s / c from the shell act on the same leg).
#![allow(clippy::collapsible_if, clippy::large_enum_variant)]

use crate::app::App;
use crate::cmd_market::{Expiry, Leg, StrikeRow, parse_chain};
use crate::error::{Error, Result};
use crate::feed::{FeedMode, Tick};
use crate::instruments::{self, Instrument};
use crate::tui::core::{Cx, FeedState, JobDone, View};
use crate::tui::widgets;
use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::{Alignment, Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use serde_json::json;
use std::collections::HashSet;

/* ------------------------------------------------------------------ data + job */

/// What to load a chain for.
#[derive(Clone)]
enum Target {
    Name(String),
    Inst(Instrument),
}

struct ChainData {
    label: String,
    spot_inst: Instrument,
    spot: f64,
    expiries: Vec<Expiry>,
    lot: u64,
}

/// Fetch the chain (same endpoint and token rules as `pf chain`), no printing.
fn fetch(app: &mut App, target: Target) -> Result<ChainData> {
    app.session()?;
    let under = match target {
        Target::Inst(i) => i,
        Target::Name(name) => {
            let p = instruments::parse_symbol(&name);
            if p.exchange.map(|e| e.0) == Some(instruments::MCX) {
                let sym = p.trading_symbol.to_ascii_uppercase();
                let mut futs: Vec<Instrument> =
                    app.search(&sym, "MCX")?.into_iter().filter(|i| i.kind() == "future" && i.symbol.eq_ignore_ascii_case(&sym)).collect();
                futs.sort_by(|x, y| x.expiry.cmp(&y.expiry));
                let f = futs.into_iter().next().ok_or_else(|| Error::not_found(format!("No MCX future for {sym}")))?;
                app.scrip_info(f.exchange, f.token, false).unwrap_or(f)
            } else {
                app.resolve(&name)?
            }
        }
    };
    let dx_name = instruments::derivative_exchange(under.exchange).ok_or_else(|| Error::usage(format!("{} has no option chain", under.id())))?;
    let dx = instruments::parse_exchange(Some(&json!(dx_name))).map(|e| e.0).unwrap_or(instruments::NFO);
    let is_deriv = matches!(under.exchange, instruments::NFO | instruments::BFO);
    let token = if is_deriv { under.underlying_token.unwrap_or(under.token) } else { under.token };
    let spot_inst = if under.exchange == instruments::MCX || !is_deriv {
        under.clone()
    } else {
        let ex = instruments::spot_exchange(under.exchange);
        app.scrip_info(ex, token, false).unwrap_or_else(|_| Instrument { exchange: ex, token, ..under.clone() })
    };
    let spot = app.ltp(&spot_inst).unwrap_or(0.0);
    let d = app.api().post("v1/optionchain/fetchOptionChain", &json!({"exchange": dx_name, "token": token, "num": 100, "price": spot}))?;
    let expiries: Vec<Expiry> = parse_chain(&d, dx).into_iter().filter(|e| !e.strikes.is_empty()).collect();
    if expiries.is_empty() {
        return Err(Error::not_found(format!("No options listed for {}", under.label())));
    }
    let first = expiries.iter().flat_map(|e| e.strikes.iter()).find_map(|r| r.call.as_ref().or(r.put.as_ref())).map(|l| l.inst.clone());
    let mut lot = first.as_ref().map(|i| i.lot_size).unwrap_or(0);
    // Chain rows may omit the lot size: ask the contract details of one leg.
    if lot <= 1
        && let Some(i) = &first
        && let Ok(full) = app.scrip_info(i.exchange, i.token, false)
    {
        lot = full.lot_size;
    }
    Ok(ChainData { label: spot_inst.label(), spot_inst, spot, expiries, lot })
}

/* ------------------------------------------------------------------ maths + formatting */

/// Put OI / call OI over the strikes whose OI is known; None when there is no call OI yet.
fn pcr(rows: &[StrikeRow], oi: &dyn Fn(&Instrument) -> Option<f64>) -> Option<f64> {
    let (mut c, mut p) = (0.0, 0.0);
    for r in rows {
        c += r.call.as_ref().and_then(|l| oi(&l.inst)).unwrap_or(0.0);
        p += r.put.as_ref().and_then(|l| oi(&l.inst)).unwrap_or(0.0);
    }
    if c > 0.0 { Some(p / c) } else { None }
}

/// Strike where option writers lose least: minimise sum(callOI * max(0, K - k)) + sum(putOI * max(0, k - K)).
fn max_pain(rows: &[StrikeRow], oi: &dyn Fn(&Instrument) -> Option<f64>) -> Option<f64> {
    let data: Vec<(f64, f64, f64)> = rows
        .iter()
        .map(|r| (r.strike, r.call.as_ref().and_then(|l| oi(&l.inst)).unwrap_or(0.0), r.put.as_ref().and_then(|l| oi(&l.inst)).unwrap_or(0.0)))
        .collect();
    if data.iter().all(|d| d.1 <= 0.0 && d.2 <= 0.0) {
        return None;
    }
    let mut best: Option<(f64, f64)> = None;
    for (k, _, _) in &data {
        let pain: f64 = data.iter().map(|(s, c, p)| c * (k - s).max(0.0) + p * (s - k).max(0.0)).sum();
        if best.map(|b| pain < b.1).unwrap_or(true) {
            best = Some((*k, pain));
        }
    }
    best.map(|b| b.0)
}

/// Index of the strike nearest to spot.
fn nearest_index(rows: &[StrikeRow], spot: f64) -> usize {
    rows.iter().enumerate().min_by(|a, b| (a.1.strike - spot).abs().total_cmp(&(b.1.strike - spot).abs())).map(|x| x.0).unwrap_or(0)
}

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

/// Calendar days from IST today to a 'YYYY-MM-DD' date.
fn days_to(date: &str, now_secs: i64) -> Option<i64> {
    let mut it = date.split('-');
    let y: i64 = it.next()?.parse().ok()?;
    let m: i64 = it.next()?.parse().ok()?;
    let d: i64 = it.next()?.parse().ok()?;
    let today = (now_secs + 19_800).div_euclid(86_400);
    Some(days_from_civil(y, m, d) - today)
}

const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];

/// "2026-12-03" -> "03 Dec"
fn short_date(date: &str) -> String {
    let mut it = date.split('-');
    let _y = it.next();
    let m: usize = it.next().and_then(|x| x.parse().ok()).unwrap_or(0);
    let d = it.next().unwrap_or("");
    match MONTHS.get(m.wrapping_sub(1)) {
        Some(mon) if !d.is_empty() => format!("{d} {mon}"),
        _ => date.to_string(),
    }
}

fn now_secs() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

/// Short quantities: 950, 12.3K, 4.56L, 1.20Cr.
fn qty(n: f64) -> String {
    let a = n.abs();
    if a >= 1e7 {
        format!("{:.2}Cr", n / 1e7)
    } else if a >= 1e5 {
        format!("{:.2}L", n / 1e5)
    } else if a >= 1e4 {
        format!("{:.1}K", n / 1e3)
    } else {
        format!("{n:.0}")
    }
}

fn signed_qty(n: f64) -> String {
    if n > 0.0 { format!("+{}", qty(n)) } else { qty(n) }
}

fn strike_text(k: f64) -> String {
    if k.fract().abs() < 1e-9 { crate::out::money(k, 0) } else { crate::out::money(k, 2) }
}

fn fit(s: &str, w: usize) -> String {
    let n = s.chars().count();
    if n >= w { s.chars().skip(n - w).collect() } else { format!("{}{s}", " ".repeat(w - n)) }
}

/* ------------------------------------------------------------------ columns */

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Col {
    Bar,
    Oi,
    OiChg,
    Vol,
    Iv,
    Delta,
    Chg,
    Ltp,
}

impl Col {
    /// Call-side order, outermost first. Puts use the reverse so LTP hugs the strike on both sides.
    const ALL: [Col; 8] = [Col::Bar, Col::Oi, Col::OiChg, Col::Vol, Col::Iv, Col::Delta, Col::Chg, Col::Ltp];
    fn width(self) -> usize {
        match self {
            Col::Bar => 8,
            Col::Oi => 8,
            Col::OiChg => 8,
            Col::Vol => 7,
            Col::Iv => 5,
            Col::Delta => 6,
            Col::Chg => 7,
            Col::Ltp => 9,
        }
    }
    /// Higher survives longer when the screen is narrow.
    fn priority(self) -> u8 {
        match self {
            Col::Bar => 1,
            Col::OiChg => 2,
            Col::Vol => 3,
            Col::Iv => 4,
            Col::Chg => 5,
            Col::Delta => 6,
            Col::Ltp | Col::Oi => 9,
        }
    }
    fn title(self) -> &'static str {
        match self {
            Col::Bar => "",
            Col::Oi => "OI",
            Col::OiChg => "OI chg",
            Col::Vol => "Vol",
            Col::Iv => "IV",
            Col::Delta => "Delta",
            Col::Chg => "Chg%",
            Col::Ltp => "LTP",
        }
    }
}

const STRIKE_W: usize = 9;

/// Columns that fit `inner_w` (one side, call order) and the bar width.
fn plan_cols(inner_w: usize, greeks: bool) -> (Vec<Col>, usize) {
    let mut cols: Vec<Col> = Col::ALL.iter().copied().filter(|c| greeks || !matches!(c, Col::Iv | Col::Delta)).collect();
    let total = |cols: &[Col], bar: usize| -> usize {
        let side: usize = cols.iter().map(|c| if *c == Col::Bar { bar } else { c.width() }).sum::<usize>() + cols.len();
        2 * side + STRIKE_W
    };
    while total(&cols, Col::Bar.width()) > inner_w && cols.len() > 2 {
        let Some(drop) = cols.iter().enumerate().min_by_key(|(_, c)| c.priority()).map(|x| x.0) else { break };
        cols.remove(drop);
    }
    let mut bar = Col::Bar.width();
    if cols.contains(&Col::Bar) {
        let left = inner_w.saturating_sub(total(&cols, bar));
        bar = (bar + left / 2).min(18);
    }
    (cols, bar)
}

/* ------------------------------------------------------------------ view */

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

    fn header_lines(&self, cx: &Cx, compact: bool) -> Vec<Line<'static>> {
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
                l1.push(widgets::change_span(t, ch, p));
            }
        } else {
            l1.push(Span::styled("spot n/a", t.muted()));
        }
        if let Some(e) = self.expiry() {
            let dte = days_to(&e.date, now_secs()).map(|n| format!(" · {n}d")).unwrap_or_default();
            l1.push(Span::styled("   Expiry ", t.muted()));
            l1.push(Span::styled(format!("{}{dte}", short_date(&e.date)), t.bold()));
        }
        let rows = self.rows();
        let oi = |i: &Instrument| Self::oi_of(cx, i);
        let known = rows.iter().filter(|r| r.call.as_ref().and_then(|l| oi(&l.inst)).is_some() || r.put.as_ref().and_then(|l| oi(&l.inst)).is_some()).count();
        let partial = if known < rows.len() { "*" } else { "" };
        let pcr_t = pcr(rows, &oi).map(|p| format!("{p:.2}{partial}")).unwrap_or_else(|| "-".into());
        let mp_t = max_pain(rows, &oi).map(|k| format!("{}{partial}", strike_text(k))).unwrap_or_else(|| "-".into());
        let atm_t = if spot > 0.0 && !rows.is_empty() { strike_text(rows[nearest_index(rows, spot)].strike) } else { "-".into() };
        let mut l2 = vec![
            Span::styled("PCR ", t.muted()),
            Span::styled(pcr_t, t.bold()),
            Span::styled("   Max pain ", t.muted()),
            Span::styled(mp_t, t.bold()),
            Span::styled("   ATM ", t.muted()),
            Span::styled(atm_t, t.bold()),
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

    #[allow(clippy::too_many_arguments)]
    fn cell_spans(&self, cx: &Cx, leg: Option<&Leg>, side: Side, cols: &[Col], bar_w: usize, bg: Option<Color>, max_oi: f64, sel: bool) -> Vec<Span<'static>> {
        let t = &cx.theme;
        let mut out: Vec<Span<'static>> = vec![];
        let order: Vec<Col> = if side == Side::Call { cols.to_vec() } else { cols.iter().rev().copied().collect() };
        let tick: Option<&Tick> = leg.and_then(|l| cx.tick_of(&l.inst));
        let signed = |v: f64, base: Style| {
            base.fg(if v > 0.0 {
                t.up
            } else if v < 0.0 {
                t.down
            } else {
                t.muted
            })
        };
        for (n, c) in order.iter().enumerate() {
            let w = if *c == Col::Bar { bar_w } else { c.width() };
            let mut base = t.base();
            if let Some(b) = bg {
                base = base.bg(b);
            }
            if sel {
                base = t.selected();
            }
            let (text, st): (String, Style) = match c {
                Col::Bar => {
                    let oi = tick.and_then(|x| x.oi).unwrap_or(0.0);
                    let half = if max_oi > 0.0 { ((oi / max_oi).clamp(0.0, 1.0) * w as f64 * 2.0).round() as usize } else { 0 };
                    let mut s = "█".repeat(half / 2);
                    let color = if side == Side::Call { t.down } else { t.up };
                    let body = if side == Side::Call {
                        if half % 2 == 1 {
                            s.push('▌');
                        }
                        format!("{s:<w$}")
                    } else {
                        let mut r = String::new();
                        if half % 2 == 1 {
                            r.push('▐');
                        }
                        r.push_str(&s);
                        format!("{r:>w$}")
                    };
                    (body, base.fg(color))
                }
                Col::Oi => (tick.and_then(|x| x.oi).map(qty).unwrap_or_else(|| "-".into()), base),
                Col::OiChg => match tick.and_then(|x| x.oi_change) {
                    Some(v) => (signed_qty(v), signed(v, base)),
                    None => ("-".into(), base.fg(t.muted)),
                },
                Col::Vol => (tick.and_then(|x| x.volume).map(|v| qty(v as f64)).unwrap_or_else(|| "-".into()), base),
                Col::Iv => (tick.and_then(|x| x.iv).filter(|v| *v > 0.0).map(|v| format!("{v:.1}")).unwrap_or_else(|| "-".into()), base),
                Col::Delta => (tick.and_then(|x| x.delta).map(|v| format!("{v:.2}")).unwrap_or_else(|| "-".into()), base),
                Col::Chg => {
                    let ch = tick.and_then(|x| x.change);
                    let prev = tick.and_then(|x| x.prev_close).filter(|p| *p > 0.0);
                    match (ch, prev) {
                        (Some(ch), Some(p)) => (format!("{:+.1}%", ch / p * 100.0), signed(ch, base)),
                        _ => ("-".into(), base.fg(t.muted)),
                    }
                }
                Col::Ltp => match (tick.and_then(|x| x.ltp).filter(|p| *p > 0.0), leg) {
                    (Some(p), _) => (widgets::money(p), base.add_modifier(Modifier::BOLD)),
                    (None, Some(l)) if l.close > 0.0 => (widgets::money(l.close), base.fg(t.muted)),
                    _ => ("-".into(), base.fg(t.muted)),
                },
            };
            if leg.is_none() {
                out.push(Span::styled(" ".repeat(w), base));
            } else {
                out.push(Span::styled(fit(&text, w), st));
            }
            if n + 1 < order.len() {
                out.push(Span::styled(" ", base));
            }
        }
        out
    }

    fn render_table(&mut self, f: &mut Frame, area: Rect, cx: &Cx) {
        let t = &cx.theme;
        let spot = self.spot(cx);
        let note = format!("greeks {}", if self.greeks { "on" } else { "off" });
        let b = widgets::panel_note(t, "Strikes", note, true);
        let inner = b.inner(area);
        f.render_widget(b, area);
        self.table_rect = inner;
        self.hit_rows.clear();
        if inner.height < 3 || inner.width < 20 {
            return;
        }
        let band = inner.height >= 10;
        let head_h = 1 + band as u16;
        let body = Rect { x: inner.x, y: inner.y + head_h, width: inner.width, height: inner.height - head_h };
        self.rows_visible = body.height as usize;
        let (cols, bar_w) = plan_cols(inner.width as usize, self.greeks);
        self.fix_scroll(spot);
        let rows_all: &[StrikeRow] = self.data.as_ref().and_then(|d| d.expiries.get(self.exp)).map(|e| e.strikes.as_slice()).unwrap_or(&[]);
        let sw: usize = cols.iter().map(|c| if *c == Col::Bar { bar_w } else { c.width() }).sum::<usize>() + cols.len().saturating_sub(1);
        let total = 2 * sw + 2 + STRIKE_W;
        let pad = (inner.width as usize).saturating_sub(total) / 2;
        let left_x = inner.x + pad as u16;
        self.strike_x = (left_x + sw as u16 + 1, left_x + sw as u16 + 1 + STRIKE_W as u16);

        // Header rows.
        let pad_s = " ".repeat(pad);
        let mut head: Vec<Span<'static>> = vec![Span::styled(pad_s.clone(), t.header())];
        for (n, c) in cols.iter().enumerate() {
            let w = if *c == Col::Bar { bar_w } else { c.width() };
            head.push(Span::styled(fit(c.title(), w), t.header()));
            if n + 1 < cols.len() {
                head.push(Span::styled(" ", t.header()));
            }
        }
        head.push(Span::styled(format!(" {:^w$} ", "STRIKE", w = STRIKE_W), Style::new().fg(t.accent).bg(t.surface2).add_modifier(Modifier::BOLD)));
        for (n, c) in cols.iter().rev().enumerate() {
            let w = if *c == Col::Bar { bar_w } else { c.width() };
            head.push(Span::styled(fit(c.title(), w), t.header()));
            if n + 1 < cols.len() {
                head.push(Span::styled(" ", t.header()));
            }
        }
        let used = pad + sw * 2 + 2 + STRIKE_W;
        head.push(Span::styled(" ".repeat((inner.width as usize).saturating_sub(used)), t.header()));
        let mut y = inner.y;
        if band {
            let on = t.accent().add_modifier(Modifier::BOLD);
            let (cs, ps) = if self.side == Side::Call { (on, t.muted()) } else { (t.muted(), on) };
            let line = Line::from(vec![
                Span::raw(pad_s.clone()),
                Span::styled(format!("{:^w$}", "CALLS", w = sw), cs),
                Span::raw(" ".repeat(STRIKE_W + 2)),
                Span::styled(format!("{:^w$}", "PUTS", w = sw), ps),
            ]);
            f.render_widget(Paragraph::new(line), Rect { x: inner.x, y, width: inner.width, height: 1 });
            y += 1;
        }
        f.render_widget(Paragraph::new(Line::from(head)), Rect { x: inner.x, y, width: inner.width, height: 1 });

        // Body.
        let max_oi = rows_all.iter().flat_map(|r| [r.call.as_ref(), r.put.as_ref()]).flatten().filter_map(|l| Self::oi_of(cx, &l.inst)).fold(0.0f64, f64::max);
        let atm = if spot > 0.0 { Some(nearest_index(rows_all, spot)) } else { None };
        let items = Self::items(rows_all, self.top, body.height as usize, spot);
        let mut lines: Vec<Line<'static>> = vec![];
        let mut hits = vec![];
        for (n, it) in items.iter().enumerate() {
            let ry = body.y + n as u16;
            match it {
                Item::Spot => {
                    let label = format!(" spot {} ", widgets::money(spot));
                    let w = inner.width as usize;
                    let lw = label.chars().count();
                    let l = w.saturating_sub(lw) / 2;
                    let r = w.saturating_sub(lw + l);
                    lines.push(Line::from(Span::styled(format!("{}{}{}", "─".repeat(l), label, "─".repeat(r)), Style::new().fg(t.accent))));
                }
                Item::Strike(i) => {
                    let Some(r) = rows_all.get(*i) else { continue };
                    let is_sel = *i == self.row;
                    let itm_call = spot > 0.0 && r.strike < spot;
                    let itm_put = spot > 0.0 && r.strike > spot;
                    let is_atm = atm == Some(*i);
                    let mut spans: Vec<Span<'static>> = vec![Span::raw(pad_s.clone())];
                    spans.extend(self.cell_spans(
                        cx,
                        r.call.as_ref(),
                        Side::Call,
                        &cols,
                        bar_w,
                        itm_call.then_some(t.surface2),
                        max_oi,
                        is_sel && self.side == Side::Call,
                    ));
                    let mut ks =
                        if is_atm { Style::new().fg(t.on_accent).bg(t.accent).add_modifier(Modifier::BOLD) } else { Style::new().fg(t.fg).bg(t.surface) };
                    if is_sel && !is_atm {
                        ks = ks.add_modifier(Modifier::BOLD).fg(t.accent);
                    }
                    spans.push(Span::styled(format!(" {:^w$} ", strike_text(r.strike), w = STRIKE_W), ks));
                    spans.extend(self.cell_spans(
                        cx,
                        r.put.as_ref(),
                        Side::Put,
                        &cols,
                        bar_w,
                        itm_put.then_some(t.surface2),
                        max_oi,
                        is_sel && self.side == Side::Put,
                    ));
                    lines.push(Line::from(spans));
                    hits.push((ry, *i));
                }
            }
        }
        let shown = hits.len();
        self.hit_rows = hits;
        f.render_widget(Paragraph::new(lines), body);
        let more_dn = self.top + shown < rows_all.len();
        if body.height > 0 && inner.width > 4 {
            if self.top > 0 {
                f.render_widget(
                    Paragraph::new(Span::styled("▲", t.faint())).alignment(Alignment::Right),
                    Rect { x: inner.x, y: body.y, width: inner.width, height: 1 },
                );
            }
            if more_dn {
                f.render_widget(
                    Paragraph::new(Span::styled("▼", t.faint())).alignment(Alignment::Right),
                    Rect { x: inner.x, y: body.y + body.height - 1, width: inner.width, height: 1 },
                );
            }
        }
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

    fn on_key(&mut self, key: KeyEvent, cx: &mut Cx) -> bool {
        if self.input.is_some() {
            return self.key_input(key, cx);
        }
        if key.modifiers.contains(KeyModifiers::CONTROL) || key.modifiers.contains(KeyModifiers::ALT) {
            return false;
        }
        let page = self.rows_visible.max(2) as isize - 1;
        match key.code {
            KeyCode::Char('u') => {
                self.input = Some(String::new());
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

    fn on_mouse(&mut self, m: MouseEvent, _area: Rect, cx: &mut Cx) -> bool {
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

    fn selected(&self) -> Option<Instrument> {
        let other = if self.side == Side::Call { Side::Put } else { Side::Call };
        self.leg(self.side).or_else(|| self.leg(other)).map(|l| l.inst.clone())
    }

    fn hints(&self) -> Vec<(&'static str, &'static str)> {
        if self.input.is_some() {
            return vec![("Enter", "load"), ("Esc", "cancel")];
        }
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
    }

    fn render(&mut self, f: &mut Frame, area: Rect, cx: &Cx) {
        let t = &cx.theme;
        if area.width < 20 || area.height < 4 {
            return;
        }
        match &self.state {
            State::Idle | State::Loading => {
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
                let compact = area.height < 22;
                let hh = if compact { 3 } else { 4 };
                let show_tabs = area.height >= 12;
                let [head, tabs, table] =
                    Layout::vertical([Constraint::Length(hh), Constraint::Length(if show_tabs { 3 } else { 0 }), Constraint::Min(3)]).areas(area);
                let hb = widgets::panel(t, "Chain", false);
                let hi = hb.inner(head);
                f.render_widget(hb, head);
                f.render_widget(Paragraph::new(self.header_lines(cx, compact)), hi);
                self.tab_hits.clear();
                if show_tabs {
                    let tb = widgets::panel_note(t, "Expiry", "[ ] switch".to_string(), false);
                    let ti = tb.inner(tabs);
                    f.render_widget(tb, tabs);
                    self.tabs(f, ti, cx);
                }
                self.render_table(f, table, cx);
                self.subscribe(cx);
            }
        }
        self.render_input(f, area, cx);
    }
}

/* ------------------------------------------------------------------ tests */

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::widgets::{snapshot, test_cx};

    fn inst(ex: u8, token: u64, sym: &str, strike: Option<f64>, ot: Option<&str>) -> Instrument {
        Instrument {
            exchange: ex,
            exchange_name: instruments::exchange_name(ex).to_string(),
            token,
            trading_symbol: sym.into(),
            symbol: "NIFTY".into(),
            name: "NIFTY".into(),
            instrument_type: if ot.is_some() { "OPTIDX".into() } else { "INDEX".into() },
            segment: None,
            expiry: Some("2026-12-03".into()),
            strike,
            option_type: ot.map(|s| s.to_string()),
            lot_size: 75,
            tick_size: 0.05,
            freeze_qty: None,
            underlying_token: Some(26000),
            is_index: ot.is_none(),
            isin: None,
            is_tradable: None,
            alternate_token: None,
            dpr: None,
            surveillance: None,
            trading_unit_factor: None,
            agri: false,
            mtf_eligible: None,
        }
    }

    fn fixture() -> ChainData {
        let mut strikes = vec![];
        for n in 0..30u64 {
            let k = 23_300.0 + 50.0 * n as f64;
            let mk = |side: &str, base: u64| Leg {
                inst: inst(instruments::NFO, base + n, &format!("NIFTY26DEC{}{side}", k as u64), Some(k), Some(side)),
                close: ((24_000.0 - k).abs() * 0.4 + 20.0).max(1.0),
            };
            strikes.push(StrikeRow { strike: k, call: Some(mk("CE", 1000)), put: Some(mk("PE", 2000)) });
        }
        let exp = |d: &str| Expiry { label: d.into(), date: d.into(), strikes: vec![] };
        let mut e0 = exp("2026-12-03");
        e0.strikes = strikes;
        ChainData {
            label: "Nifty 50".into(),
            spot_inst: inst(instruments::NSE, 26000, "Nifty 50", None, None),
            spot: 24_020.35,
            expiries: vec![e0, exp("2026-12-10"), exp("2026-12-31")],
            lot: 75,
        }
    }

    fn ready_view(cx: &mut Cx) -> ChainView {
        let mut v = ChainView::new();
        let d = fixture();
        for (n, r) in d.expiries[0].strikes.iter().enumerate() {
            let oi_c = 100_000.0 + 40_000.0 * (10 - (n as i64 - 18).abs()).max(0) as f64;
            let oi_p = 120_000.0 + 30_000.0 * (10 - (n as i64 - 10).abs()).max(0) as f64;
            for (l, oi) in [(r.call.as_ref(), oi_c), (r.put.as_ref(), oi_p)] {
                let Some(l) = l else { continue };
                cx.ticks.insert(
                    (l.inst.exchange, l.inst.token as u32),
                    Tick {
                        kind: "marketdata",
                        exchange: l.inst.exchange,
                        token: l.inst.token as u32,
                        ltp: Some(l.close + 1.5),
                        change: Some(1.2),
                        prev_close: Some(l.close),
                        oi: Some(oi),
                        oi_change: Some(if n % 2 == 0 { 12_500.0 } else { -8_000.0 }),
                        volume: Some(150_000 + n as u32 * 1000),
                        iv: Some(13.4),
                        delta: Some(0.5),
                        ..Default::default()
                    },
                );
            }
        }
        cx.ticks.insert(
            (instruments::NSE, 26000),
            Tick {
                kind: "compact",
                exchange: instruments::NSE,
                token: 26000,
                ltp: Some(24_020.35),
                change: Some(45.2),
                prev_close: Some(23_975.15),
                ..Default::default()
            },
        );
        v.data = Some(d);
        v.state = State::Ready;
        v.row = 14;
        v.center = true;
        v
    }

    fn draw(v: &mut ChainView, cx: &Cx, w: u16, h: u16) -> String {
        let s = snapshot(w, h, |f| v.render(f, f.area(), cx));
        if std::env::var_os("PF_SNAPSHOT").is_some() {
            println!("---- {w}x{h}\n{s}");
        }
        s
    }

    #[test]
    fn maths() {
        let mk = |k: f64| StrikeRow {
            strike: k,
            call: Some(Leg { inst: inst(instruments::NFO, k as u64, "C", Some(k), Some("CE")), close: 0.0 }),
            put: Some(Leg { inst: inst(instruments::NFO, k as u64 + 5000, "P", Some(k), Some("PE")), close: 0.0 }),
        };
        let rows = vec![mk(100.0), mk(110.0), mk(120.0)];
        let oi = |i: &Instrument| -> Option<f64> {
            Some(match (i.option_type.as_deref(), i.strike) {
                (Some("CE"), Some(100.0)) => 10.0,
                (Some("CE"), Some(110.0)) => 20.0,
                (Some("CE"), _) => 30.0,
                (_, Some(100.0)) => 30.0,
                (_, Some(110.0)) => 20.0,
                _ => 10.0,
            })
        };
        // Calls total 60, puts total 60.
        assert_eq!(pcr(&rows, &oi), Some(1.0));
        // At 100: puts 20*10+10*20=400. At 110: calls 10*10 + puts 10*10 = 200. At 120: calls 10*20+20*10=400.
        assert_eq!(max_pain(&rows, &oi), Some(110.0));
        assert_eq!(pcr(&[], &oi), None);
        assert_eq!(nearest_index(&rows, 118.0), 2);
    }

    #[test]
    fn dates() {
        let now = days_from_civil(2026, 12, 29) * 86_400 + 12 * 3600;
        assert_eq!(days_to("2026-12-31", now), Some(2));
        assert_eq!(days_to("2026-12-29", now), Some(0));
        assert_eq!(short_date("2026-12-03"), "03 Dec");
        assert_eq!(qty(1_234_567.0), "12.35L");
    }

    #[test]
    fn columns_degrade() {
        let (c, _) = plan_cols(78, false);
        assert!(c.contains(&Col::Oi) && c.contains(&Col::Ltp));
        let (c, b) = plan_cols(158, true);
        assert_eq!(c.len(), 8);
        assert!(b >= 8);
        let (c, _) = plan_cols(30, true);
        assert!(c.contains(&Col::Oi) && c.contains(&Col::Ltp));
    }

    #[test]
    fn snapshots() {
        let mut cx = test_cx();
        for (w, h) in [(160u16, 45u16), (120, 32), (80, 24)] {
            let mut v = ready_view(&mut cx);
            let s = draw(&mut v, &cx, w, h);
            assert!(s.contains("PCR"), "{s}");
            assert!(s.contains("Max pain"), "{s}");
            assert!(s.contains("STRIKE"), "{s}");
            assert!(s.contains("spot 24,020.35"), "{s}");
            assert!(s.contains("24,000"), "{s}");
            assert!(s.contains("LTP") && s.contains("OI"), "{s}");
            assert!(s.contains("ATM 24,000"), "{s}");
        }
        let mut v = ready_view(&mut cx);
        v.greeks = true;
        let s = draw(&mut v, &cx, 160, 45);
        assert!(s.contains("Delta") && s.contains("IV"), "{s}");
        let s = draw(&mut v, &cx, 80, 24);
        assert!(s.contains("LTP"), "{s}");
    }

    #[test]
    fn selection_and_keys() {
        let mut cx = test_cx();
        let mut v = ready_view(&mut cx);
        draw(&mut v, &cx, 120, 32);
        let before = v.selected().map(|i| i.trading_symbol);
        assert_eq!(before.as_deref(), Some("NIFTY26DEC24000CE"));
        let k = |c| KeyEvent::new(c, KeyModifiers::NONE);
        assert!(v.on_key(k(KeyCode::Right), &mut cx));
        assert_eq!(v.selected().map(|i| i.option_type.unwrap_or_default()).as_deref(), Some("PE"));
        assert!(v.on_key(k(KeyCode::Down), &mut cx));
        draw(&mut v, &cx, 120, 32);
        assert_eq!(v.selected().and_then(|i| i.strike), Some(24_050.0));
        assert!(v.on_key(k(KeyCode::Char(']')), &mut cx));
        assert_eq!(v.exp, 1);
        draw(&mut v, &cx, 80, 24);
        assert!(v.selected().is_none());
        assert!(v.on_key(k(KeyCode::Char('u')), &mut cx));
        assert!(v.captures_input());
        let s = draw(&mut v, &cx, 80, 24);
        assert!(s.contains("Underlying"), "{s}");
        v.on_key(k(KeyCode::Esc), &mut cx);
        assert!(!v.captures_input());
        for (w, h) in [(20u16, 4u16), (40, 8), (250, 70), (80, 10)] {
            let mut v = ready_view(&mut cx);
            draw(&mut v, &cx, w, h);
        }
    }

    #[test]
    fn states() {
        let cx = test_cx();
        let mut v = ChainView::new();
        assert!(draw(&mut v, &cx, 80, 24).contains("option chain"));
        v.state = State::Error("No options listed for X".into());
        assert!(draw(&mut v, &cx, 80, 24).contains("No options listed"));
    }
}
