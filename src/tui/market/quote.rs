//! Quote panel for the selected instrument: LTP and change, OHLC grid, buy/sell pressure, 52-week range, tick sparkline.

use crate::cmd_market::chg_pct;
use crate::feed::Tick;
use crate::instruments::{Instrument, exchange_name};
use crate::tui::core::Cx;
use crate::tui::theme::Theme;
use crate::tui::widgets::{self, compact, money, price, signed_money};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Paragraph, Sparkline};
use std::collections::VecDeque;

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

fn grid(t: &Theme, items: &[(&'static str, String, Style)], width: u16) -> Vec<Line<'static>> {
    let w = width as usize;
    let cols = (w / 16).clamp(1, 3);
    let cell = w / cols;
    let lw = 5usize;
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

fn pressure(t: &Theme, tk: &Tick, width: u16) -> Option<Line<'static>> {
    let (b, s) = (tk.total_buy_qty.unwrap_or(0.0), tk.total_sell_qty.unwrap_or(0.0));
    if b + s <= 0.0 {
        return None;
    }
    let l = format!("Buy {}", compact(b));
    let r = format!("{} Sell", compact(s));
    let bw = (width as usize).saturating_sub(l.chars().count() + r.chars().count() + 2);
    if bw < 4 {
        return Some(Line::from(vec![Span::styled(l, Style::new().fg(t.buy)), Span::raw(" "), Span::styled(r, Style::new().fg(t.sell))]));
    }
    let nb = ((b / (b + s)) * bw as f64).round() as usize;
    let nb = nb.min(bw);
    Some(Line::from(vec![
        Span::styled(l, Style::new().fg(t.buy)),
        Span::raw(" "),
        Span::styled("█".repeat(nb), Style::new().fg(t.buy)),
        Span::styled("█".repeat(bw - nb), Style::new().fg(t.sell)),
        Span::raw(" "),
        Span::styled(r, Style::new().fg(t.sell)),
    ]))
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

pub fn render(f: &mut Frame, area: Rect, cx: &Cx, inst: Option<&Instrument>, hist: Option<&VecDeque<f64>>, focused: bool) {
    let t = &cx.theme;
    let Some(inst) = inst else {
        let b = widgets::panel(t, "Quote", focused);
        let inner = b.inner(area);
        f.render_widget(b, area);
        widgets::empty(f, inner, t, "Select a symbol to see its quote");
        return;
    };
    let title = format!("{}  {}", inst.label(), exchange_name(inst.exchange));
    let tick = cx.tick_of(inst);
    let note = tick.map(|k| format!("tick {}", ago(crate::util::now_ms() - k.time))).unwrap_or_default();
    let b = widgets::panel_note(t, &title, note, focused);
    let inner = b.inner(area);
    f.render_widget(b, area);
    if inner.width < 8 || inner.height == 0 {
        return;
    }
    let Some(tk) = tick.filter(|k| k.ltp.is_some()) else {
        if cx.feed.is_on() {
            widgets::loading(f, inner, cx, "Waiting for quote…");
        } else {
            widgets::empty(f, inner, t, "Live feed is off. Sign in to see prices.");
        }
        return;
    };
    let ltp = tk.ltp.unwrap_or(0.0);
    let chg = change_of(tk);
    let st = chg.map(|c| t.signed(c.0)).unwrap_or_else(|| t.bold());
    let arrow = match chg {
        Some((c, _)) if c > 0.0 => "▲ ",
        Some((c, _)) if c < 0.0 => "▼ ",
        _ => "",
    };
    let mut lines: Vec<Line> = vec![];
    let mut head = vec![Span::styled(format!("{arrow}{}", price(ltp, inst.tick_size)), st.add_modifier(ratatui::style::Modifier::BOLD))];
    if let Some((c, p)) = chg {
        head.push(Span::raw("  "));
        head.push(widgets::change_span(t, c, p));
    }
    lines.push(Line::from(head));
    lines.push(Line::raw(""));

    let p = |v: Option<f64>| nz(v).map(|x| price(x, inst.tick_size));
    let idx = inst.is_index;
    let mut items: Vec<(&'static str, String, Style)> = vec![];
    let plain = t.base();
    let mut push = |l: &'static str, v: Option<String>, st: Style| {
        if let Some(v) = v {
            items.push((l, v, st));
        }
    };
    push("Open", p(tk.open), plain);
    push("High", p(tk.high), t.up());
    push("Low", p(tk.low), t.down());
    push("Prev", p(tk.prev_close), plain);
    if !idx {
        push("Avg", p(tk.avg_price), plain);
        push("Vol", nz(tk.volume.map(f64::from)).map(compact), plain);
        push("Bid", p(tk.bid), Style::new().fg(t.buy));
        push("Ask", p(tk.ask), Style::new().fg(t.sell));
        push("OI", nz(tk.oi).map(compact), plain);
        push("OI chg", tk.oi_change.filter(|x| *x != 0.0).map(|x| signed_money(x).trim_end_matches(".00").to_string()), plain);
        let (lc, uc) = (nz(tk.lower_circuit).or(inst.dpr.map(|d| d.0)), nz(tk.upper_circuit).or(inst.dpr.map(|d| d.1)));
        push("LCkt", lc.map(|x| price(x, inst.tick_size)), t.down());
        push("UCkt", uc.map(|x| price(x, inst.tick_size)), t.up());
    }
    lines.extend(grid(t, &items, inner.width));
    if !idx && let Some(l) = pressure(t, tk, inner.width) {
        lines.push(Line::raw(""));
        lines.push(l);
    }
    if let Some(l) = range52(t, tk, inst, inner.width) {
        lines.push(l);
    }
    let h = (lines.len() as u16).min(inner.height);
    let top = Rect { height: h, ..inner };
    f.render_widget(Paragraph::new(lines), top);
    // Sparkline in whatever is left (needs a label row + at least 2 rows of graph).
    let rest = inner.height.saturating_sub(h);
    if rest >= 3 {
        let label = Rect { y: inner.y + h, height: 1, ..inner };
        let gh = rest.saturating_sub(1).min(5);
        let graph = Rect { y: inner.y + h + 1, height: gh, ..inner };
        let data: Vec<f64> = hist.map(|d| d.iter().rev().take(inner.width as usize).rev().copied().collect()).unwrap_or_default();
        if data.len() >= 2 {
            let (mn, mx) = data.iter().fold((f64::MAX, f64::MIN), |(a, b), v| (a.min(*v), b.max(*v)));
            let span = (mx - mn).max(f64::EPSILON);
            let bars: Vec<u64> = data.iter().map(|v| if (mx - mn).abs() < f64::EPSILON { 50 } else { ((v - mn) / span * 100.0).round() as u64 + 1 }).collect();
            f.render_widget(
                Paragraph::new(Line::from(vec![Span::styled("Ticks ", t.muted()), Span::styled(format!("{} .. {}", money(mn), money(mx)), t.faint())])),
                label,
            );
            let up = data.last() >= data.first();
            f.render_widget(Sparkline::default().data(bars).max(101).style(Style::new().fg(if up { t.up } else { t.down })), graph);
        } else {
            f.render_widget(Paragraph::new(Span::styled("Ticks  collecting…", t.faint())), label);
        }
    }
}
