//! Drawing for the IPO workspace: section chips, the issue table and the applications table.

use super::{IpoView, Pane, Section};
use crate::ipo::{self, Application, Ipo, Status};
use crate::out;
use crate::tui::core::Cx;
use crate::tui::theme::Theme;
use crate::tui::widgets;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

pub(super) fn pad(s: &str, w: usize, right: bool) -> String {
    let n = s.chars().count();
    if n > w {
        if w == 0 {
            return String::new();
        }
        let mut t: String = s.chars().take(w - 1).collect();
        t.push('…');
        t
    } else if right {
        format!("{}{s}", " ".repeat(w - n))
    } else {
        format!("{s}{}", " ".repeat(w - n))
    }
}

/// A table column. `prio` 0 is never dropped; higher goes first when the pane is narrow. A `flex` column takes
/// the leftover width (within `min..=max`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) struct Col<K> {
    pub id: K,
    pub title: &'static str,
    pub w: u16,
    pub right: bool,
    pub prio: u8,
    pub flex: Option<(u16, u16)>,
}

const fn col<K>(id: K, title: &'static str, w: u16, right: bool, prio: u8) -> Col<K> {
    Col { id, title, w, right, prio, flex: None }
}

/// Drop low-priority columns until the rest fit `width`, then size the flex column.
pub(super) fn fit<K: Copy + PartialEq>(mut cols: Vec<Col<K>>, width: u16) -> Vec<Col<K>> {
    let total = |c: &[Col<K>]| -> u16 {
        let gaps = c.len().saturating_sub(1) as u16;
        c.iter().map(|x| x.flex.map_or(x.w, |f| f.0)).sum::<u16>() + gaps
    };
    while total(&cols) > width {
        let Some((i, _)) = cols.iter().enumerate().filter(|(_, c)| c.prio > 0).max_by_key(|(i, c)| (c.prio, *i)) else { break };
        cols.remove(i);
    }
    let gaps = cols.len().saturating_sub(1) as u16;
    let fixed: u16 = cols.iter().filter(|c| c.flex.is_none()).map(|c| c.w).sum::<u16>() + gaps;
    for c in cols.iter_mut() {
        if let Some((lo, hi)) = c.flex {
            c.w = width.saturating_sub(fixed).clamp(lo, hi);
        }
    }
    cols
}

fn header_line(cols: &[Col<impl Copy>]) -> Line<'static> {
    let mut v = vec![];
    for (i, c) in cols.iter().enumerate() {
        if i > 0 {
            v.push(Span::raw(" "));
        }
        v.push(Span::raw(pad(c.title, c.w as usize, c.right)));
    }
    Line::from(v)
}

/// First visible row so that `sel` stays on screen.
pub(super) fn scroll_top(top: usize, sel: usize, n: usize, h: usize) -> usize {
    let mut top = top.min(n.saturating_sub(h));
    if sel < top {
        top = sel;
    } else if h > 0 && sel >= top + h {
        top = sel + 1 - h;
    }
    top
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum L {
    Sym,
    Name,
    Dates,
    Price,
    Min,
    Lot,
    Subs,
    Listing,
    Status,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum A {
    Sym,
    Name,
    Date,
    Qty,
    Price,
    Amount,
    Status,
}

pub(super) fn status_style(t: &Theme, s: Option<Status>) -> Style {
    match s {
        Some(Status::Open) => Style::new().fg(t.up).add_modifier(Modifier::BOLD),
        Some(Status::Upcoming) => Style::new().fg(t.info),
        Some(Status::Closed) => Style::new().fg(t.warn),
        _ => t.muted(),
    }
}

/// Colour of an application's status word.
pub(super) fn app_status_style(t: &Theme, text: &str) -> Style {
    let x = text.to_ascii_lowercase();
    if x.contains("not allot") || x.contains("reject") || x.contains("fail") || x.contains("cancel") || x.contains("refund") {
        t.down()
    } else if x.contains("allot") || x.contains("success") {
        t.up()
    } else {
        Style::new().fg(t.warn)
    }
}

pub(super) fn price_band(i: &Ipo) -> String {
    if i.max_price <= 0.0 {
        String::new()
    } else if i.min_price > 0.0 && (i.min_price - i.max_price).abs() > f64::EPSILON {
        format!("{}-{}", out::money(i.min_price, 0), out::money(i.max_price, 0))
    } else {
        out::money(i.max_price, 0)
    }
}

pub(super) fn subs(x: f64) -> String {
    if x <= 0.0 {
        String::new()
    } else if x >= 100.0 {
        format!("{x:.0}x")
    } else {
        format!("{x:.2}x")
    }
}

fn ipo_cols(width: u16) -> Vec<Col<L>> {
    fit(
        vec![
            col(L::Sym, "INSTRUMENT", 16, false, 0),
            Col { flex: Some((10, 34)), ..col(L::Name, "NAME", 20, false, 4) },
            col(L::Dates, "DATES", 12, false, 1),
            col(L::Price, "PRICE", 9, true, 2),
            col(L::Min, "MIN AMT", 10, true, 3),
            col(L::Lot, "LOT", 6, true, 5),
            col(L::Subs, "SUBS", 8, true, 6),
            col(L::Listing, "LISTING", 8, false, 7),
            col(L::Status, "STATUS", 10, false, 0),
        ],
        width,
    )
}

fn app_cols(width: u16) -> Vec<Col<A>> {
    fit(
        vec![
            col(A::Sym, "INSTRUMENT", 16, false, 0),
            Col { flex: Some((10, 34)), ..col(A::Name, "NAME", 20, false, 4) },
            col(A::Date, "APPLIED", 11, false, 1),
            col(A::Qty, "QTY", 7, true, 2),
            col(A::Price, "PRICE", 9, true, 3),
            col(A::Amount, "AMOUNT", 11, true, 2),
            col(A::Status, "STATUS", 14, false, 0),
        ],
        width,
    )
}

fn sym_cell(t: &Theme, sym: &str, sme: bool, marker: &str, w: usize) -> Vec<Span<'static>> {
    let tag = if sme { " SME" } else { "" };
    let used = marker.chars().count() + sym.chars().count() + tag.len();
    if used <= w {
        let mut v = vec![Span::styled(marker.to_string(), t.accent()), Span::styled(sym.to_string(), t.bold())];
        if sme {
            v.push(Span::styled(tag.to_string(), Style::new().fg(t.info)));
        }
        v.push(Span::raw(" ".repeat(w - used)));
        v
    } else {
        vec![Span::styled(pad(&format!("{marker}{sym}"), w, false), t.bold())]
    }
}

fn ipo_row(t: &Theme, i: &Ipo, cols: &[Col<L>], selected: bool) -> Line<'static> {
    let mut line: Vec<Span<'static>> = vec![];
    let marker = if selected { "▸ " } else { "  " };
    let mut cells: Vec<Vec<Span<'static>>> = vec![];
    for c in cols {
        let w = c.w as usize;
        let one = |s: String, st: Style| vec![Span::styled(pad(&s, w, c.right), st)];
        cells.push(match c.id {
            L::Sym => sym_cell(t, &i.symbol, i.sme, marker, w),
            L::Name => one(i.name.clone(), Style::new().fg(t.fg)),
            L::Dates => one(ipo::window(&i.bid_start, &i.bid_end), t.muted()),
            L::Price => one(price_band(i), Style::new().fg(t.fg)),
            L::Min => one(if i.max_price > 0.0 { out::money(i.min_amount(), 0) } else { String::new() }, Style::new().fg(t.fg)),
            L::Lot => one(if i.lot > 0 { i.lot.to_string() } else { String::new() }, t.muted()),
            L::Subs => one(subs(i.subscription), if i.subscription >= 1.0 { t.up() } else { t.muted() }),
            L::Listing => one(ipo::date_short(&i.listing), t.muted()),
            L::Status => {
                let mut s = i.status.map(Status::label).unwrap_or("").to_string();
                if i.applied {
                    s.push_str(" ✓");
                }
                one(s, status_style(t, i.status))
            }
        });
    }
    for (n, c) in cells.into_iter().enumerate() {
        if n > 0 {
            line.push(Span::raw(" "));
        }
        line.extend(c);
    }
    Line::from(line)
}

fn app_row(t: &Theme, a: &Application, name: &str, cols: &[Col<A>], selected: bool) -> Line<'static> {
    let status = a.status_text();
    let mut cells: Vec<Span<'static>> = vec![];
    let mut sym: Vec<Span<'static>> = vec![];
    for c in cols {
        let w = c.w as usize;
        let one = |s: String, st: Style| Span::styled(pad(&s, w, c.right), st);
        match c.id {
            A::Sym => sym = sym_cell(t, &a.symbol, false, if selected { "▸ " } else { "  " }, w),
            A::Name => cells.push(one(name.to_string(), Style::new().fg(t.fg))),
            A::Date => cells.push(one(ipo::date_long(&a.time), t.muted())),
            A::Qty => cells.push(one(a.qty.to_string(), Style::new().fg(t.fg))),
            A::Price => cells.push(one(if a.cut_off { format!("{} CO", out::money(a.price, 0)) } else { out::money(a.price, 0) }, Style::new().fg(t.fg))),
            A::Amount => cells.push(one(out::money(a.amount, 0), Style::new().fg(t.fg))),
            A::Status => cells.push(one(status.clone(), app_status_style(t, &status))),
        }
    }
    // Spans in column order: the instrument cell is first when present.
    let mut line: Vec<Span<'static>> = vec![];
    let mut rest = cells.into_iter();
    for (n, c) in cols.iter().enumerate() {
        if n > 0 {
            line.push(Span::raw(" "));
        }
        if c.id == A::Sym {
            line.append(&mut sym);
        } else if let Some(s) = rest.next() {
            line.push(s);
        }
    }
    Line::from(line)
}

fn ago(at: Option<std::time::Instant>) -> String {
    match at {
        Some(t) => {
            let s = t.elapsed().as_secs();
            if s < 60 { format!("{s}s ago") } else { format!("{}m ago", s / 60) }
        }
        None => String::new(),
    }
}

impl IpoView {
    pub(super) fn draw(&mut self, f: &mut Frame, area: Rect, cx: &Cx) {
        let [top, bottom] = self.board.split(0, area);
        let rects = self.board.zoomed(area, [top, bottom]);
        self.pane_rects = rects;
        self.list_body = Rect::ZERO;
        self.app_body = Rect::ZERO;
        self.chips.clear();
        if rects[0].width > 0 && rects[0].height > 0 {
            self.draw_list(f, rects[0], cx);
        }
        if rects[1].width > 0 && rects[1].height > 0 {
            self.draw_apps(f, rects[1], cx);
        }
        self.board.render_dividers(f, cx);
    }

    fn pane_note(&self, pane: Pane, note: String) -> String {
        match (self.board.mode_hint(), self.pane() == pane) {
            (Some(h), true) => h.to_string(),
            _ => note,
        }
    }

    /// Message for an empty pane: sign-in prompt, loading, or the error.
    fn placeholder(&self, f: &mut Frame, inner: Rect, cx: &Cx) -> bool {
        let t = &cx.theme;
        if cx.account.is_none() || self.signed_out {
            widgets::empty(f, inner, t, "Sign in to see IPOs and your applications (run `pf login`)");
            return true;
        }
        if self.data.is_none() {
            match &self.error {
                Some(e) => widgets::empty(f, inner, t, &format!("{e} · r retry")),
                None => widgets::loading(f, inner, cx, "Loading IPOs"),
            }
            return true;
        }
        false
    }

    fn draw_list(&mut self, f: &mut Frame, area: Rect, cx: &Cx) {
        let t = &cx.theme;
        let focused = self.board.is_focused(0);
        let note = if self.data.is_some() {
            format!("{} open · {} upcoming · {}", self.count(Section::Open), self.count(Section::Upcoming), ago(self.last_ok))
        } else {
            String::new()
        };
        let block = widgets::panel_note(t, "IPO", self.pane_note(Pane::List, note), focused);
        let inner = block.inner(area);
        f.render_widget(block, area);
        if inner.width == 0 || inner.height == 0 || self.placeholder(f, inner, cx) {
            return;
        }
        // Section chips.
        let mut x = inner.x;
        let mut spans = vec![];
        for s in Section::ALL {
            let label = format!(" {} {} ", s.label(), self.count(s));
            let w = label.chars().count() as u16;
            if x + w > inner.x + inner.width {
                break;
            }
            self.chips.push((Rect { x, y: inner.y, width: w, height: 1 }, s));
            let st = if s == self.section { Style::new().fg(t.on_accent).bg(t.accent).add_modifier(Modifier::BOLD) } else { t.muted() };
            spans.push(Span::styled(label, st));
            spans.push(Span::raw(" "));
            x += w + 1;
        }
        f.render_widget(Paragraph::new(Line::from(spans)), Rect { height: 1, ..inner });
        if inner.height < 3 {
            return;
        }
        let cols = ipo_cols(inner.width);
        f.render_widget(Paragraph::new(header_line(&cols)).style(t.header()), Rect { y: inner.y + 1, height: 1, ..inner });
        let body = Rect { y: inner.y + 2, height: inner.height - 2, ..inner };
        self.list_body = body;
        self.list_page = body.height as usize;
        let vis = self.visible();
        if vis.is_empty() {
            widgets::empty(f, body, t, &format!("No {} IPOs", self.section.label().to_lowercase()));
            return;
        }
        self.sel = self.sel.min(vis.len() - 1);
        self.top = scroll_top(self.top, self.sel, vis.len(), body.height as usize);
        let Some(d) = self.data.as_ref() else { return };
        for (row, n) in vis.iter().skip(self.top).take(body.height as usize).enumerate() {
            let idx = self.top + row;
            let line = ipo_row(t, &d.ipos[*n], &cols, idx == self.sel);
            let style = if idx == self.sel { if focused { t.selected() } else { Style::new().bg(t.surface2) } } else { Style::new() };
            f.render_widget(Paragraph::new(line).style(style), Rect { y: body.y + row as u16, height: 1, ..body });
        }
    }

    fn draw_apps(&mut self, f: &mut Frame, area: Rect, cx: &Cx) {
        let t = &cx.theme;
        let focused = self.board.is_focused(1);
        let n = self.data.as_ref().map_or(0, |d| d.apps.len());
        let note = if self.data.is_some() { format!("{n} {}", if n == 1 { "application" } else { "applications" }) } else { String::new() };
        let block = widgets::panel_note(t, "IPO applications", self.pane_note(Pane::Apps, note), focused);
        let inner = block.inner(area);
        f.render_widget(block, area);
        if inner.width == 0 || inner.height == 0 || self.placeholder(f, inner, cx) {
            return;
        }
        let Some(d) = self.data.as_ref() else { return };
        if let Some(e) = &d.apps_err {
            widgets::empty(f, inner, t, &format!("Could not read applications: {e}"));
            return;
        }
        if d.apps.is_empty() {
            widgets::empty(f, inner, t, "No IPO applications");
            return;
        }
        let cols = app_cols(inner.width);
        f.render_widget(Paragraph::new(header_line(&cols)).style(t.header()), Rect { height: 1, ..inner });
        if inner.height < 2 {
            return;
        }
        let body = Rect { y: inner.y + 1, height: inner.height - 1, ..inner };
        self.app_body = body;
        self.app_page = body.height as usize;
        self.asel = self.asel.min(d.apps.len() - 1);
        self.atop = scroll_top(self.atop, self.asel, d.apps.len(), body.height as usize);
        for (row, a) in d.apps.iter().skip(self.atop).take(body.height as usize).enumerate() {
            let idx = self.atop + row;
            let name = d.ipos.iter().find(|i| i.symbol == a.symbol).map_or("", |i| i.name.as_str());
            let line = app_row(t, a, name, &cols, idx == self.asel);
            let style = if idx == self.asel { if focused { t.selected() } else { Style::new().bg(t.surface2) } } else { Style::new() };
            f.render_widget(Paragraph::new(line).style(style), Rect { y: body.y + row as u16, height: 1, ..body });
        }
    }
}

/// Column titles shown at `width` (tests).
#[cfg(test)]
pub(super) fn list_titles(width: u16) -> Vec<&'static str> {
    ipo_cols(width).iter().map(|c| c.title).collect()
}
