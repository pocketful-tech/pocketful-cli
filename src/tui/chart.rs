//! Chart workspace: one `ChartPane` (candlesticks with volume, overlays, RSI and MACD panes, a crosshair, ten
//! intervals, older history, live updates) beside a quote pane. `Tab` switches pane, `z` zooms the focused one.

mod indicators;
mod pane;
mod panes;
mod scale;

pub use pane::ChartPane;

use crate::instruments::Instrument;
use crate::tui::core::{Cx, JobDone, View};
use crate::tui::panes::{Board, Dir, Split};
use crate::tui::widgets;
use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::Span;
use ratatui::widgets::Paragraph;

/// The quote pane needs this much width in total, or the chart takes the whole screen.
const SIDE_MIN_WIDTH: u16 = 110;

pub struct ChartView {
    pane: ChartPane,
    board: Board,
    /// Pane rects of the last render: chart, quote (zero when hidden).
    rects: [Rect; 2],
}

impl ChartView {
    pub fn new() -> Self {
        ChartView {
            pane: ChartPane::new("chart", "main").titled("Chart").full_controls(),
            board: Board::new(2, vec![Split::new("chart.main", Dir::H, 76)]),
            rects: [Rect::ZERO; 2],
        }
    }

    fn side_visible(&self) -> bool {
        self.rects[1].width > 0
    }

    fn render_quote(&self, f: &mut Frame, area: Rect, cx: &Cx, focused: bool) {
        let t = &cx.theme;
        let block = widgets::panel(t, "Quote", focused);
        let inner = block.inner(area);
        f.render_widget(block, area);
        let Some(inst) = self.pane.instrument() else {
            widgets::empty(f, inner, t, "No symbol yet");
            return;
        };
        let Some(q) = cx.tick_of(inst) else {
            widgets::empty(f, inner, t, if cx.feed.is_on() { "Waiting for the feed" } else { "No live feed" });
            return;
        };
        let tick = inst.tick_size.max(0.0);
        let px = |v: Option<f64>| match v {
            Some(v) if v != 0.0 => Span::styled(widgets::price(v, tick), t.base()),
            _ => Span::styled("-", t.faint()),
        };
        let mut rows: Vec<(&str, Span<'static>)> = vec![];
        rows.push(("Last", px(q.ltp)));
        if let (Some(ltp), Some(p)) = (q.ltp, q.prev_close.filter(|p| *p > 0.0)) {
            rows.push(("Change", widgets::change_span(t, ltp - p, (ltp - p) / p * 100.0)));
        }
        rows.extend([("Open", px(q.open)), ("High", px(q.high)), ("Low", px(q.low)), ("Prev close", px(q.prev_close))]);
        if let Some(v) = q.volume {
            rows.push(("Volume", Span::styled(widgets::compact(v as f64), t.base())));
        }
        if q.bid.is_some() || q.ask.is_some() {
            rows.push(("Bid", px(q.bid)));
            rows.push(("Ask", px(q.ask)));
        }
        if let Some(oi) = q.oi.filter(|v| *v > 0.0) {
            rows.push(("OI", Span::styled(widgets::compact(oi), t.base())));
        }
        if q.high52.is_some() || q.low52.is_some() {
            rows.push(("52w high", px(q.high52)));
            rows.push(("52w low", px(q.low52)));
        }
        let mut lines = widgets::kv_lines(t, rows, 11);
        lines.truncate(inner.height as usize);
        f.render_widget(Paragraph::new(lines), inner);
        let _ = Style::new();
    }
}

impl Default for ChartView {
    fn default() -> Self {
        Self::new()
    }
}

impl View for ChartView {
    fn id(&self) -> &'static str {
        "chart"
    }

    fn on_show(&mut self, cx: &mut Cx) {
        self.pane.ensure_loaded(cx);
    }

    fn on_session(&mut self, cx: &mut Cx) {
        self.pane.on_session(cx);
    }

    fn focus(&mut self, inst: Instrument, cx: &mut Cx) {
        self.pane.set_instrument(inst, cx);
    }

    fn selected(&self) -> Option<Instrument> {
        self.pane.instrument().cloned()
    }

    fn on_job(&mut self, done: JobDone, cx: &mut Cx) {
        self.pane.on_job(done, cx);
    }

    fn on_tick(&mut self, exchange: u8, token: u32, cx: &mut Cx) {
        self.pane.on_tick(exchange, token, cx);
    }

    fn on_second(&mut self, cx: &mut Cx) {
        self.pane.on_second(cx);
    }

    fn on_key(&mut self, key: KeyEvent, cx: &mut Cx) -> bool {
        if key.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) {
            return false;
        }
        if self.board.on_key(key) {
            return true;
        }
        match key.code {
            KeyCode::Tab | KeyCode::BackTab if self.side_visible() || self.board.zoom => {
                if key.code == KeyCode::Tab {
                    self.board.next_pane()
                } else {
                    self.board.prev_pane()
                }
                true
            }
            _ if self.board.is_focused(0) => self.pane.on_key(key, cx),
            _ => false,
        }
    }

    fn on_mouse(&mut self, m: MouseEvent, _area: Rect, cx: &mut Cx) -> bool {
        if self.board.on_mouse(m) {
            return true;
        }
        if matches!(m.kind, MouseEventKind::Down(MouseButton::Left)) {
            for (i, r) in self.rects.iter().enumerate() {
                if r.contains((m.column, m.row).into()) {
                    self.board.focus = i;
                }
            }
        }
        self.pane.on_mouse(m, cx)
    }

    fn hints(&self) -> Vec<(&'static str, &'static str)> {
        let mut h = if self.board.is_focused(0) { self.pane.hints() } else { vec![] };
        h.push(("Tab", "pane"));
        h.extend(Board::HINTS);
        h
    }

    fn render(&mut self, f: &mut Frame, area: Rect, cx: &Cx) {
        let (main, side) = if area.width >= SIDE_MIN_WIDTH {
            let [a, b] = self.board.split(0, area);
            (a, b)
        } else {
            self.board.focus = 0;
            (area, Rect::ZERO)
        };
        self.rects = self.board.zoomed(area, [main, side]);
        if self.rects[0].width > 0 {
            self.pane.render(f, self.rects[0], cx, self.board.is_focused(0));
        }
        if self.rects[1].width > 0 {
            self.render_quote(f, self.rects[1], cx, self.board.is_focused(1));
        }
        self.board.render_dividers(f, cx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::widgets::{snapshot, test_cx};

    fn key(c: KeyCode) -> KeyEvent {
        KeyEvent::new(c, KeyModifiers::NONE)
    }

    fn snap(v: &mut ChartView, w: u16, h: u16) -> String {
        let cx = test_cx();
        snapshot(w, h, |f| {
            let a = f.area();
            v.render(f, a, &cx)
        })
    }

    #[test]
    fn workspace_160x45_with_data() {
        let mut v = ChartView::new();
        v.pane.fake("NIFTY", 400);
        let s = snap(&mut v, 160, 45);
        for needle in ["Chart · NIFTY", "Quote", "SMA20", "Volume", "1D", "┈"] {
            assert!(
                s.contains(needle),
                "missing {needle}
{s}"
            );
        }
        for (w, h) in [(100, 30), (80, 24), (60, 14)] {
            snap(&mut v, w, h);
        }
        if let Ok(path) = std::env::var("PF_SNAP_OUT") {
            std::fs::write(path, snap(&mut v, 160, 45)).unwrap();
        }
    }

    #[test]
    fn side_pane_shows_only_when_wide() {
        let mut v = ChartView::new();
        let wide = snap(&mut v, 160, 45);
        assert!(wide.contains("Quote") && wide.contains("Chart"));
        assert!(v.side_visible());
        let narrow = snap(&mut v, 100, 30);
        assert!(!narrow.contains("Quote") && !v.side_visible());
    }

    #[test]
    fn tab_zoom_and_equals() {
        let mut v = ChartView::new();
        let mut cx = test_cx();
        snap(&mut v, 160, 45);
        assert!(v.on_key(key(KeyCode::Tab), &mut cx));
        assert!(v.board.is_focused(1));
        assert!(!v.on_key(key(KeyCode::Char('m')), &mut cx), "chart keys only act on the chart");
        assert!(v.on_key(key(KeyCode::Char('z')), &mut cx) && v.board.zoom);
        let s = snap(&mut v, 160, 45);
        assert!(s.contains("Quote") && !s.contains("Chart ·"), "zoomed to the quote pane\n{s}");
        assert!(v.on_key(key(KeyCode::Esc), &mut cx) && !v.board.zoom);
        v.on_key(key(KeyCode::BackTab), &mut cx);
        assert!(v.board.is_focused(0));
        // `=` opens divider resizing, it is no longer zoom-in
        let level = v.pane.hints().len();
        assert!(v.on_key(key(KeyCode::Char('=')), &mut cx) && v.board.dividers);
        assert!(v.on_key(key(KeyCode::Esc), &mut cx));
        assert_eq!(level, 8);
        // narrow terminals have one pane: Tab falls through
        snap(&mut v, 100, 30);
        assert!(!v.on_key(key(KeyCode::Tab), &mut cx));
        // chart keys still work
        assert!(v.on_key(key(KeyCode::Char('m')), &mut cx));
    }

    #[test]
    fn hints_follow_focus() {
        let mut v = ChartView::new();
        let mut cx = test_cx();
        snap(&mut v, 160, 45);
        assert!(v.hints().iter().any(|h| h.1 == "interval"));
        v.on_key(key(KeyCode::Tab), &mut cx);
        let h = v.hints();
        assert!(!h.iter().any(|h| h.1 == "interval") && h.iter().any(|h| h.0 == "z"));
    }

    #[test]
    fn click_focuses_pane() {
        let mut v = ChartView::new();
        let mut cx = test_cx();
        snap(&mut v, 160, 45);
        let r = v.rects[1];
        let m = MouseEvent { kind: MouseEventKind::Down(MouseButton::Left), column: r.x + 3, row: r.y + 3, modifiers: KeyModifiers::NONE };
        v.on_mouse(m, Rect::new(0, 0, 160, 45), &mut cx);
        assert!(v.board.is_focused(1));
    }
}
