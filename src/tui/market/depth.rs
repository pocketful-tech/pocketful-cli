//! 5-level market depth ladder: bids left (green), asks right (red), quantity bars proportional to size.

use super::quote::{self, ago, lpad, rpad};
use crate::feed::Level;
use crate::instruments::Instrument;
use crate::out::money;
use crate::tui::core::Cx;
use crate::tui::widgets::{self, compact, price};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

/// Rows the ladder needs: header, five levels, totals, spread.
const LADDER_H: u16 = 8;

/// The "Quote & depth" pane: a compact quote summary on top, the five-level ladder below.
pub fn render(f: &mut Frame, area: Rect, cx: &Cx, inst: Option<&Instrument>, focused: bool) {
    let t = &cx.theme;
    let tick = inst.and_then(|i| cx.tick_of(i));
    let title = "Quote & depth";
    let note = tick.map(|k| format!("tick {}", ago(crate::util::now_ms() - k.time))).unwrap_or_default();
    let b = widgets::panel_note(t, title, note, focused);
    let inner = b.inner(area);
    f.render_widget(b, area);
    let Some(inst) = inst else {
        widgets::empty(f, inner, t, "Select a symbol to see its quote");
        return;
    };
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
    let mut lines = quote::summary(t, inst, tk, inner.width);
    let need = if inst.is_index { 0 } else { LADDER_H };
    let sh = (lines.len() as u16).min(inner.height.saturating_sub(need)).max(1);
    lines.truncate(sh as usize);
    f.render_widget(Paragraph::new(lines), Rect { height: sh.min(inner.height), ..inner });
    let rest = Rect { y: inner.y + sh, height: inner.height.saturating_sub(sh), ..inner };
    if rest.height == 0 {
        return;
    }
    if inst.is_index {
        widgets::empty(f, rest, t, "Indices have no market depth");
    } else {
        ladder(f, rest, cx, inst);
    }
}

fn ladder(f: &mut Frame, inner: Rect, cx: &Cx, inst: &Instrument) {
    let t = &cx.theme;
    if inner.width < 24 {
        return;
    }
    let tk = cx.tick_of(inst);
    let empty: Vec<Level> = vec![];
    let bids = tk.map(|k| &k.bids).unwrap_or(&empty);
    let asks = tk.map(|k| &k.asks).unwrap_or(&empty);
    if bids.is_empty() && asks.is_empty() {
        if cx.feed.is_on() {
            widgets::loading(f, inner, cx, "Waiting for depth…");
        } else {
            widgets::empty(f, inner, t, "Live feed is off. Sign in to see depth.");
        }
        return;
    }
    let w = inner.width as usize;
    let hw = w.saturating_sub(1) / 2;
    let levels: Vec<&Level> = bids.iter().chain(asks.iter()).take(10).collect();
    let tick_sz = inst.tick_size;
    let pw = levels.iter().map(|l| price(l.price, tick_sz).chars().count()).max().unwrap_or(7).max(5);
    let exact_w = levels.iter().map(|l| money(l.qty as f64, 0).chars().count()).max().unwrap_or(5).max(3);
    let comp_w = levels.iter().map(|l| compact(l.qty as f64).chars().count()).max().unwrap_or(4).max(3);
    let exact = hw >= pw + exact_w + 2 + 4;
    let qw = if exact { exact_w } else { comp_w };
    let bw = hw.saturating_sub(pw + qw + 2);
    let qs = |q: u32| if exact { money(q as f64, 0) } else { compact(q as f64) };
    let maxq = levels.iter().map(|l| l.qty).max().unwrap_or(1).max(1) as f64;
    let buy = Style::new().fg(t.buy);
    let sell = Style::new().fg(t.sell);

    let mut lines: Vec<Line> = vec![];
    // Header
    let left_h = format!("{}{} {}", " ".repeat(bw), rpad("Qty", qw), rpad("Bid", pw + 1));
    let right_h = format!("{} {}", lpad("Ask", pw), rpad("Qty", qw));
    let line_w = hw * 2 + 1;
    let mut h = format!("{left_h} {right_h}");
    h = lpad(&h, line_w);
    lines.push(Line::from(Span::styled(lpad(&h, w), t.header())));

    for i in 0..5 {
        let mut spans: Vec<Span> = vec![];
        match bids.get(i) {
            Some(l) => {
                let bar = widgets::bar(l.qty as f64 / maxq, bw as u16);
                let n = bar.chars().count();
                spans.push(Span::raw(" ".repeat(bw.saturating_sub(n))));
                spans.push(Span::styled(bar, buy));
                spans.push(Span::raw(" "));
                spans.push(Span::styled(rpad(&qs(l.qty), qw), t.base()));
                spans.push(Span::raw(" "));
                spans.push(Span::styled(rpad(&price(l.price, tick_sz), pw), buy));
            }
            None => spans.push(Span::raw(" ".repeat(hw))),
        }
        spans.push(Span::raw(" "));
        if let Some(l) = asks.get(i) {
            spans.push(Span::styled(lpad(&price(l.price, tick_sz), pw), sell));
            spans.push(Span::raw(" "));
            spans.push(Span::styled(rpad(&qs(l.qty), qw), t.base()));
            spans.push(Span::raw(" "));
            spans.push(Span::styled(widgets::bar(l.qty as f64 / maxq, bw as u16), sell));
        }
        lines.push(Line::from(spans));
    }
    // Totals
    let tb = tk.and_then(|k| k.total_buy_qty).filter(|x| *x > 0.0).unwrap_or_else(|| bids.iter().map(|l| l.qty as f64).sum());
    let ts = tk.and_then(|k| k.total_sell_qty).filter(|x| *x > 0.0).unwrap_or_else(|| asks.iter().map(|l| l.qty as f64).sum());
    let lt = format!("Total {}", compact(tb));
    let rt = format!("{} Total", compact(ts));
    let gap = w.saturating_sub(lt.chars().count() + rt.chars().count());
    lines.push(Line::from(vec![
        Span::styled(lt, buy.add_modifier(ratatui::style::Modifier::BOLD)),
        Span::raw(" ".repeat(gap)),
        Span::styled(rt, sell.add_modifier(ratatui::style::Modifier::BOLD)),
    ]));
    if let (Some(bb), Some(ba)) = (bids.first(), asks.first()) {
        let sp = ba.price - bb.price;
        lines.push(Line::from(Span::styled(format!("Spread {}", price(sp.max(0.0), tick_sz)), t.muted())).centered());
    }
    f.render_widget(Paragraph::new(lines), inner);
}
