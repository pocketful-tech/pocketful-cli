//! Chart panes as ratatui widgets that write buffer cells directly: candles, volume, RSI and MACD.

use super::scale::Scale;
use crate::cmd_market::Candle;
use crate::tui::theme::Theme;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Style};
use ratatui::widgets::Widget;

/// Horizontal geometry shared by every pane so bars line up.
#[derive(Clone, Copy, Debug)]
pub struct Geom {
    /// Offset of the first slot from the pane's left edge.
    pub x0: u16,
    /// Columns per bar including the gap.
    pub slot: u16,
    /// Columns of the bar itself (odd, so a wick has a centre column).
    pub body: u16,
}

impl Geom {
    pub fn left(&self, k: usize) -> u16 {
        self.x0.saturating_add((k as u16).saturating_mul(self.slot))
    }
    pub fn center(&self, k: usize) -> u16 {
        self.left(k).saturating_add(self.body / 2)
    }
}

fn put(buf: &mut Buffer, area: Rect, x: i64, y: i64, sym: &str, style: Style) {
    if x < 0 || y < 0 || x >= area.width as i64 || y >= area.height as i64 {
        return;
    }
    if let Some(c) = buf.cell_mut((area.x + x as u16, area.y + y as u16)) {
        c.set_symbol(sym).set_style(style);
    }
}

fn empty_cell(buf: &Buffer, area: Rect, x: i64, y: i64) -> bool {
    if x < 0 || y < 0 || x >= area.width as i64 || y >= area.height as i64 {
        return false;
    }
    buf.cell((area.x + x as u16, area.y + y as u16)).map(|c| matches!(c.symbol(), " " | "┄")).unwrap_or(false)
}

fn put_empty(buf: &mut Buffer, area: Rect, x: i64, y: i64, sym: &str, style: Style) {
    if empty_cell(buf, area, x, y) {
        put(buf, area, x, y, sym, style);
    }
}

pub fn grid_rows(buf: &mut Buffer, area: Rect, rows: &[u16], color: Color) {
    for &r in rows {
        for x in 0..area.width as i64 {
            put(buf, area, x, r as i64, "┄", Style::new().fg(color));
        }
    }
}

/// Polyline across bar centres, interpolated across the gaps, one glyph per column.
pub fn draw_line(buf: &mut Buffer, area: Rect, g: Geom, s: Scale, vals: &[f64], color: Color, over: bool) {
    let st = Style::new().fg(color);
    let set = |buf: &mut Buffer, x: i64, y: i64, sym: &str| if over { put(buf, area, x, y, sym, st) } else { put_empty(buf, area, x, y, sym, st) };
    let mut prev: Option<(i64, f64, i64)> = None;
    for (k, &v) in vals.iter().enumerate() {
        if !v.is_finite() {
            prev = None;
            continue;
        }
        let col = g.center(k) as i64;
        let (c0, v0, mut prow) = prev.unwrap_or((col - 1, v, s.half(v) / 2));
        for c in c0 + 1..=col {
            let f = if col == c0 { 1.0 } else { (c - c0) as f64 / (col - c0) as f64 };
            let val = v0 + (v - v0) * f;
            let h = s.half(val);
            let row = h / 2;
            let (lo, hi) = if row > prow { (prow + 1, row) } else { (row + 1, prow) };
            for r in lo..hi {
                set(buf, c, r, "│");
            }
            set(buf, c, row, if h % 2 == 0 { "▔" } else { "▁" });
            prow = row;
        }
        prev = Some((col, v, prow));
    }
}

/// Fill half-rows `from..=to` (0 = top) across `cols` with a solid block glyph.
fn fill_halves(buf: &mut Buffer, area: Rect, cols: std::ops::Range<i64>, from: i64, to: i64, color: Color) {
    let st = Style::new().fg(color);
    let (a, b) = (from.min(to), from.max(to));
    for r in a.div_euclid(2)..=b.div_euclid(2) {
        let top = a <= 2 * r && 2 * r <= b;
        let bot = a <= 2 * r + 1 && 2 * r < b;
        let sym = match (top, bot) {
            (true, true) => "█",
            (true, false) => "▀",
            (false, true) => "▄",
            _ => continue,
        };
        for x in cols.clone() {
            put(buf, area, x, r, sym, st);
        }
    }
}

/* ------------------------------------------------------------------ price */

pub struct PricePane<'a> {
    pub t: &'a Theme,
    pub bars: &'a [Candle],
    pub geo: Geom,
    pub scale: Scale,
    /// Grid rows (relative to the pane).
    pub grid: &'a [u16],
    pub lines: Vec<(&'a [f64], Color)>,
    pub last: Option<f64>,
}

impl Widget for PricePane<'_> {
    fn render(self, area: Rect, buf: &mut Buffer) {
        if area.width == 0 || area.height == 0 {
            return;
        }
        let (t, g, s) = (self.t, self.geo, self.scale);
        grid_rows(buf, area, self.grid, t.grid);
        for (vals, color) in &self.lines {
            draw_line(buf, area, g, s, vals, *color, false);
        }
        for (k, c) in self.bars.iter().enumerate() {
            let left = g.left(k) as i64;
            let center = g.center(k) as i64;
            let color = if c.close >= c.open { t.up } else { t.down };
            let st = Style::new().fg(color);
            let (wt, wb) = (s.half(c.high), s.half(c.low));
            let (bt, bb) = (s.half(c.open.max(c.close)), s.half(c.open.min(c.close)));
            // wick (centre column only), then body over it
            for r in wt.div_euclid(2)..=wb.div_euclid(2) {
                let top = wt <= 2 * r && 2 * r <= wb;
                let bot = wt <= 2 * r + 1 && 2 * r < wb;
                let sym = match (top, bot) {
                    (true, true) => "│",
                    (true, false) => "╵",
                    (false, true) => "╷",
                    _ => continue,
                };
                put(buf, area, center, r, sym, st);
            }
            for r in bt.div_euclid(2)..=bb.div_euclid(2) {
                let top = bt <= 2 * r && 2 * r <= bb;
                let bot = bt <= 2 * r + 1 && 2 * r < bb;
                let sym = match (top, bot) {
                    (true, true) => "█",
                    (true, false) => "▀",
                    (false, true) => "▄",
                    _ => continue,
                };
                for x in left..left + g.body as i64 {
                    put(buf, area, x, r, sym, st);
                }
                // keep the wick visible on the open side of a half-height body in a 1-wide bar
                if g.body == 1 {
                    let wick_top = wt <= 2 * r && bt > 2 * r;
                    let wick_bot = wb > 2 * r && bb <= 2 * r;
                    if sym == "▄" && wick_top {
                        put(buf, area, center, r, "╽", st);
                    } else if sym == "▀" && wick_bot {
                        put(buf, area, center, r, "╿", st);
                    }
                }
            }
        }
        if let Some(p) = self.last
            && let Some(row) = s.row_of(p)
        {
            let up = self.bars.last().map(|c| c.close >= c.open).unwrap_or(true);
            let st = Style::new().fg(if up { t.up } else { t.down });
            for x in 0..area.width as i64 {
                put_empty(buf, area, x, row as i64, "┈", st);
            }
        }
    }
}

/* ------------------------------------------------------------------ volume */

pub struct VolumePane<'a> {
    pub t: &'a Theme,
    pub bars: &'a [Candle],
    pub geo: Geom,
    pub max: f64,
}

impl Widget for VolumePane<'_> {
    fn render(self, area: Rect, buf: &mut Buffer) {
        if area.width == 0 || area.height == 0 || self.max <= 0.0 || self.max.is_nan() {
            return;
        }
        const E: [&str; 7] = ["▁", "▂", "▃", "▄", "▅", "▆", "▇"];
        let h = area.height as i64;
        for (k, c) in self.bars.iter().enumerate() {
            if c.volume <= 0.0 || c.volume.is_nan() {
                continue;
            }
            let color = if c.close >= c.open { self.t.up } else { self.t.down };
            let total = ((c.volume / self.max).clamp(0.0, 1.0) * h as f64 * 8.0).round().max(1.0) as i64;
            for r in 0..h {
                let e = (total - r * 8).clamp(0, 8);
                if e == 0 {
                    break;
                }
                let sym = if e == 8 { "█" } else { E[(e - 1) as usize] };
                for x in self.geo.left(k) as i64..(self.geo.left(k) + self.geo.body) as i64 {
                    put(buf, area, x, h - 1 - r, sym, Style::new().fg(color));
                }
            }
        }
    }
}

/* ------------------------------------------------------------------ oscillators */

pub struct RsiPane<'a> {
    pub t: &'a Theme,
    pub geo: Geom,
    pub vals: &'a [f64],
}

impl RsiPane<'_> {
    pub fn scale(rows: u16) -> Scale {
        Scale::new(0.0, 100.0, rows)
    }
}

impl Widget for RsiPane<'_> {
    fn render(self, area: Rect, buf: &mut Buffer) {
        if area.width == 0 || area.height == 0 {
            return;
        }
        let s = Self::scale(area.height);
        for lvl in [30.0, 70.0] {
            if let Some(r) = s.row_of(lvl) {
                for x in 0..area.width as i64 {
                    put(buf, area, x, r as i64, "┄", Style::new().fg(self.t.warn).add_modifier(ratatui::style::Modifier::DIM));
                }
            }
        }
        draw_line(buf, area, self.geo, s, self.vals, self.t.series[4], true);
    }
}

pub struct MacdPane<'a> {
    pub t: &'a Theme,
    pub geo: Geom,
    pub line: &'a [f64],
    pub signal: &'a [f64],
    pub hist: &'a [f64],
}

impl MacdPane<'_> {
    pub fn scale(line: &[f64], signal: &[f64], hist: &[f64], rows: u16) -> Scale {
        let m = line.iter().chain(signal).chain(hist).filter(|v| v.is_finite()).fold(0.0f64, |a, v| a.max(v.abs()));
        let m = if m > 0.0 { m * 1.1 } else { 1.0 };
        Scale::new(-m, m, rows)
    }
}

impl Widget for MacdPane<'_> {
    fn render(self, area: Rect, buf: &mut Buffer) {
        if area.width == 0 || area.height == 0 {
            return;
        }
        let s = Self::scale(self.line, self.signal, self.hist, area.height);
        let zero = s.half(0.0);
        for x in 0..area.width as i64 {
            put(buf, area, x, zero / 2, "┄", Style::new().fg(self.t.grid));
        }
        for (k, &h) in self.hist.iter().enumerate() {
            if !h.is_finite() {
                continue;
            }
            let color = if h >= 0.0 { self.t.up } else { self.t.down };
            let l = self.geo.left(k) as i64;
            fill_halves(buf, area, l..l + self.geo.body as i64, s.half(h), zero, color);
        }
        draw_line(buf, area, self.geo, s, self.line, self.t.series[0], true);
        draw_line(buf, area, self.geo, s, self.signal, self.t.series[1], true);
    }
}
