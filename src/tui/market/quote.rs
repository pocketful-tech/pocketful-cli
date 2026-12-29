//! Compact quote summary for the selected instrument (LTP and change, OHLC, volume / average / OI, 52-week range).
//! It sits above the depth ladder in the "Quote & depth" pane.

use crate::cmd_market::chg_pct;
use crate::feed::Tick;
use crate::instruments::Instrument;
use crate::tui::theme::Theme;
use crate::tui::widgets::{self, compact, price};
use ratatui::style::Style;
use ratatui::text::{Line, Span};

/// Left-align `s` in `w` cells (truncating).
pub fn lpad(s: &str, w: usize) -> String {
    let n = s.chars().count();
    if n >= w { s.chars().take(w).collect() } else { format!("{s}{}", " ".repeat(w - n)) }
}
/// Right-align `s` in `w` cells (truncating).
pub fn rpad(s: &str, w: usize) -> String {
    let n = s.chars().count();
    if n >= w { s.chars().take(w).collect() } else { format!("{}{s}", " ".repeat(w - n)) }
}

pub fn ago(ms: i64) -> String {
    let s = (ms / 1000).max(0);
    if s < 60 {
        format!("{s}s ago")
    } else if s < 3600 {
        format!("{}m ago", s / 60)
    } else {
        format!("{}h ago", s / 3600)
    }
}

/// (change, change %) from a tick, falling back to ltp - prev close.
pub fn change_of(t: &Tick) -> Option<(f64, f64)> {
    let ltp = t.ltp?;
    let c = t.change.or_else(|| t.prev_close.filter(|p| *p > 0.0).map(|p| ltp - p))?;
    let p = if t.change.is_some() { chg_pct(t) } else { t.prev_close.filter(|p| *p > 0.0).map(|p| c / p * 100.0).unwrap_or(0.0) };
    Some((c, p))
}

fn nz(v: Option<f64>) -> Option<f64> {
    v.filter(|x| x.is_finite() && *x != 0.0)
}

/// Label / value cells packed `cols` per line, each cell `width / cols` wide.
fn grid(t: &Theme, items: &[(&'static str, String, Style)], cols: usize, lw: usize, width: u16) -> Vec<Line<'static>> {
    let cols = cols.max(1);
    let cell = width as usize / cols;
    let vw = cell.saturating_sub(lw + 1);
    let mut lines = vec![];
    for chunk in items.chunks(cols) {
        let mut spans = vec![];
        for (label, val, st) in chunk {
            spans.push(Span::styled(lpad(label, lw), t.muted()));
            spans.push(Span::styled(rpad(val, vw), *st));
            spans.push(Span::raw(" "));
        }
        lines.push(Line::from(spans));
    }
    lines
}

fn range52(t: &Theme, tk: &Tick, inst: &Instrument, width: u16) -> Option<Line<'static>> {
    let (lo, hi) = (nz(tk.low52)?, nz(tk.high52)?);
    if hi <= lo {
        return None;
    }
    let ltp = tk.ltp?;
    let lt = price(lo, inst.tick_size);
    let ht = price(hi, inst.tick_size);
    let head = "52W ";
    let bw = (width as usize).saturating_sub(head.len() + lt.chars().count() + ht.chars().count() + 2);
    if bw < 5 {
        return None;
    }
    let pos = (((ltp - lo) / (hi - lo)).clamp(0.0, 1.0) * (bw - 1) as f64).round() as usize;
    let mut spans = vec![Span::styled(head, t.muted()), Span::styled(lt, t.muted()), Span::raw(" ")];
    spans.push(Span::styled("─".repeat(pos), t.faint()));
    spans.push(Span::styled("●", Style::new().fg(t.accent)));
    spans.push(Span::styled("─".repeat(bw - 1 - pos), t.faint()));
    spans.push(Span::raw(" "));
    spans.push(Span::styled(ht, t.muted()));
    Some(Line::from(spans))
}

/// The summary lines for `tk`, most important first: LTP and change, OHLC, volume / average / OI, 52-week range.
pub fn summary(t: &Theme, inst: &Instrument, tk: &Tick, width: u16) -> Vec<Line<'static>> {
    let ltp = tk.ltp.unwrap_or(0.0);
    let chg = change_of(tk);
    let st = chg.map(|c| t.signed(c.0)).unwrap_or_else(|| t.bold());
    let arrow = match chg {
        Some((c, _)) if c > 0.0 => "▲ ",
        Some((c, _)) if c < 0.0 => "▼ ",
        _ => "",
    };
    let mut head = vec![Span::styled(format!("{arrow}{}", price(ltp, inst.tick_size)), st.add_modifier(ratatui::style::Modifier::BOLD))];
    if let Some((c, p)) = chg {
        head.push(Span::raw("  "));
        head.push(widgets::change_span(t, c, p));
    }
    let mut lines = vec![Line::from(head)];
    let p = |v: Option<f64>| nz(v).map(|x| price(x, inst.tick_size)).unwrap_or_else(|| "–".into());
    let ohlc = [("O", p(tk.open), t.base()), ("H", p(tk.high), t.up()), ("L", p(tk.low), t.down()), ("C", p(tk.prev_close), t.base())];
    let cols = if width >= 48 { 4 } else { 2 };
    lines.extend(grid(t, &ohlc, cols, 2, width));
    if !inst.is_index {
        let mut more: Vec<(&'static str, String, Style)> = vec![];
        if let Some(v) = nz(tk.volume.map(f64::from)) {
            more.push(("Vol", compact(v), t.base()));
        }
        if let Some(v) = nz(tk.avg_price) {
            more.push(("Avg", price(v, inst.tick_size), t.base()));
        }
        if let Some(v) = nz(tk.oi) {
            more.push(("OI", compact(v), t.base()));
        }
        if !more.is_empty() {
            let cols = if width >= 44 { 3 } else { 2 };
            lines.extend(grid(t, &more, cols, 4, width));
        }
    }
    if let Some(l) = range52(t, tk, inst, width) {
        lines.push(l);
    }
    lines
}
