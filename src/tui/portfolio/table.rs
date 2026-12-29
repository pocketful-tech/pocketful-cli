//! A tiny responsive table: columns drop by priority when the width runs out.

use crate::tui::theme::Theme;
use ratatui::style::Style;
use ratatui::text::{Line, Span};

#[derive(Clone, Copy)]
pub struct Col {
    pub title: &'static str,
    pub w: u16,
    pub right: bool,
    /// 0 = never dropped; higher numbers are dropped first when narrow.
    pub keep: u8,
    /// Absorbs the spare width.
    pub flex: bool,
}

pub const fn col(title: &'static str, w: u16, right: bool, keep: u8) -> Col {
    Col { title, w, right, keep, flex: false }
}
pub const fn flex(title: &'static str, w: u16) -> Col {
    Col { title, w, right: false, keep: 0, flex: true }
}

pub type Cell = Vec<Span<'static>>;

pub fn cell(text: impl Into<String>, style: Style) -> Cell {
    vec![Span::styled(text.into(), style)]
}

/// Columns that fit in `width`, as (index into `cols`, final width).
pub fn visible(cols: &[Col], width: u16) -> Vec<(usize, u16)> {
    let mut keep: Vec<usize> = (0..cols.len()).collect();
    let total = |k: &[usize]| k.iter().map(|i| cols[*i].w as usize).sum::<usize>() + k.len().saturating_sub(1);
    while total(&keep) > width as usize {
        // drop the droppable column with the highest keep number (rightmost on ties)
        let Some(pos) = keep.iter().enumerate().filter(|(_, i)| cols[**i].keep > 0).max_by_key(|(p, i)| (cols[**i].keep, *p)).map(|(p, _)| p) else { break };
        keep.remove(pos);
    }
    let used = total(&keep);
    let spare = (width as usize).saturating_sub(used);
    let over = used.saturating_sub(width as usize) as u16;
    // Spread some spare width over the fixed columns (so numbers do not hug the far edge); the flex column takes the rest.
    let fixed = keep.iter().filter(|i| !cols[**i].flex).count();
    let each = if fixed > 0 { (spare / (fixed + 2)).min(6) } else { 0 };
    let rest = spare.saturating_sub(each * fixed) as u16;
    keep.into_iter()
        .map(|i| {
            let c = cols[i];
            let w = if c.flex { (c.w + rest).saturating_sub(over).max(4) } else { c.w + each as u16 };
            (i, w)
        })
        .collect()
}

fn width_of(c: &Cell) -> usize {
    c.iter().map(|s| s.content.chars().count()).sum()
}

/// Truncate with an ellipsis, or pad, to exactly `w` cells.
pub fn fit_cell(c: &Cell, w: u16, right: bool) -> Vec<Span<'static>> {
    let w = w as usize;
    let len = width_of(c);
    if len > w {
        let mut out: Vec<Span<'static>> = vec![];
        let mut left = w.saturating_sub(1);
        for sp in c {
            if left == 0 {
                break;
            }
            let t: String = sp.content.chars().take(left).collect();
            left -= t.chars().count();
            out.push(Span::styled(t, sp.style));
        }
        out.push(Span::raw("…"));
        return out;
    }
    let pad = " ".repeat(w - len);
    if right {
        let mut out = vec![Span::raw(pad)];
        out.extend(c.iter().cloned());
        out
    } else {
        let mut out = c.clone();
        out.push(Span::raw(pad));
        out
    }
}

pub fn header_line(t: &Theme, cols: &[Col], vis: &[(usize, u16)]) -> Line<'static> {
    let mut spans = vec![];
    for (n, (i, w)) in vis.iter().enumerate() {
        if n > 0 {
            spans.push(Span::raw(" "));
        }
        spans.extend(fit_cell(&cell(cols[*i].title, t.header()), *w, cols[*i].right));
    }
    Line::from(spans).style(t.header())
}

/// One data line; `cells[i]` belongs to `cols[i]`. `base` styles the whole line (selection, header).
pub fn row_line(cols: &[Col], vis: &[(usize, u16)], cells: &[Cell], base: Style) -> Line<'static> {
    let mut spans = vec![];
    for (n, (i, w)) in vis.iter().enumerate() {
        if n > 0 {
            spans.push(Span::raw(" "));
        }
        let empty: Cell = vec![];
        spans.extend(fit_cell(cells.get(*i).unwrap_or(&empty), *w, cols[*i].right));
    }
    Line::from(spans).style(base)
}

#[cfg(test)]
mod tests {
    use super::*;

    const C: [Col; 4] = [flex("A", 10), col("B", 8, true, 2), col("C", 8, true, 1), col("D", 8, true, 0)];

    #[test]
    fn drops_by_priority() {
        let v = visible(&C, 80);
        assert_eq!(v.len(), 4);
        assert_eq!(v.iter().map(|x| x.1 as usize).sum::<usize>() + 3, 80);
        let v = visible(&C, 30);
        assert_eq!(v.iter().map(|x| x.0).collect::<Vec<_>>(), vec![0, 2, 3]);
        let v = visible(&C, 12);
        assert!(v.iter().all(|x| x.0 != 1));
        let v = visible(&C, 5);
        assert!(!v.is_empty());
    }

    #[test]
    fn fit_truncates_and_pads() {
        let c = cell("ABCDEFGH", Style::new());
        let t: String = fit_cell(&c, 5, false).iter().map(|s| s.content.to_string()).collect();
        assert_eq!(t, "ABCD…");
        let t: String = fit_cell(&cell("12", Style::new()), 5, true).iter().map(|s| s.content.to_string()).collect();
        assert_eq!(t, "   12");
    }
}
