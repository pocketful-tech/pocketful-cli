//! `ChartPane`: a self-contained chart that renders into any `Rect`, so a workspace can embed one or more.
//!
//! It owns an instrument, an interval, the candles, history loading (first window plus older windows as the
//! user scrolls left) and live updates of the last candle from ticks. The host view forwards its callbacks:
//!
//! ```ignore
//! // new():       chart: ChartPane::new("market", "main").titled("Chart"),
//! // focus():     self.chart.set_instrument(inst, cx);
//! // on_job():    if self.chart.owns(&done) { self.chart.on_job(done, cx); return; }
//! // on_tick():   self.chart.on_tick(exchange, token, cx);
//! // on_second(): self.chart.on_second(cx);
//! // render():    self.chart.render(f, rect, cx, focused);
//! // on_key():    if focused && self.chart.on_key(key, cx) { return true; }
//! // on_mouse():  if self.chart.on_mouse(m, cx) { return true; }
//! // hints():     self.chart.hints()
//! ```
//!
//! Job tags are `"<id>|load:<seq>"` and `"<id>|older:<seq>"`, so two panes in one view (different `id`s)
//! never see each other's results.

use super::indicators::Ind;
use super::panes::{Geom, MacdPane, PricePane, RsiPane, VolumePane};
use super::scale::{self, DEFAULT_INTERVAL, INTERVALS, Kind, Scale};
use crate::app::App;
use crate::cmd_market::{Candle, aggregate, parse_candles, spec_of};
use crate::error::{Error, Result};
use crate::feed::FeedMode;
use crate::instruments::Instrument;
use crate::tui::core::{Cx, FeedState, JobDone};
use crate::tui::widgets;
use crate::util::{self, DAY_MS};
use ratatui::Frame;
use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::{Alignment, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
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

/// An embeddable chart. See the module docs for how a host view drives it.
pub struct ChartPane {
    /// `id()` of the host view: job results come back to it.
    owner: &'static str,
    /// Names this pane among the host's panes (job tags carry it).
    id: &'static str,
    label: &'static str,
    /// Workspace mode: interval chips, indicator legend and the indicator / crosshair keys.
    full: bool,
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
    /// Outer rect of the last render (for the mouse).
    area: Rect,
    /// A press inside the pane: (last column, moved since press).
    drag: Option<(u16, bool)>,
}

#[allow(dead_code)] // the public surface is for host views
impl ChartPane {
    /// `owner` is the host view's `id()`; `id` tells this pane apart from the host's other panes (no `|`).
    pub fn new(owner: &'static str, id: &'static str) -> Self {
        ChartPane {
            owner,
            id,
            label: "",
            full: false,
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
            show_sma: false,
            show_ema: false,
            show_bb: false,
            show_vwap: false,
            show_rsi: false,
            show_macd: false,
            show_vol: true,
            layout: None,
            area: Rect::ZERO,
            drag: None,
        }
    }

    /// Text before the symbol in the title, e.g. "Chart" gives "Chart · NIFTY".
    pub fn titled(mut self, label: &'static str) -> Self {
        self.label = label;
        self
    }

    /// Workspace mode: interval chips, indicator legend, and the indicator, crosshair and paging keys.
    /// Off by default so the pane only takes keys a host list view can spare.
    pub fn full_controls(mut self) -> Self {
        self.full = true;
        self.show_sma = true;
        self
    }

    pub fn instrument(&self) -> Option<&Instrument> {
        self.inst.as_ref()
    }

    pub fn interval(&self) -> usize {
        self.interval.min(INTERVALS.len() - 1)
    }

    pub fn interval_label(&self) -> &'static str {
        INTERVALS[self.interval()].label
    }

    pub fn bars(&self) -> &[Candle] {
        &self.candles
    }

    pub fn is_ready(&self) -> bool {
        matches!(self.state, Load::Ready)
    }

    /// Rect used by the last `render` (`Rect::ZERO` before the first).
    pub fn area(&self) -> Rect {
        self.area
    }

    /// True when a finished job belongs to this pane (same owner view and pane id).
    pub fn owns(&self, done: &JobDone) -> bool {
        done.owner == self.owner && done.tag.strip_prefix(self.id).is_some_and(|r| r.starts_with('|'))
    }

    fn tag(&self, kind: &str) -> String {
        format!("{}|{kind}:{}", self.id, self.seq)
    }

    fn kind(&self) -> Kind {
        INTERVALS[self.interval()].kind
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
        match &target {
            Target::Inst(i) => self.set_inst((**i).clone(), cx),
            Target::Symbol(s) => {
                self.sym = s.clone();
                self.inst = None;
            }
        }
        let iv = self.interval;
        cx.jobs.spawn(self.owner, self.tag("load"), move |app| -> Result<Loaded> {
            app.session()?;
            let inst = match target {
                Target::Inst(i) => *i,
                Target::Symbol(s) => app.resolve(&s)?,
            };
            let candles = fetch(app, &inst, iv)?;
            Ok(Loaded { inst, candles })
        });
    }

    /// Show another instrument (reloads candles, subscribes to its ticks).
    pub fn set_instrument(&mut self, inst: Instrument, cx: &mut Cx) {
        self.start(cx, Target::Inst(Box::new(inst)));
    }

    /// Show a symbol by name; it is resolved on the worker.
    pub fn set_symbol(&mut self, symbol: &str, cx: &mut Cx) {
        self.start(cx, Target::Symbol(symbol.to_string()));
    }

    /// Load NIFTY when nothing was ever requested (call from the host's `on_show`).
    pub fn ensure_loaded(&mut self, cx: &mut Cx) {
        if self.inst.is_none() && matches!(self.state, Load::Idle) {
            self.start(cx, Target::Symbol("NIFTY".into()));
        }
    }

    /// Reload the current instrument (session changed, or retry after an error).
    pub fn reload(&mut self, cx: &mut Cx) {
        match self.inst.clone() {
            Some(i) => self.start(cx, Target::Inst(Box::new(i))),
            None if self.sym.is_empty() => self.start(cx, Target::Symbol("NIFTY".into())),
            None => {
                let s = self.sym.clone();
                self.start(cx, Target::Symbol(s))
            }
        }
    }

    /// Host callback for a new session (sign-in).
    pub fn on_session(&mut self, cx: &mut Cx) {
        self.reload(cx);
    }

    /// Change the interval by index into `INTERVALS` (1m 3m 5m 15m 30m 1h 4h 1D 1W 1M).
    pub fn set_interval(&mut self, i: usize, cx: &mut Cx) {
        let i = i.min(INTERVALS.len() - 1);
        if i == self.interval && !matches!(self.state, Load::Error(_)) {
            return;
        }
        self.interval = i;
        self.reload(cx);
    }

    /// Change the interval by label ("5m", "1D", ...). False when the label is unknown.
    pub fn set_interval_label(&mut self, label: &str, cx: &mut Cx) -> bool {
        match INTERVALS.iter().position(|iv| iv.label.eq_ignore_ascii_case(label)) {
            Some(i) => {
                self.set_interval(i, cx);
                true
            }
            None => false,
        }
    }

    fn step_interval(&mut self, d: isize, cx: &mut Cx) {
        let n = INTERVALS.len() as isize;
        let i = (self.interval() as isize + d).rem_euclid(n) as usize;
        self.set_interval(i, cx);
    }

    /// Test hook for host views: show `n` made-up daily candles for `sym` without a feed or a job.
    #[cfg(test)]
    pub(crate) fn fake(&mut self, sym: &str, n: usize) {
        let t0 = util::days_from_civil(2026, 6, 1) * DAY_MS - util::IST_OFFSET_MS + (9 * 60 + 15) * 60_000;
        let mut prev = 24_000.0;
        self.candles = (0..n)
            .map(|i| {
                let x = i as f64;
                let close = 24_000.0 + x * 6.0 + (x / 9.0).sin() * 180.0 + (x / 3.1).sin() * 40.0;
                let open = std::mem::replace(&mut prev, close);
                let range = 25.0 + (x / 5.0).sin().abs() * 60.0;
                Candle {
                    time: t0 + i as i64 * DAY_MS,
                    open,
                    high: open.max(close) + range,
                    low: open.min(close) - range,
                    close,
                    volume: 1.0e5 + (x / 4.0).sin().abs() * 9.0e5,
                }
            })
            .collect();
        self.sym = sym.into();
        self.exch = "NSE".into();
        self.interval = 7;
        self.state = Load::Ready;
        self.dirty = true;
    }

    pub fn toggle_volume(&mut self) {
        self.show_vol = !self.show_vol;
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
        cx.jobs.spawn(self.owner, self.tag("older"), move |app| -> Result<Older> {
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

    /// Host callback once a second: keeps asking for older history while the user sits at the left edge.
    pub fn on_second(&mut self, cx: &mut Cx) {
        self.maybe_older(cx);
    }

    /// A finished job. Returns false (and drops it) when it is not this pane's; check `owns` first when
    /// chaining several panes. Stale results (an older symbol or interval) are ignored.
    pub fn on_job(&mut self, done: JobDone, cx: &mut Cx) -> bool {
        if !self.owns(&done) {
            return false;
        }
        let rest = &done.tag[self.id.len() + 1..];
        if let Some(seq) = rest.strip_prefix("older:").and_then(|s| s.parse::<u64>().ok()) {
            if seq != self.seq || !matches!(self.state, Load::Ready) {
                return true;
            }
            match done.take::<Older>() {
                Ok(o) => self.apply_older(o),
                Err(_) => self.older = OlderState::Failed,
            }
            return true;
        }
        let seq: u64 = rest.strip_prefix("load:").and_then(|s| s.parse().ok()).unwrap_or(0);
        if seq != self.seq {
            return true;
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
        true
    }

    /// A merged tick is in `cx.ticks`: move the last candle. True when the pane changed.
    pub fn on_tick(&mut self, exchange: u8, token: u32, cx: &Cx) -> bool {
        let Some(inst) = &self.inst else { return false };
        if inst.exchange != exchange || inst.token as u32 != token || !matches!(self.state, Load::Ready) {
            return false;
        }
        let aligned = scale::session_aligned(&inst.exchange_name);
        let Some(t) = cx.tick(exchange, token as u64) else { return false };
        let Some(ltp) = t.ltp else { return false };
        let when = if t.time > 0 { t.time } else { util::now_ms() };
        let kind = self.kind();
        let changed = scale::apply_tick(&mut self.candles, kind, aligned, ltp, when);
        self.dirty |= changed;
        changed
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

    /// Keys: `i` `.` `>` next interval, `,` `<` `I` previous, `v` volume, `+` `-` zoom, `h` `l` scroll, Esc clears
    /// the crosshair. With `full_controls` also arrows (crosshair), Shift-arrows / PgUp / PgDn (pan), Home / End,
    /// `f` fit, `R` reload and `m e g w r M` for SMA, EMA, Bands, VWAP, RSI, MACD. True when the key was used.
    pub fn on_key(&mut self, key: KeyEvent, cx: &mut Cx) -> bool {
        if key.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) {
            return false;
        }
        let used = self.handle_key(key, cx);
        self.maybe_older(cx);
        used
    }

    fn handle_key(&mut self, key: KeyEvent, cx: &mut Cx) -> bool {
        let shift = key.modifiers.contains(KeyModifiers::SHIFT);
        let page = (self.vis as isize * 4 / 5).max(1);
        let step = (self.vis as isize / 5).max(1);
        match key.code {
            KeyCode::Esc => {
                if self.cursor.is_none() {
                    return false;
                }
                self.cursor = None;
                self.cursor_price = None;
            }
            KeyCode::Char('+') => self.zoom(1),
            KeyCode::Char('-') | KeyCode::Char('_') => self.zoom(-1),
            KeyCode::Char('h') => self.pan(step),
            KeyCode::Char('l') => self.pan(-step),
            KeyCode::Char(',') | KeyCode::Char('<') | KeyCode::Char('I') => self.step_interval(-1, cx),
            KeyCode::Char('.') | KeyCode::Char('>') | KeyCode::Char('i') => self.step_interval(1, cx),
            KeyCode::Char('v') => self.show_vol = !self.show_vol,
            _ if !self.full => return false,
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
            KeyCode::Char('f') => self.fit(),
            KeyCode::Char('m') => self.show_sma = !self.show_sma,
            KeyCode::Char('e') => self.show_ema = !self.show_ema,
            KeyCode::Char('g') => self.show_bb = !self.show_bb,
            KeyCode::Char('w') => self.show_vwap = !self.show_vwap,
            KeyCode::Char('r') => self.show_rsi = !self.show_rsi,
            KeyCode::Char('M') => self.show_macd = !self.show_macd,
            KeyCode::Char('R') => self.reload(cx),
            _ => return false,
        }
        true
    }

    /// Mouse: wheel zooms (Shift-wheel and horizontal wheel pan), drag scrolls, a click puts the crosshair
    /// on a bar, and a click on an interval chip switches interval. Events outside the last rendered rect are
    /// ignored, except the drag that started inside. Focusing the pane on click is the host's job.
    pub fn on_mouse(&mut self, m: MouseEvent, cx: &mut Cx) -> bool {
        let used = self.handle_mouse(m, cx);
        self.maybe_older(cx);
        used
    }

    fn handle_mouse(&mut self, m: MouseEvent, cx: &mut Cx) -> bool {
        let inside = self.area.contains((m.column, m.row).into());
        match m.kind {
            MouseEventKind::Drag(MouseButton::Left) => {
                let Some((last, _)) = self.drag else { return false };
                let slot = self.layout.as_ref().map(|l| l.geo.slot.max(1)).unwrap_or(1) as i32;
                let bars = (m.column as i32 - last as i32) / slot;
                if bars != 0 {
                    self.pan(bars as isize);
                    self.drag = Some(((last as i32 + bars * slot) as u16, true));
                }
                return true;
            }
            MouseEventKind::Up(MouseButton::Left) => {
                let Some((_, moved)) = self.drag.take() else { return false };
                if !moved {
                    self.click(m);
                }
                return true;
            }
            _ => {}
        }
        if !inside || self.layout.is_none() {
            return false;
        }
        match m.kind {
            MouseEventKind::ScrollUp if m.modifiers.contains(KeyModifiers::SHIFT) => self.pan(5),
            MouseEventKind::ScrollUp => self.zoom(1),
            MouseEventKind::ScrollDown if m.modifiers.contains(KeyModifiers::SHIFT) => self.pan(-5),
            MouseEventKind::ScrollDown => self.zoom(-1),
            MouseEventKind::ScrollLeft => self.pan(5),
            MouseEventKind::ScrollRight => self.pan(-5),
            MouseEventKind::Down(MouseButton::Left) => {
                if let Some(l) = &self.layout
                    && m.row == l.bar_row
                {
                    let hit = l.chips.iter().find(|(r, _)| m.column >= r.x && m.column < r.x + r.width).map(|(_, i)| *i);
                    if let Some(i) = hit {
                        self.set_interval(i, cx);
                        return true;
                    }
                    return false;
                }
                self.drag = Some((m.column, false));
            }
            _ => return false,
        }
        true
    }

    /// A click without a drag: crosshair on the bar (and price) under the pointer.
    fn click(&mut self, m: MouseEvent) {
        let Some(l) = self.layout.clone() else { return };
        let in_plot = m.column >= l.plot.x && m.column < l.plot.x + l.plot.width && m.row >= l.plot.y && m.row < l.plot.y + l.plot.height;
        if !in_plot {
            return;
        }
        if let Some(i) = self.bar_at(m.column) {
            self.cursor = Some(i);
            self.cursor_price = if m.row >= l.price.y && m.row < l.price.y + l.price.height { Some(l.scale.price_at_row(m.row - l.price.y)) } else { None };
        }
    }

    /// Status-bar hints for the keys this pane takes.
    pub fn hints(&self) -> Vec<(&'static str, &'static str)> {
        if self.full {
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
        } else {
            vec![("i , .", "interval"), ("v", "volume"), ("+/-", "zoom"), ("h/l", "scroll")]
        }
    }
}

impl Default for ChartPane {
    fn default() -> Self {
        Self::new("chart", "main")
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

/* ------------------------------------------------------------------ render */

impl ChartPane {
    /// Draw the pane (border, title, OHLC line, candles, axes) into `area`. `focused` highlights the border.
    /// Works down to about 40x12: labels and sub-panes drop out rather than overlap.
    pub fn render(&mut self, f: &mut Frame, area: Rect, cx: &Cx, focused: bool) {
        let t = &cx.theme;
        self.area = area;
        self.layout = None;
        if area.width < 4 || area.height < 3 {
            return;
        }
        let title = match (self.label.is_empty(), self.sym.is_empty()) {
            (true, true) => "Chart".to_string(),
            (true, false) => self.sym.clone(),
            (false, true) => self.label.to_string(),
            (false, false) => format!("{} · {}", self.label, self.sym),
        };
        let iv = &INTERVALS[self.interval()];
        let mut notes: Vec<String> = vec![];
        match self.state {
            Load::Ready => {
                let more = match self.older {
                    OlderState::Loading => " · loading older…",
                    OlderState::Done => " · start of history",
                    _ => "",
                };
                let base = format!("{} · {} bars{more}", iv.label, self.candles.len());
                notes.push(format!("{base} · +/- zoom · , . interval"));
                notes.push(base);
            }
            Load::Loading => notes.push("loading".to_string()),
            _ => {}
        }
        notes.push(iv.label.to_string());
        let room = (area.width as usize).saturating_sub(title.chars().count() + 8);
        let note = notes.iter().find(|n| n.chars().count() <= room).cloned().unwrap_or_default();
        let block = widgets::panel_note(t, &title, note, focused);
        let inner = block.inner(area);
        f.render_widget(block, area);
        if inner.width < 20 || inner.height < 5 {
            widgets::empty(f, inner, t, "Too small");
            return;
        }
        let rich = self.full && inner.height >= 12 && inner.width >= 40;
        let head = Rect { height: 1, ..inner };
        let skip = if rich { 3 } else { 1 };
        let body = Rect { y: inner.y + skip, height: inner.height - skip, ..inner };
        let (legend, chips) = if rich {
            let bar = Rect { y: inner.y + 1, height: 1, ..inner };
            (Some(Rect { y: inner.y + 2, height: 1, ..inner }), self.render_interval_bar(f, bar, cx))
        } else {
            (None, vec![])
        };
        match &self.state {
            Load::Idle => {
                let msg = if self.full { "No symbol yet · press / to search, or sign in to load NIFTY" } else { "No symbol yet" };
                widgets::empty(f, body, t, msg);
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
                    let retry = if self.full { "Press R to retry" } else { "Press i or . to retry" };
                    f.render_widget(Paragraph::new(Span::styled(retry, t.muted())).alignment(Alignment::Center), r);
                }
                return;
            }
            Load::Ready if self.candles.is_empty() => {
                widgets::empty(f, body, t, &format!("No {} candles for this symbol. Try another interval with , or .", iv.label));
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

impl ChartPane {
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

    /// The info line: price and change, then the OHLC / volume of the shown candle. Detail drops out to fit `width`.
    fn header_line(&self, cx: &Cx, idx: usize, width: u16, name: bool) -> Line<'static> {
        let t = &cx.theme;
        let iv = &INTERVALS[self.interval()];
        let tick = self.inst.as_ref().and_then(|i| cx.tick_of(i));
        let last_close = self.candles.last().map(|c| c.close).unwrap_or(0.0);
        let ltp = tick.and_then(|x| x.ltp).unwrap_or(last_close);
        let prev = tick.and_then(|x| x.prev_close).filter(|p| *p > 0.0).or_else(|| prev_close(&self.candles, self.kind()));
        let mut base: Vec<Span<'static>> = vec![];
        if name {
            base.push(Span::styled(self.sym.clone(), t.bold()));
            base.push(Span::styled(format!(" {} · {}  ", self.exch, iv.label), t.muted()));
        }
        base.push(Span::styled(widgets::price(ltp, self.tick), Style::new().fg(t.fg).add_modifier(Modifier::BOLD)));
        base.push(Span::raw(" "));
        if let Some(p) = prev {
            let ch = ltp - p;
            base.push(widgets::change_span(t, ch, ch / p * 100.0));
        }
        let Some(c) = self.candles.get(idx) else { return Line::from(base) };
        let col = if c.close >= c.open { t.up } else { t.down };
        // 3 = time + OHLC + volume, 2 = OHLC + volume, 1 = OHLC
        for level in [3u8, 2, 1] {
            let mut v = base.clone();
            v.push(Span::styled("   │ ", t.faint()));
            if level == 3 {
                v.push(Span::styled(scale::full_label(self.kind(), c.time), t.muted()));
            }
            for (k, val) in [("O", c.open), ("H", c.high), ("L", c.low), ("C", c.close)] {
                v.push(Span::styled(format!("  {k} "), t.muted()));
                v.push(Span::styled(widgets::price(val, self.tick), Style::new().fg(if k == "C" { col } else { t.fg })));
            }
            if level >= 2 {
                v.push(Span::styled("  V ", t.muted()));
                v.push(Span::styled(widgets::compact(c.volume), t.base()));
            }
            if Line::from(v.clone()).width() <= width as usize {
                return Line::from(v);
            }
        }
        Line::from(base)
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

    fn draw_chart(&mut self, f: &mut Frame, head: Rect, legend: Option<Rect>, body: Rect, chips: Vec<(Rect, usize)>, cx: &Cx) {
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
            // Big charts want a tall price pane; small ones settle for half the height.
            let enough = if avail >= 20 { ph >= 8 && ph * 100 >= avail * 38 } else { ph >= 4 && ph * 100 >= avail * 50 };
            if enough || !(vol || rsi || macd) {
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
        f.render_widget(Paragraph::new(self.header_line(cx, info_idx, head.width, legend.is_some())), head);
        if let Some(legend) = legend {
            f.render_widget(Paragraph::new(self.legend_line(cx, info_idx)), legend);
        }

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

        self.layout =
            Some(Layout { bar_row: if legend.is_some() { head.y + 1 } else { u16::MAX }, chips, plot: plot_all, price: price_area, scale, geo, start, cnt });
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
    use crate::feed::Tick;
    use crate::tui::widgets::{snapshot, test_cx};

    fn full() -> ChartPane {
        ChartPane::new("chart", "main").titled("Chart").full_controls()
    }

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

    fn view(interval: usize, n: usize) -> ChartPane {
        let mut v = full();
        v.interval = interval;
        v.sym = "NIFTY".into();
        v.exch = "NSE_INDICES".into();
        v.candles = series(n, if interval < 7 { 5 * 60_000 } else { DAY_MS });
        v.state = Load::Ready;
        v.dirty = true;
        v
    }

    fn snap(v: &mut ChartPane, w: u16, h: u16) -> String {
        let cx = test_cx();
        let s = snapshot(w, h, |f| {
            let a = f.area();
            v.render(f, a, &cx, true)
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
            let mut v = full();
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
        assert!(v.on_mouse(m, &mut cx));
        let up = MouseEvent { kind: MouseEventKind::Up(MouseButton::Left), ..m };
        assert!(v.on_mouse(up, &mut cx));
        assert!(v.cursor.is_some() && v.cursor_price.is_some());
        let w = MouseEvent { kind: MouseEventKind::ScrollUp, column: 10, row: 10, modifiers: KeyModifiers::NONE };
        let before = v.level;
        v.on_mouse(w, &mut cx);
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
        let tag = v.tag("older");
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
        let tag = v.tag("older");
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
        let old_tag = v.tag("older");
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
        let tag = v.tag("older");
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

    /* ---- embedded use ---- */

    fn instrument(token: u64, sym: &str) -> Instrument {
        Instrument {
            exchange: 1,
            exchange_name: "NSE".into(),
            token,
            trading_symbol: sym.into(),
            symbol: sym.into(),
            name: sym.into(),
            instrument_type: "EQ".into(),
            segment: None,
            expiry: None,
            strike: None,
            option_type: None,
            lot_size: 1,
            tick_size: 0.05,
            freeze_qty: None,
            underlying_token: None,
            is_index: false,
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

    fn embedded(id: &'static str, sym: &str, n: usize) -> ChartPane {
        let mut p = ChartPane::new("host", id).titled("Underlying");
        p.inst = Some(instrument(26000, sym));
        p.sym = sym.into();
        p.exch = "NSE".into();
        p.interval = 7;
        p.candles = series(n, DAY_MS);
        p.state = Load::Ready;
        p.dirty = true;
        p
    }

    fn loaded(owner: &'static str, tag: &str, inst: Instrument, n: usize) -> JobDone {
        JobDone { owner, tag: tag.into(), result: Ok(Box::new(Loaded { inst, candles: series(n, DAY_MS) })) }
    }

    fn embedded_snap(p: &mut ChartPane, w: u16, h: u16) -> String {
        let cx = test_cx();
        let s = snapshot(w, h, |f| {
            let a = f.area();
            p.render(f, a, &cx, true)
        });
        if std::env::var("PF_SNAPSHOT").is_ok() {
            println!("--- embedded {w}x{h}\n{s}");
        }
        assert!(s.lines().all(|l| l.chars().count() <= w as usize));
        s
    }

    #[test]
    fn embedded_renders_at_three_sizes() {
        for (w, h) in [(160, 45), (60, 20), (40, 12)] {
            let mut p = embedded("a", "RELIANCE", 300);
            let s = embedded_snap(&mut p, w, h);
            for needle in ["Underlying · RELIANCE", "1D", "26,0", "┈", "Volume"] {
                assert!(s.contains(needle), "{w}x{h} missing {needle}\n{s}");
            }
            assert!(s.contains('█') || s.contains('│'), "{w}x{h}\n{s}");
            assert!(!s.contains("Too small"));
            // OHLC needs about 80 columns; narrower panes keep price and change
            assert_eq!(
                s.contains("H 2"),
                w >= 160,
                "{w}x{h}
{s}"
            );
            assert!(p.layout.is_some());
        }
        // chips and the indicator legend belong to the workspace mode only
        let mut p = embedded("a", "RELIANCE", 300);
        let s = embedded_snap(&mut p, 160, 45);
        assert!(!s.contains("1m ") && !s.contains("No indicators"));
    }

    #[test]
    fn embedded_degrades_when_tiny() {
        for (w, h) in [(3, 2), (12, 4), (20, 6), (30, 8), (40, 9)] {
            let mut p = embedded("a", "RELIANCE", 50);
            embedded_snap(&mut p, w, h);
            let mut q = ChartPane::new("host", "b");
            embedded_snap(&mut q, w, h);
        }
    }

    #[test]
    fn two_panes_route_jobs_by_id() {
        let mut cx = test_cx();
        let mut a = ChartPane::new("host", "under");
        let mut b = ChartPane::new("host", "leg");
        a.set_instrument(instrument(1, "AAA"), &mut cx);
        b.set_instrument(instrument(2, "BBB"), &mut cx);
        assert_eq!((a.seq, b.seq), (1, 1));
        let for_b = || loaded("host", "leg|load:1", instrument(2, "BBB"), 30);
        let for_a = || loaded("host", "under|load:1", instrument(1, "AAA"), 20);
        assert!(!a.owns(&for_b()) && b.owns(&for_b()));
        assert!(!a.on_job(for_b(), &mut cx), "not a's job");
        assert!(!a.is_ready());
        assert!(b.on_job(for_b(), &mut cx));
        assert!(b.is_ready() && b.bars().len() == 30 && !a.is_ready());
        assert!(a.on_job(for_a(), &mut cx));
        assert_eq!(a.bars().len(), 20);
        // another host's job, and an id that merely starts with ours, are not ours
        assert!(!a.owns(&loaded("other", "under|load:1", instrument(1, "AAA"), 1)));
        let mut c = ChartPane::new("host", "leg2");
        assert!(!c.owns(&for_b()) && !b.owns(&loaded("host", "leg2|load:1", instrument(2, "BBB"), 1)));
        assert!(!c.on_job(for_b(), &mut cx));
        // a stale result (old seq) is accepted as ours but ignored
        a.set_instrument(instrument(3, "CCC"), &mut cx);
        assert!(a.on_job(for_a(), &mut cx));
        assert!(!a.is_ready());
        // an error result shows up as the error state
        let err = JobDone { owner: "host", tag: "under|load:2".into(), result: Err(Error::usage("boom")) };
        assert!(a.on_job(err, &mut cx));
        assert!(embedded_snap(&mut a, 60, 20).contains("boom"));
    }

    #[test]
    fn tick_moves_the_last_candle() {
        let mut cx = test_cx();
        let mut p = embedded("a", "RELIANCE", 100);
        let n = p.candles.len();
        let last = p.candles[n - 1];
        let t = Tick { exchange: 1, token: 26000, time: last.time + 3_600_000, ltp: Some(last.high + 500.0), ..Default::default() };
        cx.ticks.insert((1, 26000), t);
        assert!(p.on_tick(1, 26000, &cx));
        assert_eq!(p.candles.len(), n);
        assert_eq!(p.candles[n - 1].close, last.high + 500.0);
        assert_eq!(p.candles[n - 1].high, last.high + 500.0);
        assert!(p.dirty);
        assert!(!p.on_tick(1, 999, &cx), "other token");
        assert!(!p.on_tick(2, 26000, &cx), "other exchange");
        // and the new price shows in the pane
        assert!(embedded_snap(&mut p, 100, 30).contains(&widgets::price(last.high + 500.0, 0.05)));
    }

    #[test]
    fn embedded_keys_and_mouse() {
        let mut cx = test_cx();
        let mut p = embedded("a", "RELIANCE", 200);
        embedded_snap(&mut p, 100, 30);
        let k = |c: KeyCode| KeyEvent::new(c, KeyModifiers::NONE);
        let l = p.level;
        assert!(p.on_key(k(KeyCode::Char('+')), &mut cx) && p.level == l + 1);
        assert!(p.on_key(k(KeyCode::Char('-')), &mut cx) && p.level == l);
        assert!(!p.on_key(k(KeyCode::Char('=')), &mut cx), "= belongs to divider resizing");
        assert!(p.on_key(k(KeyCode::Char('h')), &mut cx) && p.offset > 0);
        assert!(p.on_key(k(KeyCode::Char('l')), &mut cx) && p.offset == 0);
        assert!(p.on_key(k(KeyCode::Char('v')), &mut cx) && !p.show_vol);
        assert!(p.on_key(k(KeyCode::Char('i')), &mut cx));
        assert_eq!(p.interval(), 8, "i steps to the next interval");
        assert!(p.on_key(k(KeyCode::Char(',')), &mut cx) && p.interval() == 7);
        for c in ['m', 'e', 'r', 'f', 'R', 'q', 'b'] {
            assert!(!p.on_key(k(KeyCode::Char(c)), &mut cx), "{c} stays with the host");
        }
        assert!(!p.on_key(k(KeyCode::Left), &mut cx) && !p.on_key(k(KeyCode::Esc), &mut cx));
        assert!(!p.on_key(KeyEvent::new(KeyCode::Char('v'), KeyModifiers::CONTROL), &mut cx));
        // mouse: wheel zooms, drag scrolls, click sets the crosshair, outside is ignored
        p.state = Load::Ready;
        p.candles = series(200, DAY_MS);
        embedded_snap(&mut p, 100, 30);
        let ev = |kind, column, row| MouseEvent { kind, column, row, modifiers: KeyModifiers::NONE };
        let before = p.level;
        assert!(p.on_mouse(ev(MouseEventKind::ScrollUp, 20, 10), &mut cx) && p.level == before + 1);
        assert!(p.on_mouse(ev(MouseEventKind::Down(MouseButton::Left), 50, 10), &mut cx));
        assert!(p.on_mouse(ev(MouseEventKind::Drag(MouseButton::Left), 60, 10), &mut cx));
        assert!(p.offset > 0, "dragging right shows older bars");
        assert!(p.on_mouse(ev(MouseEventKind::Up(MouseButton::Left), 60, 10), &mut cx));
        assert!(p.cursor.is_none(), "a drag is not a click");
        assert!(p.on_mouse(ev(MouseEventKind::Down(MouseButton::Left), 40, 10), &mut cx));
        assert!(p.on_mouse(ev(MouseEventKind::Up(MouseButton::Left), 40, 10), &mut cx));
        assert!(p.cursor.is_some());
        let mut small = embedded("b", "X", 50);
        let cx2 = test_cx();
        snapshot(60, 20, |f| small.render(f, Rect::new(0, 0, 30, 10), &cx2, false));
        let mut cx2 = cx2;
        assert!(!small.on_mouse(ev(MouseEventKind::ScrollUp, 50, 15), &mut cx2), "outside its rect");
    }
}
