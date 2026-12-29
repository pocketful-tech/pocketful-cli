//! Chart workspace: candlesticks with volume, overlays (SMA, EMA, Bollinger, VWAP), RSI and MACD panes,
//! a crosshair with an OHLCV readout, ten intervals, and live updates from the feed.

mod indicators;
mod panes;
mod scale;

use crate::app::App;
use crate::cmd_market::{Candle, aggregate, parse_candles, spec_of};
use crate::error::{Error, Result};
use crate::feed::FeedMode;
use crate::instruments::Instrument;
use crate::tui::core::{Cx, FeedState, JobDone, View};
use crate::tui::widgets;
use crate::util::{self, DAY_MS};
use indicators::Ind;
use panes::{Geom, MacdPane, PricePane, RsiPane, VolumePane};
use ratatui::Frame;
use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::{Alignment, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use scale::{DEFAULT_INTERVAL, INTERVALS, Kind, Scale};
use serde_json::json;

/// (columns per bar including gap, columns of the bar body).
const ZOOM: [(u16, u16); 5] = [(1, 1), (2, 1), (4, 3), (6, 5), (8, 7)];
const DEFAULT_ZOOM: usize = 1;

enum Load {
    Idle,
    Loading,
    Error(String),
    Ready,
}

enum Target {
    Inst(Box<Instrument>),
    Symbol(String),
}

struct Loaded {
    inst: Instrument,
    candles: Vec<Candle>,
}

/// One older window of candles.
struct Older {
    candles: Vec<Candle>,
}

/// State of on-demand history loading to the left of the oldest bar.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum OlderState {
    Idle,
    Loading,
    /// A fetch returned nothing older: the start of history.
    Done,
    Failed,
}

/// Start asking for older candles when the left edge is within this many bars of the oldest one.
const OLDER_MARGIN: usize = 10;

/// Merge an older window in front of `existing` (sorted, unique). Returns how many bars were added.
/// Bars at or after the oldest existing bar are dropped, so overlapping windows never duplicate.
fn prepend_older(existing: &mut Vec<Candle>, mut older: Vec<Candle>) -> usize {
    older.sort_by_key(|c| c.time);
    older.dedup_by_key(|c| c.time);
    if let Some(first) = existing.first() {
        let t0 = first.time;
        older.retain(|c| c.time < t0);
    }
    let n = older.len();
    if n > 0 {
        older.append(existing);
        *existing = older;
    }
    n
}

/// Where things were drawn last frame (for the mouse).
#[derive(Clone)]
struct Layout {
    bar_row: u16,
    chips: Vec<(Rect, usize)>,
    plot: Rect,
    price: Rect,
    scale: Scale,
    geo: Geom,
    start: usize,
    cnt: usize,
}

pub struct ChartView {
    inst: Option<Instrument>,
    sym: String,
    exch: String,
    tick: f64,
    interval: usize,
    candles: Vec<Candle>,
    ind: Ind,
    dirty: bool,
    state: Load,
    seq: u64,
    older: OlderState,
    level: usize,
    /// Bars hidden to the right of the window (0 = latest bar at the right edge).
    offset: usize,
    vis: usize,
    plot_w: usize,
    cursor: Option<usize>,
    cursor_price: Option<f64>,
    show_sma: bool,
    show_ema: bool,
    show_bb: bool,
    show_vwap: bool,
    show_rsi: bool,
    show_macd: bool,
    show_vol: bool,
    layout: Option<Layout>,
}

impl ChartView {
    pub fn new() -> Self {
        ChartView {
            inst: None,
            sym: String::new(),
            exch: String::new(),
            tick: 0.05,
            interval: DEFAULT_INTERVAL,
            candles: vec![],
            ind: Ind::default(),
            dirty: false,
            state: Load::Idle,
            seq: 0,
            older: OlderState::Idle,
            level: DEFAULT_ZOOM,
            offset: 0,
            vis: 60,
            plot_w: 100,
            cursor: None,
            cursor_price: None,
            show_sma: true,
            show_ema: false,
            show_bb: false,
            show_vwap: false,
            show_rsi: false,
            show_macd: false,
            show_vol: true,
            layout: None,
        }
    }

    fn kind(&self) -> Kind {
        INTERVALS[self.interval.min(INTERVALS.len() - 1)].kind
    }

    fn set_inst(&mut self, i: Instrument, cx: &mut Cx) {
        self.sym = if i.trading_symbol.is_empty() { i.symbol.clone() } else { i.trading_symbol.clone() };
        self.exch = i.display_exchange().to_string();
        if i.tick_size > 0.0 {
            self.tick = i.tick_size;
        }
        cx.feed.sub_inst(&i, FeedMode::MarketData);
        self.inst = Some(i);
    }

    fn start(&mut self, cx: &mut Cx, target: Target) {
        self.seq += 1;
        self.older = OlderState::Idle;
        self.state = Load::Loading;
        self.candles.clear();
        self.ind = Ind::default();
        self.cursor = None;
        self.cursor_price = None;
        self.offset = 0;
        self.layout = None;
        if let Target::Inst(i) = &target {
            self.set_inst((**i).clone(), cx);
        }
        let iv = self.interval;
        cx.jobs.spawn("chart", format!("load:{}", self.seq), move |app| -> Result<Loaded> {
            app.session()?;
            let inst = match target {
                Target::Inst(i) => *i,
                Target::Symbol(s) => app.resolve(&s)?,
            };
            let candles = fetch(app, &inst, iv)?;
            Ok(Loaded { inst, candles })
        });
    }

    /// The first visible bar index (left edge of the window).
    fn left_edge(&self) -> usize {
        self.candles.len().saturating_sub(self.offset + self.vis)
    }

    fn wants_older(&self) -> bool {
        matches!(self.state, Load::Ready) && self.older == OlderState::Idle && !self.candles.is_empty() && self.left_edge() <= OLDER_MARGIN
    }

    /// Fetch the window before the oldest loaded bar when the view has reached the left edge.
    fn maybe_older(&mut self, cx: &mut Cx) {
        if !self.wants_older() {
            return;
        }
        let (Some(inst), Some(first)) = (self.inst.clone(), self.candles.first().map(|c| c.time)) else { return };
        self.older = OlderState::Loading;
        let iv = self.interval;
        cx.jobs.spawn("chart", format!("older:{}", self.seq), move |app| -> Result<Older> {
            app.session()?;
            Ok(Older { candles: fetch_before(app, &inst, iv, first)? })
        });
    }

    /// Apply an older window. Keeps the same candles on screen: `offset` counts bars hidden on the
    /// right, so it stays put, while indices (the crosshair) shift by the number of bars added.
    fn apply_older(&mut self, o: Older) {
        let added = prepend_older(&mut self.candles, o.candles);
        if added == 0 {
            self.older = OlderState::Done;
            return;
        }
        self.older = OlderState::Idle;
        self.cursor = self.cursor.map(|c| c + added);
        if let Some(l) = &mut self.layout {
            l.start += added;
        }
        self.dirty = true;
    }

    fn load_default(&mut self, cx: &mut Cx) {
        self.start(cx, Target::Symbol("NIFTY".into()));
    }

    fn reload(&mut self, cx: &mut Cx) {
        match self.inst.clone() {
            Some(i) => self.start(cx, Target::Inst(Box::new(i))),
            None => self.load_default(cx),
        }
    }

    fn set_interval(&mut self, i: usize, cx: &mut Cx) {
        if i == self.interval && !matches!(self.state, Load::Error(_)) {
            return;
        }
        self.interval = i;
        self.reload(cx);
    }

    fn step_interval(&mut self, d: isize, cx: &mut Cx) {
        let n = INTERVALS.len() as isize;
        let i = (self.interval as isize + d).rem_euclid(n) as usize;
        self.set_interval(i, cx);
    }

    fn max_offset(&self) -> usize {
        self.candles.len().saturating_sub(self.vis)
    }

    fn pan(&mut self, d: isize) {
        self.offset = (self.offset as isize + d).clamp(0, self.max_offset() as isize) as usize;
    }

    fn zoom(&mut self, d: isize) {
        self.level = (self.level as isize + d).clamp(0, ZOOM.len() as isize - 1) as usize;
    }

    fn fit(&mut self) {
        let n = self.candles.len().max(1);
        self.level = (0..ZOOM.len()).rev().find(|&l| n * ZOOM[l].0 as usize <= self.plot_w).unwrap_or(0);
        self.offset = 0;
    }

    fn last_visible(&self) -> usize {
        self.candles.len().saturating_sub(self.offset + 1)
    }

    fn ensure_visible(&mut self, idx: usize) {
        let n = self.candles.len();
        let end = n.saturating_sub(self.offset);
        let start = end.saturating_sub(self.vis);
        if idx < start {
            self.offset = n.saturating_sub(idx + self.vis);
        } else if idx >= end {
            self.offset = n.saturating_sub(idx + 1);
        }
        self.offset = self.offset.min(self.max_offset());
    }

    fn move_cursor(&mut self, d: isize) {
        let n = self.candles.len();
        if n == 0 {
            return;
        }
        let cur = match self.cursor {
            Some(c) => (c as isize + d).clamp(0, n as isize - 1) as usize,
            None => self.last_visible(),
        };
        self.cursor = Some(cur);
        self.cursor_price = None;
        self.ensure_visible(cur);
    }

    fn mod_ok(key: &KeyEvent) -> bool {
        !key.modifiers.contains(KeyModifiers::CONTROL) && !key.modifiers.contains(KeyModifiers::ALT)
    }

    /// Index of the bar under a terminal column.
    fn bar_at(&self, col: u16) -> Option<usize> {
        let l = self.layout.as_ref()?;
        if l.cnt == 0 || col < l.plot.x {
            return None;
        }
        let rel = (col - l.plot.x) as usize;
        let slot = l.geo.slot.max(1) as usize;
        let k = rel.saturating_sub(l.geo.x0 as usize) / slot;
        Some(l.start + k.min(l.cnt - 1))
    }

    fn handle_key(&mut self, key: KeyEvent, cx: &mut Cx) -> bool {
        let shift = key.modifiers.contains(KeyModifiers::SHIFT);
        let page = (self.vis as isize * 4 / 5).max(1);
        match key.code {
            KeyCode::Left if shift => self.pan(10),
            KeyCode::Right if shift => self.pan(-10),
            KeyCode::Left => self.move_cursor(-1),
            KeyCode::Right => self.move_cursor(1),
            KeyCode::PageUp => self.pan(page),
            KeyCode::PageDown => self.pan(-page),
            KeyCode::Home => {
                if !self.candles.is_empty() {
                    self.cursor = Some(0);
                    self.cursor_price = None;
                    self.offset = self.max_offset();
                }
            }
            KeyCode::End => {
                self.cursor = None;
                self.cursor_price = None;
                self.offset = 0;
            }
            KeyCode::Esc => {
                if self.cursor.is_none() {
                    return false;
                }
                self.cursor = None;
                self.cursor_price = None;
            }
            KeyCode::Char('+') | KeyCode::Char('=') => self.zoom(1),
            KeyCode::Char('-') | KeyCode::Char('_') => self.zoom(-1),
            KeyCode::Char('f') => self.fit(),
            KeyCode::Char(',') | KeyCode::Char('<') | KeyCode::Char('I') => self.step_interval(-1, cx),
            KeyCode::Char('.') | KeyCode::Char('>') | KeyCode::Char('i') => self.step_interval(1, cx),
            KeyCode::Char('m') => self.show_sma = !self.show_sma,
            KeyCode::Char('e') => self.show_ema = !self.show_ema,
            KeyCode::Char('g') => self.show_bb = !self.show_bb,
            KeyCode::Char('w') => self.show_vwap = !self.show_vwap,
            KeyCode::Char('r') => self.show_rsi = !self.show_rsi,
            KeyCode::Char('M') => self.show_macd = !self.show_macd,
            KeyCode::Char('v') => self.show_vol = !self.show_vol,
            KeyCode::Char('R') => self.reload(cx),
            _ => return false,
        }
        true
    }

    fn handle_mouse(&mut self, m: MouseEvent, _area: Rect, cx: &mut Cx) -> bool {
        let Some(l) = self.layout.clone() else { return false };
        match m.kind {
            MouseEventKind::ScrollUp => {
                if m.modifiers.contains(KeyModifiers::SHIFT) {
                    self.pan(5)
                } else {
                    self.zoom(1)
                }
            }
            MouseEventKind::ScrollDown => {
                if m.modifiers.contains(KeyModifiers::SHIFT) {
                    self.pan(-5)
                } else {
                    self.zoom(-1)
                }
            }
            MouseEventKind::ScrollLeft => self.pan(5),
            MouseEventKind::ScrollRight => self.pan(-5),
            MouseEventKind::Down(MouseButton::Left) | MouseEventKind::Drag(MouseButton::Left) => {
                if m.row == l.bar_row {
                    if let Some((_, i)) = l.chips.iter().find(|(r, _)| m.column >= r.x && m.column < r.x + r.width) {
                        let i = *i;
                        self.set_interval(i, cx);
                        return true;
                    }
                    return false;
                }
                let in_plot = m.column >= l.plot.x && m.column < l.plot.x + l.plot.width && m.row >= l.plot.y && m.row < l.plot.y + l.plot.height;
                if !in_plot {
                    return false;
                }
                if let Some(i) = self.bar_at(m.column) {
                    self.cursor = Some(i);
                    self.cursor_price =
                        if m.row >= l.price.y && m.row < l.price.y + l.price.height { Some(l.scale.price_at_row(m.row - l.price.y)) } else { None };
                }
            }
            _ => return false,
        }
        true
    }
}

impl Default for ChartView {
    fn default() -> Self {
        Self::new()
    }
}

/* ------------------------------------------------------------------ data */

fn fetch(app: &mut App, inst: &Instrument, interval: usize) -> Result<Vec<Candle>> {
    let iv = &INTERVALS[interval.min(INTERVALS.len() - 1)];
    let spec = spec_of(iv.label).ok_or_else(|| Error::usage(format!("Unknown interval '{}'", iv.label)))?;
    let to = util::now_ms();
    let from = to - iv.days * DAY_MS;
    let step = spec.window_days * DAY_MS;
    let mut out: Vec<Candle> = vec![];
    let mut end = to;
    while end > from {
        let start = (end - step).max(from);
        let body = json!({"candleType": spec.candle_type, "dataDuration": spec.duration, "startTime": (start / 1000).to_string(),
            "endTime": (end / 1000).to_string(), "exchange": inst.exchange_name, "token": inst.token.to_string()});
        let d = app.api().post("v1/screeners/chartData", &body)?;
        let chunk = parse_candles(&d);
        let empty = chunk.is_empty();
        out.extend(chunk);
        if empty && end != to {
            break;
        }
        end = start;
    }
    out.sort_by_key(|c| c.time);
    out.dedup_by_key(|c| c.time);
    out.retain(|c| c.time >= from - DAY_MS && c.time <= to + DAY_MS);
    if let Some(k) = spec.agg {
        out = aggregate(&out, k);
    }
    Ok(out)
}

/// One window of candles ending just before `oldest` (UTC ms). Weekly/monthly are aggregated from daily.
fn fetch_before(app: &mut App, inst: &Instrument, interval: usize, oldest: i64) -> Result<Vec<Candle>> {
    let iv = &INTERVALS[interval.min(INTERVALS.len() - 1)];
    let spec = spec_of(iv.label).ok_or_else(|| Error::usage(format!("Unknown interval '{}'", iv.label)))?;
    let end = oldest - 1;
    let start = end - spec.window_days * DAY_MS;
    let body = json!({"candleType": spec.candle_type, "dataDuration": spec.duration, "startTime": (start / 1000).to_string(),
        "endTime": (end / 1000).to_string(), "exchange": inst.exchange_name, "token": inst.token.to_string()});
    let d = app.api().post("v1/screeners/chartData", &body)?;
    let mut out = parse_candles(&d);
    out.sort_by_key(|c| c.time);
    out.dedup_by_key(|c| c.time);
    out.retain(|c| c.time <= end);
    if let Some(k) = spec.agg {
        out = aggregate(&out, k);
    }
    Ok(out)
}

/* ------------------------------------------------------------------ view */

impl View for ChartView {
    fn id(&self) -> &'static str {
        "chart"
    }

    fn on_show(&mut self, cx: &mut Cx) {
        if self.inst.is_none() && matches!(self.state, Load::Idle) {
            self.load_default(cx);
        }
    }

    fn on_session(&mut self, cx: &mut Cx) {
        self.reload(cx);
    }

    fn focus(&mut self, inst: Instrument, cx: &mut Cx) {
        self.start(cx, Target::Inst(Box::new(inst)));
    }

    fn selected(&self) -> Option<Instrument> {
        self.inst.clone()
    }

    fn on_job(&mut self, done: JobDone, cx: &mut Cx) {
        if let Some(seq) = done.tag.strip_prefix("older:").and_then(|s| s.parse::<u64>().ok()) {
            if seq != self.seq || !matches!(self.state, Load::Ready) {
                return;
            }
            match done.take::<Older>() {
                Ok(o) => self.apply_older(o),
                Err(_) => self.older = OlderState::Failed,
            }
            return;
        }
        let seq: u64 = done.tag.strip_prefix("load:").and_then(|s| s.parse().ok()).unwrap_or(0);
        if seq != self.seq {
            return;
        }
        match done.take::<Loaded>() {
            Ok(l) => {
                self.set_inst(l.inst, cx);
                self.candles = l.candles;
                self.dirty = true;
                self.state = Load::Ready;
                self.offset = 0;
            }
            Err(e) => {
                let mut m = e.to_string();
                if let Some(h) = e.hint() {
                    m.push_str(" · ");
                    m.push_str(&h);
                }
                self.state = Load::Error(m);
            }
        }
    }

    fn on_tick(&mut self, exchange: u8, token: u32, cx: &mut Cx) {
        let Some(inst) = &self.inst else { return };
        if inst.exchange != exchange || inst.token as u32 != token || !matches!(self.state, Load::Ready) {
            return;
        }
        let aligned = scale::session_aligned(&inst.exchange_name);
        let Some(t) = cx.tick(exchange, token as u64) else { return };
        let Some(ltp) = t.ltp else { return };
        let when = if t.time > 0 { t.time } else { util::now_ms() };
        let kind = self.kind();
        if scale::apply_tick(&mut self.candles, kind, aligned, ltp, when) {
            self.dirty = true;
        }
    }

    fn on_second(&mut self, cx: &mut Cx) {
        self.maybe_older(cx);
    }

    fn on_key(&mut self, key: KeyEvent, cx: &mut Cx) -> bool {
        if !Self::mod_ok(&key) {
            return false;
        }
        let used = self.handle_key(key, cx);
        self.maybe_older(cx);
        used
    }

    fn on_mouse(&mut self, m: MouseEvent, area: Rect, cx: &mut Cx) -> bool {
        let used = self.handle_mouse(m, area, cx);
        self.maybe_older(cx);
        used
    }

    fn hints(&self) -> Vec<(&'static str, &'static str)> {
        vec![
            ("←/→", "crosshair"),
            ("⇧←/→ PgUp/Dn", "pan"),
            ("+/-", "zoom"),
            (", .", "interval"),
            ("m e g w", "SMA EMA Bands VWAP"),
            ("r M v", "RSI MACD Volume"),
            ("f", "fit"),
            ("Esc", "clear"),
        ]
    }

    fn render(&mut self, f: &mut Frame, area: Rect, cx: &Cx) {
        let t = &cx.theme;
        let title = if self.sym.is_empty() { "Chart".to_string() } else { format!("Chart · {}", self.sym) };
        let iv = &INTERVALS[self.interval.min(INTERVALS.len() - 1)];
        let note = match self.state {
            Load::Ready => {
                let more = match self.older {
                    OlderState::Loading => " · loading older…",
                    OlderState::Done => " · start of history",
                    _ => "",
                };
                format!("{} · {} bars{more}", iv.label, self.candles.len())
            }
            Load::Loading => "loading".to_string(),
            _ => iv.label.to_string(),
        };
        let block = widgets::panel_note(t, &title, note, true);
        let inner = block.inner(area);
        f.render_widget(block, area);
        self.layout = None;
        if inner.width < 40 || inner.height < 9 {
            widgets::empty(f, inner, t, "Enlarge the terminal to see the chart");
            return;
        }
        let head = Rect { height: 1, ..inner };
        let bar = Rect { y: inner.y + 1, height: 1, ..inner };
        let legend = Rect { y: inner.y + 2, height: 1, ..inner };
        let body = Rect { y: inner.y + 3, height: inner.height - 3, ..inner };

        let chips = self.render_interval_bar(f, bar, cx);
        match &self.state {
            Load::Idle => {
                widgets::empty(f, body, t, "No symbol yet · press / to search, or sign in to load NIFTY");
                return;
            }
            Load::Loading => {
                widgets::loading(f, body, cx, &format!("Loading {} {} candles", if self.sym.is_empty() { "NIFTY" } else { &self.sym }, iv.label));
                return;
            }
            Load::Error(m) => {
                widgets::empty(f, body, t, &format!("Could not load candles · {m}"));
                if body.height > 2 {
                    let r = Rect { y: body.y + body.height / 2 + 1, height: 1, ..body };
                    f.render_widget(Paragraph::new(Span::styled("Press R to retry", t.muted())).alignment(Alignment::Center), r);
                }
                return;
            }
            Load::Ready if self.candles.is_empty() => {
                widgets::empty(f, body, t, &format!("No {} candles for this symbol (holiday, or before listing). Try another interval with , or .", iv.label));
                return;
            }
            Load::Ready => {}
        }
        self.draw_chart(f, head, legend, body, chips, cx);
    }
}

/* ------------------------------------------------------------------ drawing */

fn cell_empty(buf: &Buffer, x: u16, y: u16) -> bool {
    buf.cell((x, y)).map(|c| matches!(c.symbol(), " " | "┄" | "┈")).unwrap_or(false)
}

fn set(buf: &mut Buffer, x: u16, y: u16, sym: &str, st: Style) {
    if let Some(c) = buf.cell_mut((x, y)) {
        c.set_symbol(sym).set_style(st);
    }
}

fn text(buf: &mut Buffer, x: u16, y: u16, max_x: u16, s: &str, st: Style) {
    for (cx, ch) in (x..max_x).zip(s.chars()) {
        let mut b = [0u8; 4];
        set(buf, cx, y, ch.encode_utf8(&mut b), st);
    }
}

fn finite(v: &[f64], i: usize) -> Option<f64> {
    v.get(i).copied().filter(|x| x.is_finite())
}

struct Sub {
    sep_y: u16,
    area: Rect,
    kind: u8,
}

impl ChartView {
    fn render_interval_bar(&mut self, f: &mut Frame, bar: Rect, cx: &Cx) -> Vec<(Rect, usize)> {
        let t = &cx.theme;
        let mut spans = vec![];
        let mut chips = vec![];
        let mut x = bar.x;
        for (i, iv) in INTERVALS.iter().enumerate() {
            let label = format!(" {} ", iv.label);
            let w = label.chars().count() as u16;
            if x + w > bar.x + bar.width {
                break;
            }
            chips.push((Rect { x, y: bar.y, width: w, height: 1 }, i));
            let st = if i == self.interval { Style::new().fg(t.on_accent).bg(t.accent).add_modifier(Modifier::BOLD) } else { Style::new().fg(t.muted) };
            spans.push(Span::styled(label, st));
            x += w;
        }
        f.render_widget(Paragraph::new(Line::from(spans)), bar);
        let (txt, st) = match cx.feed_state {
            FeedState::Live => ("● live", t.up()),
            FeedState::Connecting => ("◌ connecting", Style::new().fg(t.warn)),
            FeedState::Down => ("○ feed down", Style::new().fg(t.warn)),
            FeedState::Off => ("○ no feed", t.muted()),
        };
        if bar.width > x - bar.x + 14 {
            f.render_widget(Paragraph::new(Span::styled(txt, st)).alignment(Alignment::Right), bar);
        }
        chips
    }

    fn header_line(&self, cx: &Cx, idx: usize) -> Line<'static> {
        let t = &cx.theme;
        let iv = &INTERVALS[self.interval.min(INTERVALS.len() - 1)];
        let tick = self.inst.as_ref().and_then(|i| cx.tick_of(i));
        let last_close = self.candles.last().map(|c| c.close).unwrap_or(0.0);
        let ltp = tick.and_then(|x| x.ltp).unwrap_or(last_close);
        let prev = tick.and_then(|x| x.prev_close).filter(|p| *p > 0.0).or_else(|| prev_close(&self.candles, self.kind()));
        let mut v = vec![
            Span::styled(self.sym.clone(), t.bold()),
            Span::styled(format!(" {} · {}  ", self.exch, iv.label), t.muted()),
            Span::styled(widgets::price(ltp, self.tick), Style::new().fg(t.fg).add_modifier(Modifier::BOLD)),
            Span::raw(" "),
        ];
        if let Some(p) = prev {
            let ch = ltp - p;
            v.push(widgets::change_span(t, ch, ch / p * 100.0));
        }
        if let Some(c) = self.candles.get(idx) {
            let col = if c.close >= c.open { t.up } else { t.down };
            v.push(Span::styled("   │ ", t.faint()));
            v.push(Span::styled(scale::full_label(self.kind(), c.time), t.muted()));
            for (k, val) in [("O", c.open), ("H", c.high), ("L", c.low), ("C", c.close)] {
                v.push(Span::styled(format!("  {k} "), t.muted()));
                v.push(Span::styled(widgets::price(val, self.tick), Style::new().fg(if k == "C" { col } else { t.fg })));
            }
            v.push(Span::styled("  V ", t.muted()));
            v.push(Span::styled(widgets::compact(c.volume), t.base()));
        }
        Line::from(v)
    }

    fn legend_line(&self, cx: &Cx, idx: usize) -> Line<'static> {
        let t = &cx.theme;
        let mut v: Vec<Span<'static>> = vec![];
        let tick = self.tick;
        let mut add = |label: &str, val: Option<f64>, color: Color, dp2: bool| {
            let s = match val {
                Some(x) if dp2 => format!("{x:.2}"),
                Some(x) => widgets::price(x, tick),
                None => "-".into(),
            };
            v.push(Span::styled(format!("{label} "), Style::new().fg(color)));
            v.push(Span::styled(format!("{s}  "), t.base()));
        };
        let i = &self.ind;
        if self.show_sma {
            add("SMA20", finite(&i.sma, idx), t.series[0], false);
        }
        if self.show_ema {
            add("EMA50", finite(&i.ema, idx), t.series[1], false);
        }
        if self.show_bb {
            add("BB20,2", finite(&i.bb_mid, idx), t.series[2], false);
            add("up", finite(&i.bb_up, idx), t.series[2], false);
            add("lo", finite(&i.bb_lo, idx), t.series[2], false);
        }
        if self.show_vwap {
            add("VWAP", finite(&i.vwap, idx), t.series[3], false);
        }
        if self.show_rsi {
            add("RSI14", finite(&i.rsi, idx), t.series[4], true);
        }
        if self.show_macd {
            add("MACD", finite(&i.macd, idx), t.series[0], true);
            add("sig", finite(&i.signal, idx), t.series[1], true);
        }
        if v.is_empty() {
            v.push(Span::styled("No indicators · m SMA  e EMA  g Bands  w VWAP  r RSI  M MACD  v Volume", t.muted()));
        }
        Line::from(v)
    }

    fn draw_chart(&mut self, f: &mut Frame, head: Rect, legend: Rect, body: Rect, chips: Vec<(Rect, usize)>, cx: &Cx) {
        let t = &cx.theme;
        if self.dirty {
            self.ind = Ind::compute(&self.candles);
            self.dirty = false;
        }
        let n = self.candles.len();
        let kind = self.kind();

        // pane heights
        let avail = body.height.saturating_sub(1);
        // Indices carry no volume: drop the pane instead of drawing an empty one.
        let (mut vol, mut rsi, mut macd) = (self.show_vol && self.candles.iter().any(|c| c.volume > 0.0), self.show_rsi, self.show_macd);
        let (vh, oh, ph) = loop {
            let vh = if vol { (avail * 12 / 100).clamp(3, 6) } else { 0 };
            let oh = (avail * 18 / 100).clamp(4, 8);
            let used = if vol { 1 + vh } else { 0 } + if rsi { 1 + oh } else { 0 } + if macd { 1 + oh } else { 0 };
            let ph = avail.saturating_sub(used);
            if (ph >= 8 && ph * 100 >= avail * 38) || !(vol || rsi || macd) {
                break (vh, oh, ph.max(1));
            }
            if macd {
                macd = false;
            } else if rsi {
                rsi = false;
            } else {
                vol = false;
            }
        };

        // horizontal geometry
        let (slot, bodyw) = ZOOM[self.level.min(ZOOM.len() - 1)];
        let max_hi = self.candles.iter().map(|c| c.high).fold(0.0f64, f64::max);
        let axis_w = (widgets::price(max_hi, self.tick).chars().count() as u16 + 2).clamp(8, 14);
        let plot_w = body.width.saturating_sub(axis_w).max(8);
        self.plot_w = plot_w as usize;
        self.vis = (plot_w / slot).max(1) as usize;
        self.offset = self.offset.min(self.max_offset());
        let end = n - self.offset;
        let start = end.saturating_sub(self.vis);
        let cnt = end - start;
        let x0 = if cnt == self.vis { plot_w - cnt as u16 * slot } else { 0 };
        let geo = Geom { x0, slot, body: bodyw };
        let bars = &self.candles[start..end];
        let win = |v: &[f64]| -> Vec<f64> { v.get(start..end).map(|s| s.to_vec()).unwrap_or_default() };

        // price scale over the window
        let mut lo = bars.iter().map(|c| c.low).fold(f64::INFINITY, f64::min);
        let mut hi = bars.iter().map(|c| c.high).fold(f64::NEG_INFINITY, f64::max);
        if self.show_bb {
            for x in win(&self.ind.bb_up).into_iter().chain(win(&self.ind.bb_lo)).filter(|x| x.is_finite()) {
                lo = lo.min(x);
                hi = hi.max(x);
            }
        }
        let pad = (hi - lo) * 0.04;
        let scale = Scale::new(lo - pad, hi + pad, ph);
        let ticks = scale::nice_ticks(scale.lo, scale.hi, (ph / 4).clamp(2, 8) as usize);
        let dp = scale::step_dp(scale::tick_step(&ticks));
        let grid: Vec<u16> = ticks.iter().filter_map(|v| scale.row_of(*v)).collect();

        // areas
        let px = body.x;
        let price_area = Rect { x: px, y: body.y, width: plot_w, height: ph };
        let mut y = body.y + ph;
        let mut subs: Vec<Sub> = vec![];
        for (on, kind_id, h) in [(vol, 0u8, vh), (rsi, 1, oh), (macd, 2, oh)] {
            if on {
                subs.push(Sub { sep_y: y, area: Rect { x: px, y: y + 1, width: plot_w, height: h }, kind: kind_id });
                y += 1 + h;
            }
        }
        let time_y = y.min(body.y + body.height - 1);
        let plot_all = Rect { x: px, y: body.y, width: plot_w, height: time_y - body.y };
        let axis_x = px + plot_w;

        let cur_idx = self.cursor.filter(|i| *i < n);
        let info_idx = cur_idx.unwrap_or(n - 1);
        let cur_k = cur_idx.filter(|i| *i >= start && *i < end).map(|i| i - start);

        // header + legend
        f.render_widget(Paragraph::new(self.header_line(cx, info_idx)), head);
        f.render_widget(Paragraph::new(self.legend_line(cx, info_idx)), legend);

        // price pane
        let last = self.inst.as_ref().and_then(|i| cx.ltp(i)).or_else(|| self.candles.last().map(|c| c.close));
        let mut lines: Vec<(Vec<f64>, Color)> = vec![];
        if self.show_bb {
            lines.push((win(&self.ind.bb_up), t.series[2]));
            lines.push((win(&self.ind.bb_lo), t.series[2]));
            lines.push((win(&self.ind.bb_mid), t.series[2]));
        }
        if self.show_sma {
            lines.push((win(&self.ind.sma), t.series[0]));
        }
        if self.show_ema {
            lines.push((win(&self.ind.ema), t.series[1]));
        }
        if self.show_vwap && kind.intraday() {
            lines.push((win(&self.ind.vwap), t.series[3]));
        }
        let line_refs: Vec<(&[f64], Color)> = lines.iter().map(|(v, c)| (v.as_slice(), *c)).collect();
        f.render_widget(PricePane { t, bars, geo, scale, grid: &grid, lines: line_refs, last }, price_area);

        // sub panes
        let hist_w = win(&self.ind.hist);
        let macd_w = win(&self.ind.macd);
        let sig_w = win(&self.ind.signal);
        let rsi_w = win(&self.ind.rsi);
        let vmax = bars.iter().map(|c| c.volume).fold(0.0f64, f64::max);
        for s in &subs {
            match s.kind {
                0 => f.render_widget(VolumePane { t, bars, geo, max: vmax }, s.area),
                1 => f.render_widget(RsiPane { t, geo, vals: &rsi_w }, s.area),
                _ => f.render_widget(MacdPane { t, geo, line: &macd_w, signal: &sig_w, hist: &hist_w }, s.area),
            }
        }

        // chrome drawn straight into the buffer
        let right = body.x + body.width;
        let muted = Style::new().fg(t.muted);
        let buf = f.buffer_mut();
        for v in &ticks {
            if let Some(r) = scale.row_of(*v) {
                let s = format!(" {}", crate::out::money(*v, dp));
                text(buf, axis_x, price_area.y + r, right, &s, muted);
            }
        }
        if let Some(p) = last
            && let Some(r) = scale.row_of(p)
        {
            let up = bars.last().map(|c| c.close >= c.open).unwrap_or(true);
            let st = Style::new().fg(t.bg).bg(if up { t.up } else { t.down }).add_modifier(Modifier::BOLD);
            let s = format!(" {:<w$}", widgets::price(p, self.tick), w = axis_w.saturating_sub(1) as usize);
            text(buf, axis_x, price_area.y + r, right, &s, st);
        }
        for s in &subs {
            for x in body.x..right {
                set(buf, x, s.sep_y, "─", Style::new().fg(t.grid));
            }
            let at = |v: &[f64]| finite(v, info_idx);
            let (name, val) = match s.kind {
                0 => ("Volume".to_string(), self.candles.get(info_idx).map(|c| widgets::compact(c.volume)).unwrap_or_default()),
                1 => ("RSI 14".to_string(), at(&self.ind.rsi).map(|v| format!("{v:.1}")).unwrap_or_default()),
                _ => {
                    let g = |v: &[f64]| at(v).map(|v| format!("{v:+.2}")).unwrap_or_else(|| "-".into());
                    ("MACD 12 26 9".to_string(), format!("{}  signal {}  hist {}", g(&self.ind.macd), g(&self.ind.signal), g(&self.ind.hist)))
                }
            };
            text(buf, body.x + 1, s.sep_y, right, &format!(" {name} "), Style::new().fg(t.fg));
            let nx = body.x + 3 + name.chars().count() as u16;
            text(buf, nx, s.sep_y, right, &val, muted);
            let lab = |buf: &mut Buffer, row: u16, s_: String| text(buf, axis_x, s.area.y + row, right, &format!(" {s_}"), muted);
            match s.kind {
                0 => lab(buf, 0, widgets::compact(vmax)),
                1 => {
                    let sc = RsiPane::scale(s.area.height);
                    for lvl in [70.0, 30.0] {
                        if let Some(r) = sc.row_of(lvl) {
                            lab(buf, r, format!("{lvl:.0}"));
                        }
                    }
                }
                _ => {
                    let sc = MacdPane::scale(&macd_w, &sig_w, &hist_w, s.area.height);
                    lab(buf, 0, format!("{:.2}", sc.hi));
                    lab(buf, s.area.height.saturating_sub(1), format!("{:.2}", sc.lo));
                    if let Some(r) = sc.row_of(0.0) {
                        lab(buf, r, "0".into());
                    }
                }
            }
        }
        // time axis (skipping labels that would sit under the crosshair's time tag)
        let tag_span = cur_k.map(|k| {
            let c = &bars[k];
            let w = scale::axis_label(kind, c.time, kind.intraday()).chars().count() as u16 + 2;
            let lx = (geo.center(k).saturating_sub(w / 2)).min(plot_w.saturating_sub(w));
            (lx.saturating_sub(2), lx + w + 2)
        });
        let mut next_free = 0u16;
        let mut prev_day: Option<i64> = None;
        for (k, c) in bars.iter().enumerate() {
            let day = scale::day_key(c.time);
            let new_day = prev_day != Some(day);
            let lbl = scale::axis_label(kind, c.time, new_day && kind.intraday());
            let w = lbl.chars().count() as u16;
            let lx = geo.center(k).saturating_sub(w / 2);
            let hidden = tag_span.map(|(a, b)| lx < b && lx + w > a).unwrap_or(false);
            if lx >= next_free && lx + w <= plot_w && !hidden {
                text(buf, px + lx, time_y, px + plot_w, &lbl, muted);
                next_free = lx + w + 3;
                prev_day = Some(day);
            }
        }

        // crosshair
        if let Some(k) = cur_k {
            let col = px + geo.center(k);
            let st = Style::new().fg(t.muted);
            let c = &bars[k];
            let rows: Vec<u16> = std::iter::once(price_area).chain(subs.iter().map(|s| s.area)).flat_map(|a| a.y..a.y + a.height).collect();
            for r in rows {
                if cell_empty(buf, col, r) {
                    set(buf, col, r, "│", st);
                }
            }
            let cp = self.cursor_price.unwrap_or(c.close);
            if let Some(r) = scale.row_of(cp) {
                let ry = price_area.y + r;
                for x in px..px + plot_w {
                    if cell_empty(buf, x, ry) {
                        set(buf, x, ry, "─", st);
                    }
                }
                let tag = Style::new().fg(t.on_accent).bg(t.accent).add_modifier(Modifier::BOLD);
                let s = format!(" {:<w$}", widgets::price(cp, self.tick), w = axis_w.saturating_sub(1) as usize);
                text(buf, axis_x, ry, right, &s, tag);
            }
            let lbl = format!(" {} ", scale::axis_label(kind, c.time, kind.intraday()));
            let w = lbl.chars().count() as u16;
            let lx = col.saturating_sub(w / 2).max(px).min((px + plot_w).saturating_sub(w));
            let clear_from = lx.saturating_sub(2).max(px);
            text(buf, clear_from, time_y, px + plot_w, &" ".repeat((lx + w + 2).saturating_sub(clear_from) as usize), Style::new());
            text(buf, lx, time_y, px + plot_w, &lbl, Style::new().fg(t.on_accent).bg(t.accent).add_modifier(Modifier::BOLD));

            // floating readout
            if price_area.height >= 8 && plot_w >= 50 {
                let gi = start + k;
                let prev = if gi > 0 { self.candles[gi - 1].close } else { c.open };
                let chg = if prev > 0.0 { (c.close - prev) / prev * 100.0 } else { 0.0 };
                let rows = [
                    (scale::full_label(kind, c.time), t.fg),
                    (format!("O {:>12}", widgets::price(c.open, self.tick)), t.fg),
                    (format!("H {:>12}", widgets::price(c.high, self.tick)), t.fg),
                    (format!("L {:>12}", widgets::price(c.low, self.tick)), t.fg),
                    (format!("C {:>12}  {}", widgets::price(c.close, self.tick), widgets::pct(chg)), if c.close >= c.open { t.up } else { t.down }),
                    (format!("V {:>12}", widgets::compact(c.volume)), t.fg),
                ];
                let bw = rows.iter().map(|(s, _)| s.chars().count()).max().unwrap_or(20) as u16 + 2;
                let left_half = (col - px) < plot_w / 2;
                let bx = if left_half { (px + plot_w).saturating_sub(bw + 1) } else { px + 1 };
                for (j, (s, color)) in rows.iter().enumerate() {
                    let yy = price_area.y + j as u16;
                    if yy >= price_area.y + price_area.height {
                        break;
                    }
                    let line = format!(" {:<w$} ", s, w = bw as usize - 2);
                    text(buf, bx, yy, px + plot_w, &line, Style::new().fg(*color).bg(t.surface2));
                }
            }
        }

        self.layout = Some(Layout { bar_row: head.y + 1, chips, plot: plot_all, price: price_area, scale, geo, start, cnt });
    }
}

/// Previous session's close: for intraday charts the last candle of the day before the latest candle.
fn prev_close(c: &[Candle], kind: Kind) -> Option<f64> {
    let last = c.last()?;
    if !kind.intraday() {
        return c.len().checked_sub(2).and_then(|i| c.get(i)).map(|x| x.close);
    }
    let d = scale::day_key(last.time);
    c.iter().rev().find(|x| scale::day_key(x.time) != d).map(|x| x.close)
}

/* ------------------------------------------------------------------ tests */

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::widgets::{snapshot, test_cx};

    fn series(n: usize, step_ms: i64) -> Vec<Candle> {
        let t0 = util::days_from_civil(2026, 6, 1) * DAY_MS - util::IST_OFFSET_MS + (9 * 60 + 15) * 60_000;
        let mut prev = 24_000.0;
        (0..n)
            .map(|i| {
                let x = i as f64;
                let close = 24_000.0 + x * 6.0 + (x / 9.0).sin() * 180.0 + (x / 3.1).sin() * 40.0;
                let open = prev;
                prev = close;
                let range = 25.0 + ((x / 5.0).sin().abs()) * 60.0;
                Candle {
                    time: t0 + i as i64 * step_ms,
                    open,
                    high: open.max(close) + range,
                    low: open.min(close) - range,
                    close,
                    volume: 1.0e5 + ((x / 4.0).sin().abs()) * 9.0e5,
                }
            })
            .collect()
    }

    fn view(interval: usize, n: usize) -> ChartView {
        let mut v = ChartView::new();
        v.interval = interval;
        v.sym = "NIFTY".into();
        v.exch = "NSE_INDICES".into();
        v.candles = series(n, if interval < 7 { 5 * 60_000 } else { DAY_MS });
        v.state = Load::Ready;
        v.dirty = true;
        v
    }

    fn snap(v: &mut ChartView, w: u16, h: u16) -> String {
        let cx = test_cx();
        let s = snapshot(w, h, |f| {
            let a = f.area();
            v.render(f, a, &cx)
        });
        if std::env::var("PF_SNAPSHOT").is_ok() {
            println!("--- {w}x{h}\n{s}");
        }
        s
    }

    #[test]
    fn snapshot_160x45_all_panes() {
        let mut v = view(7, 400);
        v.show_ema = true;
        v.show_bb = true;
        v.show_rsi = true;
        v.show_macd = true;
        v.cursor = Some(390);
        let s = snap(&mut v, 160, 45);
        for needle in ["Chart · NIFTY", "SMA20", "EMA50", "BB20,2", "RSI 14", "MACD 12 26 9", "Volume", "1D", "Jun", "O ", "H ", "L ", "C "] {
            assert!(s.contains(needle), "missing {needle}\n{s}");
        }
        assert!(s.contains('█') && s.contains('│'));
        assert!(s.contains("70"));
    }

    #[test]
    fn snapshot_120x32_intraday() {
        let mut v = view(2, 600);
        v.show_vwap = true;
        v.show_rsi = true;
        let s = snap(&mut v, 120, 32);
        for needle in ["5m", "VWAP", "RSI 14", ":", "Volume"] {
            assert!(s.contains(needle), "missing {needle}\n{s}");
        }
    }

    #[test]
    fn snapshot_80x24() {
        let mut v = view(7, 300);
        v.show_rsi = true;
        v.show_macd = true;
        v.cursor = Some(299);
        let s = snap(&mut v, 80, 24);
        assert!(s.contains("NIFTY") && s.contains("1D") && s.contains("SMA20"));
    }

    #[test]
    fn tiny_and_empty_states_do_not_panic() {
        for (w, h) in [(10, 5), (44, 11), (80, 24), (250, 70), (60, 14)] {
            let mut v = ChartView::new();
            snap(&mut v, w, h);
            v.state = Load::Loading;
            snap(&mut v, w, h);
            v.state = Load::Error("Not signed in · run pf login".into());
            let s = snap(&mut v, w, h);
            if w >= 80 {
                assert!(s.contains("retry"));
            }
            v.state = Load::Ready;
            snap(&mut v, w, h);
            let mut v = view(7, 3);
            v.cursor = Some(1);
            v.show_rsi = true;
            v.show_macd = true;
            snap(&mut v, w, h);
            let mut v = view(8, 1);
            snap(&mut v, w, h);
        }
    }

    #[test]
    fn keys_move_cursor_and_zoom() {
        let mut v = view(7, 200);
        let mut cx = test_cx();
        snap(&mut v, 120, 32);
        let k = |c: KeyCode| KeyEvent::new(c, KeyModifiers::NONE);
        assert!(v.on_key(k(KeyCode::Left), &mut cx));
        assert_eq!(v.cursor, Some(199));
        assert!(v.on_key(k(KeyCode::Left), &mut cx));
        assert_eq!(v.cursor, Some(198));
        assert!(v.on_key(k(KeyCode::Home), &mut cx));
        assert_eq!(v.cursor, Some(0));
        assert_eq!(v.offset, v.max_offset());
        assert!(v.on_key(k(KeyCode::Esc), &mut cx));
        assert!(!v.on_key(k(KeyCode::Esc), &mut cx));
        let l = v.level;
        v.on_key(k(KeyCode::Char('+')), &mut cx);
        assert_eq!(v.level, l + 1);
        v.on_key(k(KeyCode::Char('f')), &mut cx);
        assert_eq!(v.offset, 0);
        let sma = v.show_sma;
        v.on_key(k(KeyCode::Char('m')), &mut cx);
        assert_eq!(v.show_sma, !sma);
        assert!(!v.on_key(k(KeyCode::Char('b')), &mut cx), "b/s stay with the shell");
        assert!(!v.on_key(k(KeyCode::Char('s')), &mut cx));
    }

    #[test]
    fn mouse_click_sets_crosshair() {
        let mut v = view(7, 200);
        let mut cx = test_cx();
        snap(&mut v, 120, 32);
        let l = v.layout.clone().expect("layout");
        let m = MouseEvent { kind: MouseEventKind::Down(MouseButton::Left), column: l.plot.x + 20, row: l.price.y + 4, modifiers: KeyModifiers::NONE };
        assert!(v.on_mouse(m, Rect::new(0, 0, 120, 32), &mut cx));
        assert!(v.cursor.is_some() && v.cursor_price.is_some());
        let w = MouseEvent { kind: MouseEventKind::ScrollUp, column: 10, row: 10, modifiers: KeyModifiers::NONE };
        let before = v.level;
        v.on_mouse(w, Rect::new(0, 0, 120, 32), &mut cx);
        assert_eq!(v.level, before + 1);
    }

    #[test]
    fn prev_close_for_intraday_uses_previous_day() {
        let c = series(200, 5 * 60_000);
        let p = prev_close(&c, Kind::Intraday(5)).expect("prev");
        let d = scale::day_key(c.last().unwrap().time);
        assert!(c.iter().any(|x| x.close == p && scale::day_key(x.time) != d));
    }

    fn older_chunk(first: i64, n: usize, step: i64) -> Vec<Candle> {
        (1..=n as i64).rev().map(|k| Candle { time: first - k * step, open: 1.0, high: 2.0, low: 0.5, close: 1.5, volume: 1.0 }).collect()
    }

    fn done(tag: String, o: Older) -> JobDone {
        JobDone { owner: "chart", tag, result: Ok(Box::new(o)) }
    }

    #[test]
    fn prepend_anchors_viewport_and_dedupes() {
        let mut v = view(7, 100);
        let mut cx = test_cx();
        snap(&mut v, 120, 32);
        v.offset = v.max_offset();
        v.cursor = Some(3);
        let first = v.candles[0].time;
        let shown = v.candles[v.candles.len() - v.offset - v.vis].time;
        assert!(v.wants_older());
        // 30 new bars, plus 5 overlapping bars that already exist (must be dropped), unsorted and duplicated
        let mut chunk = older_chunk(first, 30, DAY_MS);
        chunk.extend(v.candles[..5].to_vec());
        chunk.push(chunk[0]);
        chunk.reverse();
        v.older = OlderState::Loading;
        let tag = format!("older:{}", v.seq);
        v.on_job(done(tag, Older { candles: chunk }), &mut cx);
        assert_eq!(v.candles.len(), 130);
        assert!(v.candles.windows(2).all(|w| w[0].time < w[1].time));
        // same candles stay on screen: offset (from the right) is unchanged, left-edge candle is identical
        assert_eq!(v.candles[v.candles.len() - v.offset - v.vis].time, shown);
        assert_eq!(v.cursor, Some(33), "crosshair follows its candle");
        assert_eq!(v.candles[33].time, first + 3 * DAY_MS);
        assert_eq!(v.older, OlderState::Idle);
    }

    #[test]
    fn empty_older_stops_asking() {
        let mut v = view(7, 100);
        let mut cx = test_cx();
        snap(&mut v, 120, 32);
        v.offset = v.max_offset();
        v.older = OlderState::Loading;
        let tag = format!("older:{}", v.seq);
        v.on_job(done(tag, Older { candles: vec![] }), &mut cx);
        assert_eq!(v.older, OlderState::Done);
        assert!(!v.wants_older());
        assert_eq!(v.candles.len(), 100);
        // a chunk with only already-known bars is also "no older data"
        let mut w = view(7, 100);
        w.older = OlderState::Loading;
        let known = w.candles[..10].to_vec();
        w.apply_older(Older { candles: known });
        assert_eq!(w.older, OlderState::Done);
        assert!(snap(&mut v, 120, 32).contains("start of history"));
    }

    #[test]
    fn only_one_fetch_and_only_near_left_edge() {
        let mut v = view(7, 300);
        snap(&mut v, 120, 32);
        assert!(!v.wants_older(), "latest bars at the right edge: far from the oldest");
        v.offset = v.max_offset();
        assert!(v.wants_older());
        v.older = OlderState::Loading;
        assert!(!v.wants_older(), "one in flight at a time");
        v.older = OlderState::Idle;
        v.offset = v.max_offset().saturating_sub(OLDER_MARGIN);
        assert!(v.wants_older());
        v.offset = v.max_offset().saturating_sub(OLDER_MARGIN + 1);
        assert!(!v.wants_older());
    }

    #[test]
    fn stale_older_results_are_discarded() {
        let mut v = view(7, 100);
        let mut cx = test_cx();
        snap(&mut v, 120, 32);
        let old_tag = format!("older:{}", v.seq);
        v.older = OlderState::Loading;
        // interval / symbol change bumps seq and resets the older state
        v.start(&mut cx, Target::Symbol("X".into()));
        assert_eq!(v.older, OlderState::Idle);
        v.state = Load::Ready;
        v.candles = series(50, DAY_MS);
        let first = v.candles[0].time;
        v.on_job(done(old_tag, Older { candles: older_chunk(first, 20, DAY_MS) }), &mut cx);
        assert_eq!(v.candles.len(), 50);
        assert_eq!(v.older, OlderState::Idle);
        // while the main load is pending, even a current-seq older result is ignored
        v.state = Load::Loading;
        let tag = format!("older:{}", v.seq);
        v.on_job(done(tag, Older { candles: older_chunk(first, 20, DAY_MS) }), &mut cx);
        assert_eq!(v.candles.len(), 50);
    }

    #[test]
    fn prepend_older_helper() {
        let mut c = series(5, DAY_MS);
        let t0 = c[0].time;
        assert_eq!(prepend_older(&mut c, older_chunk(t0, 3, DAY_MS)), 3);
        assert_eq!(c.len(), 8);
        assert_eq!(prepend_older(&mut c, vec![]), 0);
        let mut e: Vec<Candle> = vec![];
        assert_eq!(prepend_older(&mut e, older_chunk(t0, 2, DAY_MS)), 2);
    }
}
