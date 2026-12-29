//! The strike table: column plan, cells and the body with the spot line.

use super::calc::*;
use super::{ChainView, Item, Side};
use crate::cmd_market::{Leg, StrikeRow};
use crate::feed::Tick;
use crate::tui::core::Cx;
use crate::tui::widgets;
use ratatui::Frame;
use ratatui::layout::{Alignment, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

/* ------------------------------------------------------------------ columns */

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Col {
    Bar,
    Oi,
    OiChg,
    Vol,
    Delta,
    Iv,
    Ltp,
    Chg,
}

impl Col {
    /// Call-side order, outermost first. Puts use the reverse so Chg% hugs the strike on both sides.
    const ALL: [Col; 8] = [Col::Bar, Col::Oi, Col::OiChg, Col::Vol, Col::Delta, Col::Iv, Col::Ltp, Col::Chg];
    fn width(self) -> usize {
        match self {
            Col::Bar => 8,
            Col::Oi => 7,
            Col::OiChg => 8,
            Col::Vol => 7,
            Col::Iv => 5,
            Col::Delta => 5,
            Col::Chg => 7,
            Col::Ltp => 9,
        }
    }
    /// Higher survives longer when the screen is narrow.
    fn priority(self) -> u8 {
        match self {
            Col::Bar => 1,
            Col::Vol => 2,
            Col::OiChg => 3,
            Col::Delta => 4,
            Col::Iv => 5,
            Col::Chg => 8,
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

pub(super) const STRIKE_W: usize = 9;

/// Columns that fit `inner_w` (one side, call order) and the bar width.
pub(super) fn plan_cols(inner_w: usize, greeks: bool) -> (Vec<Col>, usize) {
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

impl ChainView {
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
                Col::Oi => (tick.and_then(|x| x.oi).map(oi_compact).unwrap_or_else(|| "-".into()), base),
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

    /// Draw the column headings and the strikes into `inner` (no border).
    pub(super) fn render_table(&mut self, f: &mut Frame, inner: Rect, cx: &Cx) {
        let t = &cx.theme;
        let spot = self.spot(cx);
        self.table_rect = inner;
        self.hit_rows.clear();
        if inner.height < 3 || inner.width < 20 {
            return;
        }
        let band = inner.height >= 9;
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
                    // A bright band so the spot level reads at a glance.
                    let label = format!(" spot {} ", widgets::money(spot));
                    let w = inner.width as usize;
                    let lw = label.chars().count();
                    let l = w.saturating_sub(lw) / 2;
                    let r = w.saturating_sub(lw + l);
                    let line = Style::new().fg(t.accent).bg(t.surface2);
                    lines.push(Line::from(vec![
                        Span::styled("─".repeat(l), line),
                        Span::styled(label, Style::new().fg(t.on_accent).bg(t.accent).add_modifier(Modifier::BOLD)),
                        Span::styled("─".repeat(r), line),
                    ]));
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
}
