//! "Open orders" pane: today's working orders for every symbol, or only the selected one (`f`). Read only: it
//! lists the pending book through `App::orders` and refreshes on order pushes and on `r`.

use super::quote::{lpad, rpad};
use crate::cmd_account::order_time;
use crate::instruments::{self, Instrument};
use crate::tui::core::{Cx, JobDone, Ws};
use crate::tui::widgets::{self, price};
use crate::util::{Row, ist_time, num, s};
use crate::wire;
use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyEvent};
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

const OWNER: &str = "market";

/// Open (not finished) orders from the pending book, newest first, one row per order leg.
pub fn open_rows(rows: Vec<Row>) -> Vec<Row> {
    let mut seen = std::collections::HashSet::new();
    let mut out: Vec<Row> = rows
        .into_iter()
        .filter(|r| !wire::is_terminal(&s(r.get("orderStatus"))))
        .filter(|r| seen.insert((s(r.get("omsOrderId")), s(r.get("legOrderIndicator")))))
        .collect();
    out.sort_by_key(|r| std::cmp::Reverse(order_time(r)));
    out
}

/// Does an order row belong to `inst`? Token first, trading symbol when the row has no token.
pub fn is_for(r: &Row, inst: &Instrument) -> bool {
    let ex = instruments::parse_exchange(r.get("exchange")).map(|e| e.0);
    let token = num(r.get("instrumentToken").or_else(|| r.get("token"))) as u64;
    if token > 0 && ex.is_some() {
        return ex == Some(inst.exchange) && token == inst.token;
    }
    let sym = s(r.get("tradingSymbol"));
    !sym.is_empty() && (sym.eq_ignore_ascii_case(&inst.trading_symbol) || sym.eq_ignore_ascii_case(&inst.symbol))
}

#[derive(Default)]
pub struct OrdersPane {
    rows: Vec<Row>,
    seq: u64,
    inflight: bool,
    /// An order push arrived while a load was running: load once more when it ends.
    again: bool,
    loaded: bool,
    error: Option<String>,
    /// Show only the selected instrument's orders.
    pub scoped: bool,
    sel: usize,
    off: usize,
}

impl OrdersPane {
    pub fn load(&mut self, cx: &mut Cx) {
        if cx.account.is_none() {
            return;
        }
        if self.inflight {
            self.again = true;
            return;
        }
        self.seq += 1;
        self.inflight = true;
        self.again = false;
        cx.jobs.spawn(OWNER, format!("ord:{}", self.seq), |app| Ok(open_rows(app.orders(true)?)));
    }

    /// Replace the rows (tests).
    #[cfg(test)]
    pub fn set_rows(&mut self, rows: Vec<Row>) {
        self.rows = open_rows(rows);
        self.loaded = true;
    }

    pub fn owns(done: &JobDone) -> bool {
        done.tag.starts_with("ord:")
    }

    pub fn on_job(&mut self, done: JobDone, cx: &mut Cx) {
        let seq = done.tag.strip_prefix("ord:").and_then(|n| n.parse::<u64>().ok());
        if seq != Some(self.seq) {
            return;
        }
        self.inflight = false;
        match done.take::<Vec<Row>>() {
            Ok(rows) => {
                self.rows = rows;
                self.loaded = true;
                self.error = None;
            }
            Err(e) => self.error = Some(e.to_string()),
        }
        if self.again {
            self.load(cx);
        }
    }

    /// Order and trade pushes change the open book.
    pub fn on_user(&mut self, kind: &str, cx: &mut Cx) {
        if kind == "order" || kind == "trade" {
            self.load(cx);
        }
    }

    fn shown<'a>(&'a self, inst: Option<&Instrument>) -> Vec<&'a Row> {
        match (self.scoped, inst) {
            (true, Some(i)) => self.rows.iter().filter(|r| is_for(r, i)).collect(),
            _ => self.rows.iter().collect(),
        }
    }

    pub fn count(&self, inst: Option<&Instrument>) -> usize {
        self.shown(inst).len()
    }

    fn step(&mut self, d: isize, inst: Option<&Instrument>) {
        let n = self.count(inst);
        self.sel = (self.sel as isize + d).clamp(0, n.saturating_sub(1) as isize) as usize;
    }

    /// Keys for the focused pane. True when used.
    pub fn on_key(&mut self, key: KeyEvent, inst: Option<&Instrument>, cx: &mut Cx) -> bool {
        match key.code {
            KeyCode::Up | KeyCode::Char('k') => self.step(-1, inst),
            KeyCode::Down | KeyCode::Char('j') => self.step(1, inst),
            KeyCode::PageUp => self.step(-5, inst),
            KeyCode::PageDown => self.step(5, inst),
            KeyCode::Home | KeyCode::Char('g') => self.sel = 0,
            KeyCode::End | KeyCode::Char('G') => self.step(isize::MAX / 2, inst),
            KeyCode::Char('f') => {
                self.scoped = !self.scoped;
                self.sel = 0;
                self.off = 0;
            }
            KeyCode::Enter => cx.goto(Ws::Orders, None),
            _ => return false,
        }
        true
    }

    pub fn scroll(&mut self, d: isize, inst: Option<&Instrument>) {
        self.step(d, inst);
    }

    pub fn render(&mut self, f: &mut Frame, area: Rect, cx: &Cx, inst: Option<&Instrument>, focused: bool) {
        let t = &cx.theme;
        let n = self.count(inst);
        let scope = match (self.scoped, inst) {
            (true, Some(i)) => format!(" · {}", i.label()),
            _ => String::new(),
        };
        let title = format!("Open orders{scope}");
        let note = if self.inflight && !self.loaded { format!("{} loading", widgets::spinner(cx.frame)) } else { format!("{n} open") };
        let b = widgets::panel_note(t, &title, note, focused);
        let inner = b.inner(area);
        f.render_widget(b, area);
        if inner.height == 0 || inner.width < 16 {
            return;
        }
        if cx.account.is_none() {
            widgets::empty(f, inner, t, "Sign in to see orders");
            return;
        }
        if let (Some(e), false) = (&self.error, self.loaded) {
            widgets::empty(f, inner, t, &format!("Could not load orders: {e}"));
            return;
        }
        if !self.loaded {
            widgets::loading(f, inner, cx, "Loading orders…");
            return;
        }
        if n == 0 {
            let msg = if self.scoped && inst.is_some() { "No open orders for this symbol" } else { "No open orders" };
            widgets::empty(f, inner, t, msg);
            return;
        }
        let w = inner.width as usize;
        // Columns: side 4, qty 9, price 10, status 9 (wide), time 5 (wider), symbol takes the rest.
        let show_status = w >= 46;
        let show_time = w >= 56;
        let (wq, wp, ws, wt) = (9usize, 10usize, if show_status { 9 } else { 0 }, if show_time { 5 } else { 0 });
        let fixed = 4 + wq + wp + ws + wt + 3 + usize::from(show_status) + usize::from(show_time);
        let sym_w = w.saturating_sub(fixed).max(4);
        let mut h = format!("{} {} {} {}", lpad("SIDE", 4), lpad("SYMBOL", sym_w), rpad("QTY", wq), rpad("PRICE", wp));
        if show_status {
            h.push_str(&format!(" {}", lpad("STATUS", ws)));
        }
        if show_time {
            h.push_str(&format!(" {}", rpad("TIME", wt)));
        }
        f.render_widget(Paragraph::new(Span::styled(lpad(&h, w), t.header())), Rect { height: 1, ..inner });
        let rows_h = inner.height as usize - 1;
        self.sel = self.sel.min(n.saturating_sub(1));
        if self.sel < self.off {
            self.off = self.sel;
        } else if rows_h > 0 && self.sel >= self.off + rows_h {
            self.off = self.sel + 1 - rows_h;
        }
        let list = self.shown(inst);
        let lines: Vec<Line> = list
            .iter()
            .enumerate()
            .skip(self.off)
            .take(rows_h)
            .map(|(i, r)| {
                let line = order_line(cx, r, sym_w, (wq, wp, ws, wt));
                if focused && i == self.sel { line.style(t.selected()) } else { line }
            })
            .collect();
        f.render_widget(Paragraph::new(lines), Rect { y: inner.y + 1, height: inner.height - 1, ..inner });
    }
}

fn order_line(cx: &Cx, r: &Row, sym_w: usize, (wq, wp, ws, wt): (usize, usize, usize, usize)) -> Line<'static> {
    let t = &cx.theme;
    let side = s(r.get("orderSide").or_else(|| r.get("transactionType")));
    let sell = side.eq_ignore_ascii_case("SELL");
    let side_style = Style::new().fg(if sell { t.sell } else { t.buy });
    let qty = num(r.get("quantity"));
    let filled = num(r.get("filledQuantity"));
    let qty_txt = if filled > 0.0 { format!("{}/{}", filled as i64, qty as i64) } else { format!("{}", qty as i64) };
    let (lim, trig) = (num(r.get("price")), num(r.get("triggerPrice")));
    let px = if lim > 0.0 {
        price(lim, 0.05)
    } else if trig > 0.0 {
        format!("@{}", price(trig, 0.05))
    } else {
        "MKT".to_string()
    };
    let mut spans = vec![
        Span::styled(lpad(if sell { "SELL" } else { "BUY" }, 4), side_style),
        Span::raw(" "),
        Span::styled(lpad(&s(r.get("tradingSymbol")), sym_w), t.bold()),
        Span::raw(" "),
        Span::styled(rpad(&qty_txt, wq), t.base()),
        Span::raw(" "),
        Span::styled(rpad(&px, wp), t.base()),
    ];
    if ws > 0 {
        spans.push(Span::styled(format!(" {}", lpad(&wire::status_label(&s(r.get("orderStatus"))), ws)), t.muted()));
    }
    if wt > 0 {
        let ms = order_time(r);
        let tm = if ms > 0 { ist_time(ms).chars().take(5).collect::<String>() } else { "–".into() };
        spans.push(Span::styled(format!(" {}", rpad(&tm, wt)), t.faint()));
    }
    Line::from(spans)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::widgets::{snapshot, test_cx};
    use serde_json::json;

    pub fn row(id: &str, sym: &str, side: &str, status: &str, token: u64, t: i64) -> Row {
        json!({"omsOrderId": id, "tradingSymbol": sym, "orderSide": side, "orderStatus": status, "exchange": "NSE", "instrumentToken": token,
               "quantity": 10, "filledQuantity": 0, "price": 1284.5, "exchangeTime": t})
        .as_object()
        .cloned()
        .unwrap()
    }

    #[test]
    fn open_rows_drops_finished_dedupes_and_sorts() {
        let rows = vec![
            row("1", "A", "BUY", "CONFIRMED", 1, 1_700_000_000_000),
            row("2", "B", "SELL", "COMPLETE", 2, 1_700_000_100_000),
            row("3", "C", "SELL", "CONFIRMED", 3, 1_700_000_200_000),
            row("1", "A", "BUY", "CONFIRMED", 1, 1_700_000_000_000),
        ];
        let out = open_rows(rows);
        let ids: Vec<String> = out.iter().map(|r| s(r.get("omsOrderId"))).collect();
        assert_eq!(ids, ["3", "1"]);
    }

    #[test]
    fn scope_matches_token_then_symbol() {
        let mut i = crate::tui::market::index_inst("TCS", instruments::NSE, 11536);
        i.trading_symbol = "TCS-EQ".into();
        assert!(is_for(&row("1", "TCS-EQ", "BUY", "CONFIRMED", 11536, 0), &i));
        assert!(!is_for(&row("1", "TCS-EQ", "BUY", "CONFIRMED", 999, 0), &i));
        let mut r = row("1", "tcs-eq", "BUY", "CONFIRMED", 0, 0);
        r.remove("instrumentToken");
        assert!(is_for(&r, &i));
    }

    #[test]
    fn renders_rows_and_empty_states() {
        let mut cx = test_cx();
        cx.account = Some(crate::tui::core::Account { client_id: "AB1234".into(), name: "TEST USER".into(), profile: "default".into(), read_only: true });
        let mut p = OrdersPane::default();
        let snap = |p: &mut OrdersPane, cx: &Cx, w, h| snapshot(w, h, |f| p.render(f, Rect::new(0, 0, w, h), cx, None, true));
        assert!(snap(&mut p, &cx, 60, 8).contains("Loading orders"));
        p.loaded = true;
        assert!(snap(&mut p, &cx, 60, 8).contains("No open orders"));
        p.rows = open_rows(vec![
            row("1", "RELIANCE-EQ", "BUY", "CONFIRMED", 2885, 1_700_000_000_000),
            row("2", "TCS-EQ", "SELL", "CONFIRMED", 11536, 1_700_000_100_000),
        ]);
        let s = snap(&mut p, &cx, 60, 8);
        for needle in ["Open orders", "2 open", "RELIANCE-EQ", "SELL", "BUY", "1,284.50", "OPEN"] {
            assert!(s.contains(needle), "missing {needle}\n{s}");
        }
        let s = snap(&mut p, &cx, 20, 3);
        assert!(!s.is_empty());
    }
}
