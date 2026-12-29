//! Drawing for the Orders workspace: tab strip, the responsive tables and the detail pane.

use super::OrdersView;
use super::model::{FLASH_MS, Flash, GttRow, OrdRow, Tab, dist_pct, gtt_state, timeline};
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

impl OrdersView {
    pub(super) fn draw(&mut self, f: &mut Frame, area: Rect, cx: &Cx) {
        enum Pane {
            Right(u16),
            Bottom(u16),
            Hidden,
        }
        let pane = if area.width >= 150 {
            Pane::Right(50)
        } else if area.height >= 30 && area.width >= 90 {
            Pane::Bottom(13)
        } else {
            Pane::Hidden
        };
        self.detail_rect = Rect::default();
        if matches!(pane, Pane::Hidden) && self.detail_focus && self.len() > 0 {
            self.tab_rects.clear();
            self.body = Rect::default();
            self.draw_detail(f, area, cx, true);
            return;
        }
        let (list, det) = match pane {
            Pane::Right(w) => {
                let [l, r] = Layout::horizontal([Constraint::Min(40), Constraint::Length(w)]).areas(area);
                (l, Some(r))
            }
            Pane::Bottom(h) => {
                let [l, b] = Layout::vertical([Constraint::Min(8), Constraint::Length(h)]).areas(area);
                (l, Some(b))
            }
            Pane::Hidden => (area, None),
        };
        self.draw_list(f, list, cx);
        if let Some(d) = det {
            self.detail_rect = d;
            self.draw_detail(f, d, cx, self.detail_focus);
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

    fn draw_list(&mut self, f: &mut Frame, area: Rect, cx: &Cx) {
        let t = &cx.theme;
        let block = widgets::panel_note(t, "Orders", self.note(cx), !self.detail_focus);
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
            let msg = match (&self.gtt_err, self.tab) {
                (Some(e), Tab::Gtt) => format!("GTT orders unavailable: {e}"),
                _ => self.tab.empty_msg().to_string(),
            };
            return widgets::empty(f, rest, t, &msg);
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
        let mut top = self.top[ti].min(n.saturating_sub(h));
        if sel < top {
            top = sel;
        } else if sel >= top + h {
            top = sel + 1 - h;
        }
        self.top[ti] = top;

        let (cols, lines) = if self.tab == Tab::Gtt {
            let cols = fit_cols(self.gtt_cols(), rest.width);
            let lines: Vec<Line> = self.gtts.iter().enumerate().skip(top).take(h).map(|(i, g)| self.gtt_line(cx, &cols, g, i == sel)).collect();
            (cols, lines)
        } else {
            let vis = self.visible();
            let rows: Vec<&OrdRow> = vis.iter().filter_map(|i| self.orders.get(*i)).collect();
            let cols = fit_cols(self.order_cols(&rows), rest.width);
            let qw = self.qty_text_w(&rows);
            let lines: Vec<Line> = rows.iter().enumerate().skip(top).take(h).map(|(i, r)| self.order_line(cx, &cols, r, i == sel, qw)).collect();
            (cols, lines)
        };
        // Header.
        let mut hs = vec![];
        for (i, c) in cols.iter().enumerate() {
            if i > 0 {
                hs.push(Span::raw(" "));
            }
            hs.push(Span::raw(pad(c.title, c.w as usize, c.right)));
        }
        f.render_widget(Paragraph::new(Line::from(hs)).style(t.header()), Rect { height: 1, ..rest });
        for (i, l) in lines.into_iter().enumerate() {
            f.render_widget(Paragraph::new(l), Rect { y: body.y + i as u16, height: 1, ..body });
        }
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
            col(C::Time, "TIME", 8, false, 1),
            col(C::Side, "SIDE", 6, false, 1),
            col(C::Sym, "SYMBOL", 14, false, 0),
            col(C::Prod, "PROD", 5, false, 6),
            col(C::Type, "TYPE", 10, false, 4),
            col(C::Qty, "FILLED/QTY", (qw + 5).max(10), true, 2),
            col(C::Price, "PRICE", nw, true, 2),
            col(C::Trig, "TRIGGER", nw, true, 5),
            col(C::Avg, "AVG", nw, true, 3),
            col(C::Status, "STATUS", 16, false, 1),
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
            col(C::Created, "CREATED", 11, false, 4),
            col(C::Kind, "TYPE", 6, false, 3),
            col(C::Side, "SIDE", 6, false, 1),
            col(C::Sym, "SYMBOL", 14, false, 0),
            col(C::Fill, "QTY", 7, true, 2),
            col(C::Trig, "TRIGGER", 10, true, 1),
            col(C::Dist, "VS LTP", 7, true, 1),
        ];
        if any_oco {
            v.push(col(C::SlTrig, "SL TRIG", 10, true, 5));
            v.push(col(C::SlDist, "VS LTP", 7, true, 5));
        }
        v.push(col(C::Ltp, "LTP", 10, true, 6));
        v.push(col(C::Status, "STATUS", 11, false, 1));
        v.push(col(C::Id, "GTT ID", 12, false, 7));
        v
    }

    fn gtt_line(&self, cx: &Cx, cols: &[Col], g: &GttRow, selected: bool) -> Line<'static> {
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
        if selected { line.style(t.selected()) } else { line }
    }

    /* ------------------------------------------------------------ detail pane */

    fn draw_detail(&mut self, f: &mut Frame, area: Rect, cx: &Cx, focused: bool) {
        let t = &cx.theme;
        let title = if self.tab == Tab::Gtt { "GTT detail" } else { "Order detail" };
        let note = if focused { "Esc back · j/k scroll".to_string() } else { "Enter to focus".to_string() };
        let block = widgets::panel_note(t, title, note, focused);
        let inner = block.inner(area);
        f.render_widget(block, area);
        if inner.height == 0 || inner.width < 10 {
            return;
        }
        let lines = if let Some(o) = self.current_order() {
            self.order_detail(cx, o, inner.width as usize)
        } else if let Some(g) = self.current_gtt() {
            self.gtt_detail(cx, g)
        } else {
            return widgets::empty(f, inner, t, "Select a row to see its details");
        };
        let max = lines.len().saturating_sub(inner.height as usize) as u16;
        self.detail_scroll = self.detail_scroll.min(max);
        f.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }).scroll((self.detail_scroll, 0)), inner);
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

    fn gtt_detail(&self, cx: &Cx, g: &GttRow) -> Vec<Line<'static>> {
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
