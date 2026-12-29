//! Drawing for the Orders workspace: tab strip, the responsive tables and the detail pane.

use super::model::{FLASH_MS, Flash, GttRow, OrdRow, Tab, dist_pct, gtt_state, timeline};
use super::{OrdersView, Pane};
use crate::alerts::Alert;
use crate::out;
use crate::tui::core::Cx;
use crate::tui::theme::Theme;
use crate::tui::widgets;
use crate::util::ist_time;
use crate::wire;
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Paragraph, Wrap};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum C {
    Time,
    Side,
    Sym,
    Prod,
    Type,
    Qty,
    Fill,
    Price,
    Trig,
    Avg,
    Status,
    Id,
    Value,
    TradeId,
    Created,
    Kind,
    Dist,
    SlTrig,
    SlDist,
    Ltp,
    Cond,
    Expiry,
    Note,
    Freq,
}

#[derive(Clone, Copy, Debug)]
struct Col {
    c: C,
    title: &'static str,
    w: u16,
    right: bool,
    /// Higher = dropped first when the table is too narrow.
    prio: u8,
}

fn col(c: C, title: &'static str, w: u16, right: bool, prio: u8) -> Col {
    Col { c, title, w, right, prio }
}

/// Drop the least important columns until the rest fit; the symbol column then takes any spare width.
fn fit_cols(mut cols: Vec<Col>, avail: u16) -> Vec<Col> {
    let total = |c: &[Col]| c.iter().map(|x| x.w as usize + 1).sum::<usize>().saturating_sub(1);
    while total(&cols) > avail as usize && cols.len() > 1 {
        let worst = cols.iter().enumerate().max_by_key(|(i, c)| (c.prio, *i)).map(|(i, _)| i).unwrap_or(0);
        cols.remove(worst);
    }
    let spare = (avail as usize).saturating_sub(total(&cols)).min(14) as u16;
    if let Some(sym) = cols.iter_mut().find(|c| c.c == C::Sym) {
        sym.w += spare;
    }
    cols
}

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

fn px(n: f64, inst: Option<&crate::instruments::Instrument>) -> String {
    match inst {
        Some(i) if i.tick_size > 0.0 => out::price(n, i.tick_size),
        _ => out::money(n, 2),
    }
}

fn state_style(t: &Theme, state: &str) -> Style {
    match state {
        "filled" => t.up(),
        "rejected" => t.down(),
        "cancelled" => t.muted(),
        "inactive" => Style::new().fg(t.warn),
        _ => Style::new().fg(t.info),
    }
}

fn flash_bg(t: &Theme, f: Flash) -> Style {
    Style::new().bg(match f {
        Flash::Good => t.flash_up,
        Flash::Bad => t.flash_down,
        Flash::Neutral => t.surface2,
    })
}

fn mini_bar(t: &Theme, frac: f64, w: usize, st: Style) -> Vec<Span<'static>> {
    let mut on = (frac * w as f64).round() as usize;
    if on == 0 && frac > 0.0 {
        on = 1;
    }
    let on = on.min(w);
    vec![Span::styled("█".repeat(on), st), Span::styled("░".repeat(w - on), t.faint())]
}

fn badge(t: &Theme, side: i8, w: usize) -> Span<'static> {
    let text = if side > 0 { " BUY " } else { " SELL " };
    Span::styled(pad(text, w, false), Style::new().fg(t.on_accent).bg(if side > 0 { t.buy } else { t.sell }).add_modifier(Modifier::BOLD))
}

fn sym_spans(t: &Theme, sym: &str, ex: &str, w: usize) -> Vec<Span<'static>> {
    let sym = sym.trim_end_matches("-EQ");
    let n = sym.chars().count();
    if !ex.is_empty() && n + 1 + ex.chars().count() <= w {
        let used = n + 1 + ex.chars().count();
        vec![Span::styled(sym.to_string(), t.bold()), Span::styled(format!(" {ex}{}", " ".repeat(w - used)), t.muted())]
    } else {
        vec![Span::styled(pad(sym, w, false), t.bold())]
    }
}

fn dist_span(t: &Theme, d: Option<f64>, w: usize) -> Span<'static> {
    match d {
        Some(d) => Span::styled(pad(&format!("{d:+.1}%"), w, true), if d.abs() < 0.5 { Style::new().fg(t.warn) } else { t.muted() }),
        None => Span::styled(pad("", w, true), t.muted()),
    }
}

/// Header row plus body lines, below the tab strip or the pane border.
fn render_table(f: &mut Frame, t: &Theme, rest: Rect, cols: &[Col], lines: Vec<Line<'static>>) {
    let mut hs = vec![];
    for (i, c) in cols.iter().enumerate() {
        if i > 0 {
            hs.push(Span::raw(" "));
        }
        hs.push(Span::raw(pad(c.title, c.w as usize, c.right)));
    }
    f.render_widget(Paragraph::new(Line::from(hs)).style(t.header()), Rect { height: 1, ..rest });
    for (i, l) in lines.into_iter().enumerate() {
        f.render_widget(Paragraph::new(l), Rect { y: rest.y + 1 + i as u16, height: 1, ..rest });
    }
}

/// First visible row so that `sel` stays on screen.
fn scroll_top(top: usize, sel: usize, n: usize, h: usize) -> usize {
    let mut top = top.min(n.saturating_sub(h));
    if sel < top {
        top = sel;
    } else if h > 0 && sel >= top + h {
        top = sel + 1 - h;
    }
    top
}

fn lines_scrolled(f: &mut Frame, inner: Rect, lines: Vec<Line<'static>>, scroll: &mut u16) {
    let max = lines.len().saturating_sub(inner.height as usize) as u16;
    *scroll = (*scroll).min(max);
    f.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }).scroll((*scroll, 0)), inner);
}

impl OrdersView {
    pub(super) fn draw(&mut self, f: &mut Frame, area: Rect, cx: &Cx) {
        let [left, right] = self.board.split(0, area);
        let [gtt, alerts] = self.board.split(1, right);
        let rects = self.board.zoomed(area, [left, gtt, alerts]);
        self.pane_rects = rects;
        self.detail_rect = Rect::default();
        self.tab_rects.clear();
        self.body = Rect::default();
        self.gtt_body = Rect::default();
        self.alert_body = Rect::default();
        if rects[0].width > 0 {
            self.draw_orders(f, rects[0], cx);
        }
        if rects[1].width > 0 {
            self.draw_gtt(f, rects[1], cx);
        }
        if rects[2].width > 0 {
            self.draw_alerts(f, rects[2], cx);
        }
        self.board.render_dividers(f, cx);
    }

    /// Right-hand note of a pane: the divider-mode hint on the focused pane, otherwise `note`.
    fn pane_note(&self, pane: Pane, note: String) -> String {
        match (self.board.mode_hint(), self.pane() == pane) {
            (Some(h), true) => h.to_string(),
            _ => note,
        }
    }

    fn draw_orders(&mut self, f: &mut Frame, area: Rect, cx: &Cx) {
        let focused = self.board.is_focused(0);
        if area.height < 30 && self.detail_focus && self.len() > 0 {
            self.draw_detail(f, area, cx, focused);
            return;
        }
        let (list, det) = if area.height >= 30 && area.width >= 40 && self.len() > 0 {
            let [l, b] = Layout::vertical([Constraint::Min(8), Constraint::Length((area.height * 2 / 5).clamp(13, 20))]).areas(area);
            (l, Some(b))
        } else {
            (area, None)
        };
        self.draw_list(f, list, cx, focused && !self.detail_focus);
        if let Some(d) = det {
            self.detail_rect = d;
            self.draw_detail(f, d, cx, focused && self.detail_focus);
        }
    }

    fn note(&self, cx: &Cx) -> String {
        let mut parts = vec![];
        let n = self.len();
        if n > 0 {
            parts.push(format!("{}/{}", self.sel_idx() + 1, n));
        }
        if self.inflight {
            parts.push(widgets::spinner(cx.frame).to_string());
        } else if let Some(t) = self.last_ok {
            parts.push(format!("updated {}s ago", t.elapsed().as_secs()));
        }
        if cx.feed.is_on() {
            parts.push("live".into());
        }
        if cx.read_only {
            parts.push("read-only".into());
        }
        parts.join(" · ")
    }

    fn draw_list(&mut self, f: &mut Frame, area: Rect, cx: &Cx, focused: bool) {
        let t = &cx.theme;
        let block = widgets::panel_note(t, "Orders", self.pane_note(Pane::Orders, self.note(cx)), focused);
        let inner = block.inner(area);
        f.render_widget(block, area);
        self.tab_rects.clear();
        self.body = Rect::default();
        if inner.height < 2 || inner.width < 12 {
            return;
        }
        // Tab strip.
        let mut x = inner.x;
        let mut spans = vec![];
        for tab in Tab::ALL {
            let label = format!(" {} {} ", tab.label(), self.count(tab));
            let w = label.chars().count() as u16;
            if x + w > inner.x + inner.width {
                break;
            }
            let st = if tab == self.tab { Style::new().fg(t.on_accent).bg(t.accent).add_modifier(Modifier::BOLD) } else { t.muted() };
            spans.push(Span::styled(label, st));
            spans.push(Span::raw(" "));
            self.tab_rects.push((Rect { x, y: inner.y, width: w, height: 1 }, tab));
            x += w + 1;
        }
        f.render_widget(Paragraph::new(Line::from(spans)), Rect { height: 1, ..inner });
        let rest = Rect { y: inner.y + 1, height: inner.height - 1, ..inner };

        if cx.account.is_none() {
            return widgets::empty(f, rest, t, "Not signed in: log in to see your orders");
        }
        if !self.loaded {
            return match &self.error {
                Some(e) => widgets::empty(f, rest, t, &format!("Could not load orders: {e}  (r to retry)")),
                None => widgets::loading(f, rest, cx, "Loading orders"),
            };
        }
        if self.len() == 0 {
            return widgets::empty(f, rest, t, self.tab.empty_msg());
        }
        if rest.height < 2 {
            return;
        }
        let body = Rect { y: rest.y + 1, height: rest.height - 1, ..rest };
        self.body = body;
        let h = body.height as usize;
        self.page = h;
        let ti = self.tab.index();
        let n = self.len();
        let sel = self.sel_idx();
        let top = scroll_top(self.top[ti], sel, n, h);
        self.top[ti] = top;

        let vis = self.visible();
        let rows: Vec<&OrdRow> = vis.iter().filter_map(|i| self.orders.get(*i)).collect();
        let cols = fit_cols(self.order_cols(&rows), rest.width);
        let qw = self.qty_text_w(&rows);
        let lines: Vec<Line> = rows.iter().enumerate().skip(top).take(h).map(|(i, r)| self.order_line(cx, &cols, r, i == sel, qw)).collect();
        render_table(f, t, rest, &cols, lines);
    }

    /* ------------------------------------------------------------ GTT pane */

    fn draw_gtt(&mut self, f: &mut Frame, area: Rect, cx: &Cx) {
        let t = &cx.theme;
        let focused = self.board.is_focused(1);
        let active = self.gtts.iter().filter(|g| gtt_state(&g.status()) == "working").count();
        let note = if self.gtts.is_empty() { String::new() } else { format!("{}/{} · {} active", self.gtt_idx() + 1, self.gtts.len(), active) };
        let block = widgets::panel_note(t, "GTT", self.pane_note(Pane::Gtt, note), focused);
        let inner = block.inner(area);
        f.render_widget(block, area);
        if inner.height < 2 || inner.width < 12 {
            return;
        }
        if cx.account.is_none() {
            return widgets::empty(f, inner, t, "Not signed in");
        }
        if !self.loaded {
            return widgets::loading(f, inner, cx, "Loading GTT orders");
        }
        if let Some(e) = self.gtt_err.as_ref().filter(|_| self.gtts.is_empty()) {
            return widgets::empty(f, inner, t, &format!("GTT orders unavailable: {e}"));
        }
        if self.gtts.is_empty() {
            return widgets::empty(f, inner, t, "No GTT orders");
        }
        if self.gtt_detail
            && let Some(g) = self.current_gtt().cloned()
        {
            let lines = self.gtt_detail_lines(cx, &g);
            let mut sc = self.gtt_scroll;
            lines_scrolled(f, inner, lines, &mut sc);
            self.gtt_scroll = sc;
            return;
        }
        let body = Rect { y: inner.y + 1, height: inner.height - 1, ..inner };
        self.gtt_body = body;
        let h = body.height as usize;
        self.gtt_page = h;
        let sel = self.gtt_idx();
        let top = scroll_top(self.gtop, sel, self.gtts.len(), h);
        self.gtop = top;
        let cols = fit_cols(self.gtt_cols(), inner.width);
        let lines: Vec<Line<'static>> =
            self.gtts.iter().enumerate().skip(top).take(h).map(|(i, g)| self.gtt_line(cx, &cols, g, focused && i == sel, !focused && i == sel)).collect();
        render_table(f, t, inner, &cols, lines);
    }

    /* ------------------------------------------------------------ alerts pane */

    fn draw_alerts(&mut self, f: &mut Frame, area: Rect, cx: &Cx) {
        let t = &cx.theme;
        let focused = self.board.is_focused(2);
        let running = self.alerts.iter().filter(|a| !a.is_paused()).count();
        let note = if self.alerts.is_empty() { String::new() } else { format!("{}/{} · {} running", self.alert_idx() + 1, self.alerts.len(), running) };
        let block = widgets::panel_note(t, "Price alerts", self.pane_note(Pane::Alerts, note), focused);
        let inner = block.inner(area);
        f.render_widget(block, area);
        if inner.height < 2 || inner.width < 12 {
            return;
        }
        if cx.account.is_none() {
            return widgets::empty(f, inner, t, "Not signed in");
        }
        if !self.loaded {
            return widgets::loading(f, inner, cx, "Loading alerts");
        }
        if let Some(e) = self.alert_err.as_ref().filter(|_| self.alerts.is_empty()) {
            return widgets::empty(f, inner, t, &format!("Alerts unavailable: {e}"));
        }
        if self.alerts.is_empty() {
            return widgets::empty(f, inner, t, "No price alerts");
        }
        let body = Rect { y: inner.y + 1, height: inner.height - 1, ..inner };
        self.alert_body = body;
        let h = body.height as usize;
        self.alert_page = h;
        let sel = self.alert_idx();
        let top = scroll_top(self.atop, sel, self.alerts.len(), h);
        self.atop = top;
        let cols = fit_cols(alert_cols(), inner.width);
        let lines: Vec<Line<'static>> =
            self.alerts.iter().enumerate().skip(top).take(h).map(|(i, a)| alert_line(cx, &cols, a, focused && i == sel, !focused && i == sel)).collect();
        render_table(f, t, inner, &cols, lines);
    }

    /* ------------------------------------------------------------ order tables */

    fn qty_text_w(&self, rows: &[&OrdRow]) -> usize {
        let m = rows
            .iter()
            .map(|r| {
                if self.tab == Tab::Trades {
                    out::money(r.filled(), 0).chars().count()
                } else {
                    format!("{}/{}", out::money(r.filled(), 0), out::money(r.qty(), 0)).chars().count()
                }
            })
            .max()
            .unwrap_or(5);
        m.clamp(5, 12)
    }

    fn order_cols(&self, rows: &[&OrdRow]) -> Vec<Col> {
        let qw = self.qty_text_w(rows) as u16;
        let nw = rows
            .iter()
            .flat_map(|r| [r.price(), r.trigger(), r.avg()].into_iter().map(|v| px(v, r.inst.as_ref()).chars().count()))
            .max()
            .unwrap_or(8)
            .clamp(8, 11) as u16;
        if self.tab == Tab::Trades {
            return vec![
                col(C::Time, "TIME", 8, false, 1),
                col(C::Side, "SIDE", 6, false, 1),
                col(C::Sym, "SYMBOL", 14, false, 0),
                col(C::Fill, "QTY", qw.max(5), true, 2),
                col(C::Avg, "PRICE", nw, true, 2),
                col(C::Value, "VALUE", 13, true, 3),
                col(C::Prod, "PROD", 5, false, 5),
                col(C::TradeId, "TRADE / ORDER ID", 16, false, 6),
            ];
        }
        vec![
            col(C::Time, "TIME", 8, false, 3),
            col(C::Side, "SIDE", 6, false, 1),
            col(C::Sym, "SYMBOL", 11, false, 0),
            col(C::Prod, "PROD", 5, false, 6),
            col(C::Type, "TYPE", 10, false, 4),
            col(C::Qty, "FILLED/QTY", (qw + 5).max(10), true, 2),
            col(C::Price, "PRICE", nw, true, 2),
            col(C::Trig, "TRIGGER", nw, true, 5),
            col(C::Avg, "AVG", nw, true, 3),
            col(C::Status, "STATUS", 14, false, 1),
            col(C::Id, "ORDER ID", 16, false, 7),
        ]
    }

    fn order_line(&self, cx: &Cx, cols: &[Col], r: &OrdRow, selected: bool, qw: usize) -> Line<'static> {
        let t = &cx.theme;
        let st = state_style(t, r.state());
        let mut spans: Vec<Span<'static>> = vec![];
        for (i, c) in cols.iter().enumerate() {
            if i > 0 {
                spans.push(Span::raw(" "));
            }
            let w = c.w as usize;
            match c.c {
                C::Time => spans.push(Span::styled(pad(&if r.time_ms() > 0 { ist_time(r.time_ms()) } else { "-".into() }, w, false), t.muted())),
                C::Side => spans.push(badge(t, r.side(), w)),
                C::Sym => spans.extend(sym_spans(t, &r.symbol(), &r.exchange(), w)),
                C::Prod => spans.push(Span::styled(pad(&r.product(), w, false), t.muted())),
                C::Type => {
                    let base = r.type_name();
                    let full = r.type_short();
                    let tag = full.get(base.len()..).unwrap_or("").to_string();
                    let bw = base.chars().count().min(w);
                    spans.push(Span::raw(pad(&base, bw, false)));
                    spans.push(Span::styled(pad(&tag, w - bw, false), Style::new().fg(t.warn)));
                }
                C::Qty => {
                    let txt = format!("{}/{}", out::money(r.filled(), 0), out::money(r.qty(), 0));
                    let tw = w.saturating_sub(5).max(qw.min(w));
                    spans.push(Span::raw(pad(&txt, tw, true)));
                    spans.push(Span::raw(" "));
                    spans.extend(mini_bar(t, r.fill_frac(), w.saturating_sub(tw + 1), st));
                }
                C::Fill => spans.push(Span::raw(pad(&out::money(r.filled(), 0), w, true))),
                C::Price => {
                    let v = if r.is_market() && r.trigger() <= 0.0 {
                        "MKT".to_string()
                    } else if r.price() > 0.0 {
                        px(r.price(), r.inst.as_ref())
                    } else {
                        "MKT".to_string()
                    };
                    spans.push(Span::styled(pad(&v, w, true), if r.is_market() { t.muted() } else { t.base() }));
                }
                C::Trig => spans.push(Span::raw(pad(&if r.trigger() > 0.0 { px(r.trigger(), r.inst.as_ref()) } else { String::new() }, w, true))),
                C::Avg => spans.push(Span::raw(pad(&if r.avg() > 0.0 && r.filled() > 0.0 { px(r.avg(), r.inst.as_ref()) } else { String::new() }, w, true))),
                C::Status => spans.push(Span::styled(pad(&format!("● {}", r.status_text()), w, false), st)),
                C::Id => spans.push(Span::styled(pad(&r.id(), w, false), t.muted())),
                C::Value => spans.push(Span::raw(pad(&out::money(r.value(), 2), w, true))),
                C::TradeId => spans.push(Span::styled(pad(&r.trade_id(), w, false), t.muted())),
                _ => spans.push(Span::raw(" ".repeat(w))),
            }
        }
        let mut line = Line::from(spans);
        if selected {
            line = line.style(t.selected());
        } else if let Some((at, fl)) = r.flash.filter(|(at, _)| at.elapsed().as_millis() < FLASH_MS) {
            let _ = at;
            line = line.style(flash_bg(t, fl));
        }
        line
    }

    /* ------------------------------------------------------------ GTT table */

    fn gtt_cols(&self) -> Vec<Col> {
        let any_oco = self.gtts.iter().any(|g| g.is_oco());
        let mut v = vec![
            col(C::Created, "CREATED", 11, false, 8),
            col(C::Kind, "TYPE", 6, false, 6),
            col(C::Side, "SIDE", 6, false, 3),
            col(C::Sym, "SYMBOL", 10, false, 0),
            col(C::Fill, "QTY", 6, true, 5),
            col(C::Trig, "TRIGGER", 9, true, 1),
            col(C::Dist, "VS LTP", 7, true, 4),
        ];
        if any_oco {
            v.push(col(C::SlTrig, "SL TRIG", 9, true, 2));
            v.push(col(C::SlDist, "VS LTP", 7, true, 7));
        }
        v.push(col(C::Ltp, "LTP", 9, true, 1));
        v.push(col(C::Status, "STATUS", 11, false, 1));
        v.push(col(C::Id, "GTT ID", 12, false, 9));
        v
    }

    fn gtt_line(&self, cx: &Cx, cols: &[Col], g: &GttRow, selected: bool, marked: bool) -> Line<'static> {
        let t = &cx.theme;
        let ltp = g.inst.as_ref().and_then(|i| cx.ltp(i)).filter(|l| *l > 0.0);
        let mut spans: Vec<Span<'static>> = vec![];
        let inst = g.inst.as_ref();
        for (i, c) in cols.iter().enumerate() {
            if i > 0 {
                spans.push(Span::raw(" "));
            }
            let w = c.w as usize;
            match c.c {
                C::Created => spans.push(Span::styled(pad(&g.created_short(), w, false), t.muted())),
                C::Kind => spans.push(Span::styled(pad(g.type_label(), w, false), if g.is_oco() { Style::new().fg(t.accent) } else { t.base() })),
                C::Side => spans.push(badge(t, g.side(), w)),
                C::Sym => spans.extend(sym_spans(t, &g.symbol(), &g.exchange(), w)),
                C::Fill => spans.push(Span::raw(pad(&out::money(g.qty(), 0), w, true))),
                C::Trig => spans.push(Span::raw(pad(&if g.trigger() > 0.0 { px(g.trigger(), inst) } else { String::new() }, w, true))),
                C::Dist => spans.push(dist_span(t, ltp.and_then(|l| dist_pct(g.trigger(), l)), w)),
                C::SlTrig => spans.push(Span::raw(pad(&if g.is_oco() && g.sl_trigger() > 0.0 { px(g.sl_trigger(), inst) } else { String::new() }, w, true))),
                C::SlDist => spans.push(dist_span(t, if g.is_oco() { ltp.and_then(|l| dist_pct(g.sl_trigger(), l)) } else { None }, w)),
                C::Ltp => spans.push(Span::raw(pad(&ltp.map(|l| px(l, inst)).unwrap_or_default(), w, true))),
                C::Status => spans.push(Span::styled(pad(&format!("● {}", g.status().to_ascii_uppercase()), w, false), state_style(t, gtt_state(&g.status())))),
                C::Id => spans.push(Span::styled(pad(&g.id(), w, false), t.muted())),
                _ => spans.push(Span::raw(" ".repeat(w))),
            }
        }
        let line = Line::from(spans);
        if selected {
            line.style(t.selected())
        } else if marked {
            line.style(Style::new().bg(t.surface2))
        } else {
            line
        }
    }

    /* ------------------------------------------------------------ detail pane */

    fn draw_detail(&mut self, f: &mut Frame, area: Rect, cx: &Cx, focused: bool) {
        let t = &cx.theme;
        let note = if focused { "Esc back · j/k scroll".to_string() } else { "Enter to focus".to_string() };
        let block = widgets::panel_note(t, "Order detail", note, focused);
        let inner = block.inner(area);
        f.render_widget(block, area);
        if inner.height == 0 || inner.width < 10 {
            return;
        }
        let Some(o) = self.current_order() else {
            return widgets::empty(f, inner, t, "Select a row to see its details");
        };
        let lines = self.order_detail(cx, o, inner.width as usize);
        let mut sc = self.detail_scroll;
        lines_scrolled(f, inner, lines, &mut sc);
        self.detail_scroll = sc;
    }

    fn order_detail(&self, cx: &Cx, o: &OrdRow, width: usize) -> Vec<Line<'static>> {
        let t = &cx.theme;
        let st = state_style(t, o.state());
        let inst = o.inst.as_ref();
        let mut v: Vec<Line<'static>> = vec![];
        v.push(Line::from(vec![
            badge(t, o.side(), 6),
            Span::raw(" "),
            Span::styled(o.symbol(), t.bold()),
            Span::styled(format!("  {}", o.exchange()), t.muted()),
            Span::raw("  "),
            Span::styled(format!("● {}", o.status_text()), st.add_modifier(Modifier::BOLD)),
        ]));
        v.push(Line::from(Span::styled(format!("{} · {} · {}", o.type_short(), o.product(), s_or(&crate::util::s(o.row.get("validity")), "DAY")), t.muted())));
        let reason = o.reason();
        let raw = o.raw_status();
        if o.state() == "rejected" || wire::is_action_rejected(&raw) || !reason.is_empty() {
            let head = if wire::is_action_rejected(&raw) { wire::status_label(&raw) } else { "Rejected".into() };
            let why = if reason.is_empty() { "Unknown rejection reason".to_string() } else { reason };
            v.push(Line::raw(""));
            v.push(Line::from(vec![Span::styled("▌ ", t.down()), Span::styled(format!("{head}: {why}"), t.down().add_modifier(Modifier::BOLD))]));
        }
        v.push(Line::raw(""));
        let kv = |v: &mut Vec<Line<'static>>, k: &str, val: Vec<Span<'static>>| {
            let mut spans = vec![Span::styled(format!("{k:<12}"), t.muted())];
            spans.extend(val);
            v.push(Line::from(spans));
        };
        let plain = |x: String| vec![Span::raw(x)];
        let mut q = vec![Span::raw(format!("{} / {} filled  ", out::money(o.filled(), 0), out::money(o.qty(), 0)))];
        q.extend(mini_bar(t, o.fill_frac(), 8, st));
        kv(&mut v, "Quantity", q);
        if o.is_open() {
            kv(&mut v, "Pending", plain(out::money(o.pending(), 0)));
        }
        kv(&mut v, "Price", plain(if o.price() > 0.0 { px(o.price(), inst) } else { "Market".into() }));
        if o.trigger() > 0.0 {
            kv(&mut v, "Trigger", plain(px(o.trigger(), inst)));
        }
        if o.avg() > 0.0 && o.filled() > 0.0 {
            kv(&mut v, "Avg price", plain(px(o.avg(), inst)));
            kv(&mut v, "Value", plain(out::money(o.value(), 2)));
        }
        if let Some(l) = inst.and_then(|i| cx.ltp(i)).filter(|l| *l > 0.0) {
            let mut spans = vec![Span::styled(px(l, inst), t.bold())];
            if let Some(d) = dist_pct(o.price(), l).filter(|_| o.price() > 0.0) {
                spans.push(Span::styled(format!("  {:+.2}% to limit", -d), t.muted()));
            }
            kv(&mut v, "LTP", spans);
        } else if o.inst.is_none() {
            kv(&mut v, "LTP", vec![Span::styled("resolving instrument...", t.muted())]);
        }
        kv(&mut v, "Variant", plain(o.variant_long().to_string()));
        if !o.leg_label().is_empty() {
            kv(&mut v, "Leg", plain(o.leg_label().to_string()));
        }
        let idw = width.saturating_sub(12).max(8);
        kv(&mut v, "Order id", plain(pad(&o.id(), idw, false)));
        let ex_id = crate::util::s(o.row.get("exchangeOrderId"));
        if !ex_id.is_empty() {
            kv(&mut v, "Exchange id", plain(pad(&ex_id, idw, false)));
        }
        v.push(Line::raw(""));
        v.push(Line::from(Span::styled("Timeline", t.header())));
        let live = self.history.get(&o.key()).map(Vec::as_slice).unwrap_or(&[]);
        let tl = timeline(o, live);
        if tl.is_empty() {
            v.push(Line::from(Span::styled("No timestamps in the order row", t.muted())));
        }
        for (ms, label) in tl {
            v.push(Line::from(vec![Span::styled(format!("{}  ", if ms > 0 { ist_time(ms) } else { "--:--:--".into() }), t.muted()), Span::raw(label)]));
        }
        v
    }

    fn gtt_detail_lines(&self, cx: &Cx, g: &GttRow) -> Vec<Line<'static>> {
        let t = &cx.theme;
        let inst = g.inst.as_ref();
        let ltp = inst.and_then(|i| cx.ltp(i)).filter(|l| *l > 0.0);
        let mut v: Vec<Line<'static>> = vec![];
        v.push(Line::from(vec![
            badge(t, g.side(), 6),
            Span::raw(" "),
            Span::styled(g.symbol(), t.bold()),
            Span::styled(format!("  {}", g.exchange()), t.muted()),
            Span::raw("  "),
            Span::styled(format!("● {}", g.status().to_ascii_uppercase()), state_style(t, gtt_state(&g.status())).add_modifier(Modifier::BOLD)),
        ]));
        v.push(Line::from(Span::styled(
            format!(
                "{} GTT · {}",
                g.type_label(),
                if g.is_oco() { "stop-loss and target, one cancels the other" } else { "places an order when the trigger is crossed" }
            ),
            t.muted(),
        )));
        if !g.reject().is_empty() {
            v.push(Line::raw(""));
            v.push(Line::from(vec![Span::styled("▌ ", t.down()), Span::styled(format!("Rejected: {}", g.reject()), t.down().add_modifier(Modifier::BOLD))]));
        }
        v.push(Line::raw(""));
        let mut kv = |k: &str, val: String| v.push(Line::from(vec![Span::styled(format!("{k:<12}"), t.muted()), Span::raw(val)]));
        kv("Quantity", out::money(g.qty(), 0));
        let with_dist = |p: f64| match ltp.and_then(|l| dist_pct(p, l)) {
            Some(d) => format!("{}  ({d:+.2}% from LTP)", px(p, inst)),
            None => px(p, inst),
        };
        kv(if g.is_oco() { "Target trig" } else { "Trigger" }, with_dist(g.trigger()));
        kv(if g.is_oco() { "Target price" } else { "Order price" }, if g.price() > 0.0 { px(g.price(), inst) } else { "Market".into() });
        if g.is_oco() {
            kv("SL trigger", with_dist(g.sl_trigger()));
            kv("SL price", if g.sl_price() > 0.0 { px(g.sl_price(), inst) } else { "Market".into() });
        }
        if let Some(l) = ltp {
            kv("LTP", px(l, inst));
        }
        if !g.product().is_empty() {
            kv("Product", g.product());
        }
        let expiry = crate::util::s(g.row.get("expiryTime"));
        if !expiry.is_empty() {
            kv("Expires", expiry);
        }
        kv("Created", crate::util::s(g.row.get("createdAt")));
        kv("Updated", crate::util::s(g.row.get("updatedAt")));
        kv("GTT id", g.id());
        v
    }
}

fn s_or(v: &str, d: &str) -> String {
    if v.trim().is_empty() { d.to_string() } else { v.trim().to_ascii_uppercase() }
}

fn alert_cols() -> Vec<Col> {
    vec![
        col(C::Sym, "SYMBOL", 10, false, 0),
        col(C::Cond, "WHEN", 6, false, 2),
        col(C::Price, "PRICE", 9, true, 1),
        col(C::Ltp, "LTP", 9, true, 3),
        col(C::Dist, "VS LTP", 7, true, 4),
        col(C::Status, "STATUS", 9, false, 1),
        col(C::Freq, "FREQ", 9, false, 6),
        col(C::Expiry, "EXPIRES", 10, false, 7),
        col(C::Note, "NOTE", 16, false, 8),
    ]
}

fn alert_line(cx: &Cx, cols: &[Col], a: &Alert, selected: bool, marked: bool) -> Line<'static> {
    let t = &cx.theme;
    let ltp = a.exchange_code().and_then(|e| cx.tick(e, a.token)).and_then(|k| k.ltp).filter(|l| *l > 0.0);
    let st = match a.status.as_str() {
        "running" => state_style(t, "working"),
        "paused" => state_style(t, "cancelled"),
        "triggered" | "completed" => state_style(t, "filled"),
        _ => t.muted(),
    };
    let mut spans: Vec<Span<'static>> = vec![];
    for (i, c) in cols.iter().enumerate() {
        if i > 0 {
            spans.push(Span::raw(" "));
        }
        let w = c.w as usize;
        match c.c {
            C::Sym => spans.extend(sym_spans(t, &a.symbol, &a.exchange, w)),
            C::Cond => spans.push(Span::raw(pad(
                match a.op() {
                    ">" => "above",
                    "<" => "below",
                    "=" => "equals",
                    _ => "-",
                },
                w,
                false,
            ))),
            C::Price => spans.push(Span::styled(pad(&out::money(a.value, 2), w, true), t.bold())),
            C::Ltp => spans.push(Span::raw(pad(&ltp.map(|l| out::money(l, 2)).unwrap_or_default(), w, true))),
            C::Dist => spans.push(dist_span(t, ltp.and_then(|l| dist_pct(a.value, l)), w)),
            C::Status => spans.push(Span::styled(pad(&format!("● {}", a.status.to_ascii_uppercase()), w, false), st)),
            C::Freq => spans.push(Span::styled(pad(&a.frequency, w, false), t.muted())),
            C::Expiry => spans.push(Span::styled(pad(&if a.expiry > 0 { crate::util::ist_date(a.expiry * 1000) } else { String::new() }, w, false), t.muted())),
            C::Note => spans.push(Span::styled(pad(&a.note, w, false), t.muted())),
            _ => spans.push(Span::raw(" ".repeat(w))),
        }
    }
    let line = Line::from(spans);
    if selected {
        line.style(t.selected())
    } else if marked {
        line.style(Style::new().bg(t.surface2))
    } else {
        line
    }
}
