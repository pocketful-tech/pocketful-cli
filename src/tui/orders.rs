//! Orders workspace: a resizable board of three panes. Orders (left: Open / Executed / All / Trades tabs, detail
//! strip), GTT triggers (top right) and price alerts (bottom right).
//!
//! Data comes from one load job (order books, GTTs, alerts, instrument lookups) that is repeated every 15 s while
//! the workspace is on screen. Live "order" / "trade" pushes update rows in place between polls. Writes go through
//! `cx.confirm` and then a job that sends the planned requests once (never retried).
//!
//! Keys: Tab / Shift-Tab (or a click) move the pane focus; `z` zooms the focused pane, `=` resizes dividers (drag
//! works too). Each pane has its own keys, shown in the status bar.

mod gtt_edit;
mod model;
mod render;
#[cfg(test)]
mod tests;

use crate::alerts::{self, Alert};
use crate::cmd_account::order_time;
use crate::feed::FeedMode;
use crate::instruments::{self, Instrument};
use crate::planner;
use crate::tui::core::{Cx, JobDone, View};
use crate::tui::panes::{Board, Dir, Split};
use crate::util::{Row, num, s};
use crate::wire;
use model::{Event, GttRow, OrdRow, Tab, change_of, gtt_state, merge_frame, row_key};
use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::Rect;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

const OWNER: &str = "orders";
const POLL: Duration = Duration::from_secs(15);
/// New instrument lookups per load (each is one request); the rest resolve on later polls.
const RESOLVE_BUDGET: usize = 12;

/// Result of the load job.
struct Loaded {
    orders: Vec<Row>,
    gtts: Vec<Row>,
    gtt_err: Option<String>,
    alerts: Vec<Alert>,
    alert_err: Option<String>,
    insts: HashMap<(u8, u64), Instrument>,
}

/// Result of a write job.
struct Acted {
    text: String,
}

type InstKey = (u8, u64);

fn inst_key(r: &Row) -> Option<InstKey> {
    let ex = instruments::parse_exchange(r.get("exchange"))?.0;
    let token = num(r.get("instrumentToken").or_else(|| r.get("token"))) as u64;
    (token > 0).then_some((ex, token))
}

/// The three panes, in focus order.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Pane {
    Orders,
    Gtt,
    Alerts,
}

pub struct OrdersView {
    tab: Tab,
    orders: Vec<OrdRow>,
    gtts: Vec<GttRow>,
    alerts: Vec<Alert>,
    insts: HashMap<InstKey, Instrument>,
    loaded: bool,
    inflight: bool,
    seq: u64,
    last_load: Option<Instant>,
    last_ok: Option<Instant>,
    error: Option<String>,
    gtt_err: Option<String>,
    alert_err: Option<String>,
    sel: [usize; 4],
    top: [usize; 4],
    sel_key: [Option<String>; 4],
    gsel: usize,
    gtop: usize,
    gsel_key: Option<String>,
    asel: usize,
    atop: usize,
    asel_key: Option<String>,
    /// The GTT pane shows the selected trigger's detail instead of the table.
    gtt_detail: bool,
    gtt_scroll: u16,
    detail_focus: bool,
    detail_scroll: u16,
    board: Board,
    history: HashMap<String, Vec<Event>>,
    reload_at: Option<Instant>,
    ro: bool,
    last_render: Option<Instant>,
    // Layout from the last render, for the mouse.
    tab_rects: Vec<(Rect, Tab)>,
    body: Rect,
    detail_rect: Rect,
    gtt_body: Rect,
    alert_body: Rect,
    pane_rects: [Rect; 3],
    page: usize,
    gtt_page: usize,
    alert_page: usize,
}

impl Default for OrdersView {
    fn default() -> Self {
        Self::new()
    }
}

impl OrdersView {
    pub fn new() -> Self {
        OrdersView {
            tab: Tab::Open,
            orders: vec![],
            gtts: vec![],
            alerts: vec![],
            insts: HashMap::new(),
            loaded: false,
            inflight: false,
            seq: 0,
            last_load: None,
            last_ok: None,
            error: None,
            gtt_err: None,
            alert_err: None,
            sel: [0; 4],
            top: [0; 4],
            sel_key: Default::default(),
            gsel: 0,
            gtop: 0,
            gsel_key: None,
            asel: 0,
            atop: 0,
            asel_key: None,
            gtt_detail: false,
            gtt_scroll: 0,
            detail_focus: false,
            detail_scroll: 0,
            board: Board::new(3, vec![Split::new("orders.main", Dir::H, 56), Split::new("orders.right", Dir::V, 55)]),
            history: HashMap::new(),
            reload_at: None,
            ro: false,
            last_render: None,
            tab_rects: vec![],
            body: Rect::default(),
            detail_rect: Rect::default(),
            gtt_body: Rect::default(),
            alert_body: Rect::default(),
            pane_rects: [Rect::ZERO; 3],
            page: 10,
            gtt_page: 10,
            alert_page: 10,
        }
    }

    fn pane(&self) -> Pane {
        match self.board.focus {
            1 => Pane::Gtt,
            2 => Pane::Alerts,
            _ => Pane::Orders,
        }
    }

    /* ------------------------------------------------------------ data */

    fn shown(&self) -> bool {
        self.last_render.is_some_and(|t| t.elapsed() < Duration::from_secs(3))
    }

    fn load(&mut self, cx: &mut Cx) {
        if self.inflight || cx.account.is_none() {
            return;
        }
        self.seq += 1;
        self.inflight = true;
        self.last_load = Some(Instant::now());
        self.reload_at = None;
        let known = self.insts.clone();
        cx.jobs.spawn(OWNER, format!("load:{}", self.seq), move |app| {
            let done = app.orders(false)?;
            let pending = app.orders(true)?;
            // A row can be in both books while it changes state: the completed copy wins.
            let mut seen = HashSet::new();
            let mut orders: Vec<Row> = done.into_iter().chain(pending).filter(|r| seen.insert(row_key(r))).collect();
            orders.sort_by_key(|r| std::cmp::Reverse(order_time(r)));
            let (gtts, gtt_err) = match app.gtts() {
                Ok(g) => (g, None),
                Err(e) => (vec![], Some(e.to_string())),
            };
            let (alerts, alert_err) = match alerts::list(app) {
                Ok(a) => (a, None),
                Err(e) => (vec![], Some(e.to_string())),
            };
            // Resolve instruments: open orders and GTTs first, then the rest, a few per load.
            let mut insts = known;
            let mut budget = RESOLVE_BUDGET;
            let inner = |g: &Row| g.get("order").and_then(Value::as_object).cloned().unwrap_or_default();
            let mut cands: Vec<Row> = orders.iter().filter(|r| !wire::is_terminal(&s(r.get("orderStatus")))).cloned().collect();
            cands.extend(gtts.iter().map(inner));
            cands.extend(orders.iter().filter(|r| wire::is_terminal(&s(r.get("orderStatus")))).cloned());
            for r in cands {
                if budget == 0 {
                    break;
                }
                let Some(k) = inst_key(&r) else { continue };
                if insts.contains_key(&k) {
                    continue;
                }
                budget -= 1;
                if let Ok(i) = app.inst_of_row(&r) {
                    insts.insert(k, i);
                }
            }
            Ok(Loaded { orders, gtts, gtt_err, alerts, alert_err, insts })
        });
    }

    fn reload_soon(&mut self) {
        self.reload_at = Some(Instant::now() + Duration::from_millis(600));
    }

    fn apply_loaded(&mut self, l: Loaded, cx: &mut Cx) {
        self.insts.extend(l.insts);
        let first = !self.loaded;
        let old: HashMap<String, OrdRow> = self.orders.drain(..).map(|r| (r.key(), r)).collect();
        let mut out = Vec::with_capacity(l.orders.len());
        for row in l.orders {
            let inst = inst_key(&row).and_then(|k| self.insts.get(&k).cloned());
            let mut r = OrdRow::new(row, inst);
            if let Some(o) = old.get(&r.key()) {
                r.flash = o.flash;
                if r.inst.is_none() {
                    r.inst = o.inst.clone();
                }
                // Changed without a live push (feed down): still tell the user.
                if !first && (!o.raw_status().eq_ignore_ascii_case(&r.raw_status()) || r.filled() > o.filled()) {
                    self.note_change(&mut r, false, &o.raw_status(), o.filled(), cx);
                }
            }
            out.push(r);
        }
        self.orders = out;
        self.gtts = l
            .gtts
            .into_iter()
            .map(|row| {
                let inst = row.get("order").and_then(Value::as_object).and_then(inst_key).and_then(|k| self.insts.get(&k).cloned());
                GttRow::new(row, inst)
            })
            .collect();
        self.gtts.sort_by_key(|g| std::cmp::Reverse(s(g.row.get("createdAt"))));
        self.gtt_err = l.gtt_err;
        self.alerts = l.alerts;
        self.alert_err = l.alert_err;
        self.error = None;
        self.loaded = true;
        self.last_ok = Some(Instant::now());
        self.restore_sel();
        // Live prices for alert instruments too (price vs trigger).
        for a in self.alerts.iter().filter(|a| a.token > 0).take(30) {
            if let Some(ex) = a.exchange_code() {
                cx.feed.sub(ex, a.token, FeedMode::MarketData);
            }
        }
        // Live prices for what matters on screen.
        let mut seen = HashSet::new();
        let open = self.orders.iter().filter(|r| r.is_open()).filter_map(|r| r.inst.as_ref());
        let gtt = self.gtts.iter().filter_map(|g| g.inst.as_ref());
        let rest = self.orders.iter().filter(|r| !r.is_open()).take(20).filter_map(|r| r.inst.as_ref());
        for i in open.chain(gtt).chain(rest).take(60) {
            if seen.insert((i.exchange, i.token)) {
                cx.feed.sub_inst(i, FeedMode::MarketData);
            }
        }
    }

    /// Toast + flash + timeline entry for a status / fill change.
    fn note_change(&mut self, r: &mut OrdRow, is_new: bool, old_status: &str, old_filled: f64, cx: &mut Cx) {
        let ev = Event { ms: crate::util::now_ms(), label: r.status_text(), filled: r.filled() };
        let h = self.history.entry(r.key()).or_default();
        if h.is_empty() && !old_status.is_empty() {
            h.push(Event { ms: r.time_ms().max(0), label: crate::wire::status_label(old_status), filled: old_filled });
        }
        h.push(ev);
        if let Some((level, text, flash)) = change_of(r, is_new, old_status, old_filled) {
            cx.toast(level, text);
            r.flash = Some((Instant::now(), flash));
        }
    }

    fn on_frame(&mut self, kind: &str, payload: &Value, cx: &mut Cx) {
        let (frame, is_order) = wire::parse_order_frame(payload);
        if !is_order {
            if kind == "trade" {
                self.reload_soon();
            }
            return;
        }
        let m = merge_frame(&mut self.orders, frame, crate::util::now_ms());
        let Some(i) = self.orders.iter().position(|r| r.key() == m.key) else { return };
        let mut r = self.orders[i].clone();
        if r.inst.is_none() {
            r.inst = inst_key(&r.row).and_then(|k| self.insts.get(&k).cloned());
            if r.inst.is_none() {
                self.reload_soon();
            }
        }
        self.note_change(&mut r, m.is_new, &m.old_status, m.old_filled, cx);
        if let Some(inst) = &r.inst {
            cx.feed.sub_inst(inst, FeedMode::MarketData);
        }
        self.orders[i] = r;
        if m.is_new || r_is_terminal_change(&m.old_status, &self.orders[i]) {
            self.reload_soon();
        }
        self.restore_sel();
    }

    /* ------------------------------------------------------------ selection */

    /// Indices into `orders` shown on the current tab. The All tab lists open orders first.
    fn visible(&self) -> Vec<usize> {
        let t = self.tab;
        let mut v: Vec<usize> = self.orders.iter().enumerate().filter(|(_, r)| t.takes(r)).map(|(i, _)| i).collect();
        if t == Tab::All {
            v.sort_by_key(|i| !self.orders[*i].is_open());
        }
        v
    }

    fn len(&self) -> usize {
        self.orders.iter().filter(|r| self.tab.takes(r)).count()
    }

    fn count(&self, t: Tab) -> usize {
        self.orders.iter().filter(|r| t.takes(r)).count()
    }

    fn sel_idx(&self) -> usize {
        self.sel[self.tab.index()].min(self.len().saturating_sub(1))
    }

    fn gtt_idx(&self) -> usize {
        self.gsel.min(self.gtts.len().saturating_sub(1))
    }

    fn alert_idx(&self) -> usize {
        self.asel.min(self.alerts.len().saturating_sub(1))
    }

    fn current_order(&self) -> Option<&OrdRow> {
        let v = self.visible();
        v.get(self.sel_idx()).and_then(|i| self.orders.get(*i))
    }

    fn current_gtt(&self) -> Option<&GttRow> {
        self.gtts.get(self.gtt_idx())
    }

    fn current_alert(&self) -> Option<&Alert> {
        self.alerts.get(self.alert_idx())
    }

    fn key_at(&self, tab: Tab, idx: usize) -> Option<String> {
        let mut v: Vec<&OrdRow> = self.orders.iter().filter(|r| tab.takes(r)).collect();
        if tab == Tab::All {
            v.sort_by_key(|r| !r.is_open());
        }
        v.get(idx).map(|r| r.key())
    }

    /// Keep the cursors on the same rows after the lists changed.
    fn restore_sel(&mut self) {
        for t in Tab::ALL {
            let n = t.index();
            let Some(k) = self.sel_key[n].clone() else { continue };
            let mut v: Vec<&OrdRow> = self.orders.iter().filter(|r| t.takes(r)).collect();
            if t == Tab::All {
                v.sort_by_key(|r| !r.is_open());
            }
            if let Some(p) = v.iter().position(|r| r.key() == k) {
                self.sel[n] = p;
            }
        }
        if let Some(p) = self.gsel_key.clone().and_then(|k| self.gtts.iter().position(|g| g.id() == k)) {
            self.gsel = p;
        }
        if let Some(p) = self.asel_key.clone().and_then(|k| self.alerts.iter().position(|a| a.id == k)) {
            self.asel = p;
        }
    }

    fn set_sel(&mut self, idx: usize) {
        let n = self.tab.index();
        let max = self.len().saturating_sub(1);
        let idx = idx.min(max);
        if self.sel[n] != idx {
            self.detail_scroll = 0;
        }
        self.sel[n] = idx;
        self.sel_key[n] = self.key_at(self.tab, idx);
    }

    fn set_gtt_sel(&mut self, idx: usize) {
        let idx = idx.min(self.gtts.len().saturating_sub(1));
        if self.gsel != idx {
            self.gtt_scroll = 0;
        }
        self.gsel = idx;
        self.gsel_key = self.gtts.get(idx).map(|g| g.id());
    }

    fn set_alert_sel(&mut self, idx: usize) {
        let idx = idx.min(self.alerts.len().saturating_sub(1));
        self.asel = idx;
        self.asel_key = self.alerts.get(idx).map(|a| a.id.clone());
    }

    fn mv(&mut self, delta: isize, cx: &mut Cx) {
        let cur = self.sel_idx() as isize;
        let next = (cur + delta).clamp(0, self.len().saturating_sub(1) as isize);
        self.set_sel(next as usize);
        if let Some(i) = self.current_order().and_then(|r| r.inst.clone()) {
            cx.feed.sub_inst(&i, FeedMode::MarketData);
        }
    }

    fn mv_gtt(&mut self, delta: isize, cx: &mut Cx) {
        let next = (self.gtt_idx() as isize + delta).clamp(0, self.gtts.len().saturating_sub(1) as isize);
        self.set_gtt_sel(next as usize);
        if let Some(i) = self.current_gtt().and_then(|g| g.inst.clone()) {
            cx.feed.sub_inst(&i, FeedMode::MarketData);
        }
    }

    fn mv_alert(&mut self, delta: isize) {
        let next = (self.alert_idx() as isize + delta).clamp(0, self.alerts.len().saturating_sub(1) as isize);
        self.set_alert_sel(next as usize);
    }

    fn set_tab(&mut self, t: Tab) {
        if self.tab != t {
            self.tab = t;
            self.detail_scroll = 0;
            self.detail_focus = false;
        }
    }

    /* ------------------------------------------------------------ actions */

    fn client_id(cx: &mut Cx) -> Option<String> {
        let c = cx.account.as_ref().map(|a| a.client_id.clone()).filter(|c| !c.is_empty());
        if c.is_none() {
            cx.warn("Not signed in");
        }
        c
    }

    fn modify(&mut self, cx: &mut Cx) {
        if cx.read_only {
            cx.warn("Profile is read-only: orders cannot be modified");
            return;
        }
        let Some(o) = self.current_order().cloned() else { return };
        if !o.is_open() {
            cx.info("Only open orders can be modified");
            return;
        }
        let Some(inst) = o.inst.clone() else {
            cx.info("Instrument is still loading: try again in a moment");
            self.reload_soon();
            return;
        };
        let t = crate::tui::ticket::Ticket::modify(inst, o.row.clone(), cx);
        cx.open(Box::new(t));
    }

    fn cancel_one(&mut self, cx: &mut Cx) {
        let Some(o) = self.current_order().cloned() else { return };
        if !o.is_open() {
            cx.info("Only open orders can be cancelled");
            return;
        }
        let Some(cid) = Self::client_id(cx) else { return };
        let plans = match planner::plan_cancel(&[&o.row], &cid) {
            Ok(p) => p,
            Err(e) => return cx.err(&e),
        };
        if plans.is_empty() {
            cx.info("Cancel the target leg of a bracket order to exit it");
            return;
        }
        let mut lines = vec![format!("{}  {} {}", o.summary(), o.type_short(), price_line(&o)), format!("{} · order {}", o.product(), o.id())];
        if !o.reason().is_empty() {
            lines.push(o.reason());
        }
        if matches!(o.exec().as_str(), "BO" | "CO") {
            lines.push("Related positions may be squared off.".into());
        }
        let text = format!("Cancel sent: {}", o.summary());
        cx.confirm("Cancel order", lines, false, move |cx| spawn_act(cx, text, plans));
    }

    fn cancel_all(&mut self, cx: &mut Cx) {
        let open: Vec<&OrdRow> = self.orders.iter().filter(|r| r.is_open()).collect();
        if open.is_empty() {
            cx.info("No open orders to cancel");
            return;
        }
        let Some(cid) = Self::client_id(cx) else { return };
        let rows: Vec<&Row> = open.iter().map(|r| &r.row).collect();
        let plans = match planner::plan_cancel(&rows, &cid) {
            Ok(p) => p,
            Err(e) => return cx.err(&e),
        };
        if plans.is_empty() {
            cx.info("Nothing to cancel");
            return;
        }
        let mut lines = vec![format!("{} open order{} will be cancelled:", open.len(), if open.len() == 1 { "" } else { "s" })];
        for r in open.iter().take(6) {
            lines.push(format!("  {}  {}", r.summary(), r.type_short()));
        }
        if open.len() > 6 {
            lines.push(format!("  ... and {} more", open.len() - 6));
        }
        if open.iter().any(|r| matches!(r.exec().as_str(), "BO" | "CO")) {
            lines.push("Bracket / cover orders may square off related positions.".into());
        }
        let text = format!("Cancel sent for {} open order{}", open.len(), if open.len() == 1 { "" } else { "s" });
        cx.confirm("Cancel all open orders", lines, true, move |cx| spawn_act(cx, text, plans));
    }

    fn cancel_gtt(&mut self, cx: &mut Cx) {
        let Some(g) = self.current_gtt().cloned() else { return };
        let Some(cid) = Self::client_id(cx) else { return };
        let plan = planner::plan_cancel_gtt(&g.row, &cid);
        let lines = vec![
            format!("{} {} {} x {}", g.type_label(), if g.side() > 0 { "BUY" } else { "SELL" }, g.symbol(), crate::out::money(g.qty(), 0)),
            format!("Trigger {} · GTT {}", crate::out::money(g.trigger(), 2), g.id()),
        ];
        let text = format!("GTT cancel sent: {}", g.symbol());
        cx.confirm("Cancel GTT", lines, false, move |cx| spawn_act(cx, text, vec![plan]));
    }

    fn modify_gtt(&mut self, cx: &mut Cx) {
        if cx.read_only {
            cx.warn("Profile is read-only: GTT orders cannot be modified");
            return;
        }
        let Some(g) = self.current_gtt().cloned() else { return };
        if gtt_state(&g.status()) != "working" {
            cx.info("Only active GTT orders can be modified");
            return;
        }
        let Some(inst) = g.inst.clone() else {
            cx.info("Instrument is still loading: try again in a moment");
            self.reload_soon();
            return;
        };
        let Some(cid) = Self::client_id(cx) else { return };
        cx.open(Box::new(gtt_edit::GttEdit::new(g, inst, cid)));
    }

    fn alert_action(&mut self, pause: bool, cx: &mut Cx) {
        if cx.read_only {
            cx.warn(if pause { "Profile is read-only: alerts cannot be changed" } else { "Profile is read-only: alerts cannot be deleted" });
            return;
        }
        let Some(a) = self.current_alert().cloned() else { return };
        let Some(cid) = Self::client_id(cx) else { return };
        let what = format!("{} {} {}", a.symbol, a.op(), crate::out::money(a.value, 2));
        if pause {
            let to_pause = !a.is_paused();
            let plan = alerts::plan_pause(&cid, &a.raw_id, to_pause);
            let (title, text) = if to_pause { ("Pause alert", format!("Alert paused: {what}")) } else { ("Resume alert", format!("Alert resumed: {what}")) };
            cx.confirm(title, vec![what, format!("Alert {}", a.id)], false, move |cx| spawn_act(cx, text, vec![plan]));
        } else {
            let plan = alerts::plan_delete(&cid, &a.raw_id);
            let text = format!("Alert deleted: {what}");
            cx.confirm("Delete alert", vec![what, format!("Alert {}", a.id)], true, move |cx| spawn_act(cx, text, vec![plan]));
        }
    }

    fn toggle_detail(&mut self) {
        self.detail_focus = !self.detail_focus;
        self.detail_scroll = 0;
    }
}

impl OrdersView {
    /// Close an open detail view (Esc). True when something was closed.
    fn close_detail(&mut self) -> bool {
        match self.pane() {
            Pane::Orders if self.detail_focus => {
                self.toggle_detail();
                true
            }
            Pane::Gtt if self.gtt_detail => {
                self.gtt_detail = false;
                true
            }
            _ => false,
        }
    }

    fn orders_key(&mut self, key: KeyEvent, cx: &mut Cx) -> bool {
        let page = self.page.max(1) as isize;
        if self.detail_focus {
            match key.code {
                KeyCode::Esc | KeyCode::Enter => self.toggle_detail(),
                KeyCode::Down | KeyCode::Char('j') => self.detail_scroll = self.detail_scroll.saturating_add(1),
                KeyCode::Up | KeyCode::Char('k') => self.detail_scroll = self.detail_scroll.saturating_sub(1),
                KeyCode::PageDown => self.detail_scroll = self.detail_scroll.saturating_add(8),
                KeyCode::PageUp => self.detail_scroll = self.detail_scroll.saturating_sub(8),
                KeyCode::Home | KeyCode::Char('g') => self.detail_scroll = 0,
                KeyCode::Char(']') | KeyCode::Right => self.set_tab(self.tab.next()),
                KeyCode::Char('[') | KeyCode::Left => self.set_tab(self.tab.prev()),
                KeyCode::Char('r') => self.load(cx),
                KeyCode::Char('m') => self.modify(cx),
                KeyCode::Char('x') => self.cancel_one(cx),
                KeyCode::Char('X') => self.cancel_all(cx),
                _ => return false,
            }
            return true;
        }
        match key.code {
            KeyCode::Down | KeyCode::Char('j') => self.mv(1, cx),
            KeyCode::Up | KeyCode::Char('k') => self.mv(-1, cx),
            KeyCode::PageDown => self.mv(page, cx),
            KeyCode::PageUp => self.mv(-page, cx),
            KeyCode::Home | KeyCode::Char('g') => self.mv(isize::MIN / 2, cx),
            KeyCode::End | KeyCode::Char('G') => self.mv(isize::MAX / 2, cx),
            KeyCode::Char(']') | KeyCode::Right | KeyCode::Char('l') => self.set_tab(self.tab.next()),
            KeyCode::Char('[') | KeyCode::Left | KeyCode::Char('h') => self.set_tab(self.tab.prev()),
            KeyCode::Enter => {
                if self.len() > 0 {
                    self.toggle_detail()
                }
            }
            KeyCode::Char('r') => {
                self.load(cx);
                cx.info("Refreshing orders");
            }
            KeyCode::Char('m') => self.modify(cx),
            KeyCode::Char('x') => self.cancel_one(cx),
            KeyCode::Char('X') => self.cancel_all(cx),
            _ => return false,
        }
        true
    }

    fn gtt_key(&mut self, key: KeyEvent, cx: &mut Cx) -> bool {
        let page = self.gtt_page.max(1) as isize;
        if self.gtt_detail {
            match key.code {
                KeyCode::Enter => self.gtt_detail = false,
                KeyCode::Down | KeyCode::Char('j') => self.gtt_scroll = self.gtt_scroll.saturating_add(1),
                KeyCode::Up | KeyCode::Char('k') => self.gtt_scroll = self.gtt_scroll.saturating_sub(1),
                KeyCode::PageDown => self.gtt_scroll = self.gtt_scroll.saturating_add(8),
                KeyCode::PageUp => self.gtt_scroll = self.gtt_scroll.saturating_sub(8),
                KeyCode::Home | KeyCode::Char('g') => self.gtt_scroll = 0,
                KeyCode::Char('m') => self.modify_gtt(cx),
                KeyCode::Char('x') => self.cancel_gtt(cx),
                KeyCode::Char('r') => self.load(cx),
                _ => return false,
            }
            return true;
        }
        match key.code {
            KeyCode::Down | KeyCode::Char('j') => self.mv_gtt(1, cx),
            KeyCode::Up | KeyCode::Char('k') => self.mv_gtt(-1, cx),
            KeyCode::PageDown => self.mv_gtt(page, cx),
            KeyCode::PageUp => self.mv_gtt(-page, cx),
            KeyCode::Home | KeyCode::Char('g') => self.mv_gtt(isize::MIN / 2, cx),
            KeyCode::End | KeyCode::Char('G') => self.mv_gtt(isize::MAX / 2, cx),
            KeyCode::Enter => {
                if !self.gtts.is_empty() {
                    self.gtt_detail = true;
                    self.gtt_scroll = 0;
                }
            }
            KeyCode::Char('m') => self.modify_gtt(cx),
            KeyCode::Char('x') => self.cancel_gtt(cx),
            KeyCode::Char('X') => cx.info("Select a GTT and press x to cancel it"),
            KeyCode::Char('r') => {
                self.load(cx);
                cx.info("Refreshing orders");
            }
            _ => return false,
        }
        true
    }

    fn alerts_key(&mut self, key: KeyEvent, cx: &mut Cx) -> bool {
        let page = self.alert_page.max(1) as isize;
        match key.code {
            KeyCode::Down | KeyCode::Char('j') => self.mv_alert(1),
            KeyCode::Up | KeyCode::Char('k') => self.mv_alert(-1),
            KeyCode::PageDown => self.mv_alert(page),
            KeyCode::PageUp => self.mv_alert(-page),
            KeyCode::Home | KeyCode::Char('g') => self.mv_alert(isize::MIN / 2),
            KeyCode::End | KeyCode::Char('G') => self.mv_alert(isize::MAX / 2),
            KeyCode::Char('p') => self.alert_action(true, cx),
            KeyCode::Char('d') => self.alert_action(false, cx),
            KeyCode::Char('r') => {
                self.load(cx);
                cx.info("Refreshing alerts");
            }
            _ => return false,
        }
        true
    }
}

fn r_is_terminal_change(old_status: &str, r: &OrdRow) -> bool {
    !old_status.is_empty() && wire::is_terminal(&r.raw_status()) && !wire::is_terminal(old_status)
}

fn price_line(o: &OrdRow) -> String {
    if o.is_market() && o.trigger() <= 0.0 {
        "@ MKT".into()
    } else if o.trigger() > 0.0 && o.price() > 0.0 {
        format!("@ {} trg {}", crate::out::money(o.price(), 2), crate::out::money(o.trigger(), 2))
    } else if o.trigger() > 0.0 {
        format!("trg {}", crate::out::money(o.trigger(), 2))
    } else {
        format!("@ {}", crate::out::money(o.price(), 2))
    }
}

/// Send planned requests one after the other, once. Stops at the first failure; nothing is retried.
fn spawn_act(cx: &mut Cx, text: String, plans: Vec<planner::Plan>) {
    cx.jobs.spawn(OWNER, "act", move |app| {
        for p in &plans {
            app.send(p)?;
        }
        Ok(Acted { text })
    });
}

impl View for OrdersView {
    fn id(&self) -> &'static str {
        OWNER
    }

    fn on_show(&mut self, cx: &mut Cx) {
        self.last_render = Some(Instant::now());
        self.ro = cx.read_only;
        if !self.loaded || self.last_load.is_none_or(|t| t.elapsed() >= POLL) {
            self.load(cx);
        }
    }

    fn on_session(&mut self, cx: &mut Cx) {
        self.ro = cx.read_only;
        self.loaded = false;
        self.orders.clear();
        self.gtts.clear();
        self.alerts.clear();
        self.error = None;
        self.load(cx);
    }

    fn on_second(&mut self, cx: &mut Cx) {
        self.ro = cx.read_only;
        if !self.shown() || self.inflight {
            return;
        }
        let due = self.last_load.is_none_or(|t| t.elapsed() >= POLL);
        let soon = self.reload_at.is_some_and(|t| Instant::now() >= t);
        if due || soon {
            self.load(cx);
        }
    }

    fn on_user(&mut self, kind: &str, payload: &Value, cx: &mut Cx) {
        if kind == "order" || kind == "trade" {
            self.on_frame(kind, payload, cx);
        }
    }

    fn on_job(&mut self, done: JobDone, cx: &mut Cx) {
        let tag = done.tag.clone();
        if let Some(n) = tag.strip_prefix("load:") {
            if n.parse::<u64>().ok() != Some(self.seq) {
                return;
            }
            self.inflight = false;
            match done.take::<Loaded>() {
                Ok(l) => self.apply_loaded(l, cx),
                Err(e) => {
                    if self.loaded {
                        cx.err(&e);
                    }
                    self.error = Some(e.to_string());
                }
            }
        } else if tag == "act" {
            match done.take::<Acted>() {
                Ok(a) => {
                    cx.success(a.text);
                    self.reload_soon();
                }
                Err(e) => {
                    if e.kind() == "OutcomeUnknown" {
                        cx.warn("Outcome unknown: the request may have been applied. Check the order book (r) before retrying");
                    } else {
                        cx.err(&e);
                    }
                    self.reload_soon();
                }
            }
        }
    }

    fn on_key(&mut self, key: KeyEvent, cx: &mut Cx) -> bool {
        if key.modifiers.contains(KeyModifiers::CONTROL) || key.modifiers.contains(KeyModifiers::ALT) {
            return false;
        }
        if self.board.dividers {
            return self.board.on_key(key);
        }
        if key.code == KeyCode::Esc && self.close_detail() {
            return true;
        }
        match key.code {
            KeyCode::Tab => {
                self.board.next_pane();
                return true;
            }
            KeyCode::BackTab => {
                self.board.prev_pane();
                return true;
            }
            _ => {}
        }
        if self.board.on_key(key) {
            return true;
        }
        match self.pane() {
            Pane::Orders => self.orders_key(key, cx),
            Pane::Gtt => self.gtt_key(key, cx),
            Pane::Alerts => self.alerts_key(key, cx),
        }
    }

    fn on_mouse(&mut self, m: MouseEvent, _area: Rect, cx: &mut Cx) -> bool {
        if self.board.on_mouse(m) {
            return true;
        }
        let inside = |r: Rect| r.width > 0 && m.column >= r.x && m.column < r.x + r.width && m.row >= r.y && m.row < r.y + r.height;
        let over = [Pane::Orders, Pane::Gtt, Pane::Alerts].into_iter().enumerate().find(|(i, _)| inside(self.pane_rects[*i]));
        match m.kind {
            MouseEventKind::ScrollDown | MouseEventKind::ScrollUp => {
                let d: isize = if matches!(m.kind, MouseEventKind::ScrollDown) { 1 } else { -1 };
                match over.map(|o| o.1) {
                    Some(Pane::Orders) => {
                        if inside(self.detail_rect) || self.detail_focus {
                            self.detail_scroll = if d > 0 { self.detail_scroll.saturating_add(2) } else { self.detail_scroll.saturating_sub(2) };
                        } else {
                            self.mv(d * 3, cx);
                        }
                    }
                    Some(Pane::Gtt) => {
                        if self.gtt_detail {
                            self.gtt_scroll = if d > 0 { self.gtt_scroll.saturating_add(2) } else { self.gtt_scroll.saturating_sub(2) };
                        } else {
                            self.mv_gtt(d * 3, cx);
                        }
                    }
                    Some(Pane::Alerts) => self.mv_alert(d * 3),
                    None => return false,
                }
                true
            }
            MouseEventKind::Down(MouseButton::Left) => {
                let Some((i, pane)) = over else { return false };
                self.board.focus = i;
                match pane {
                    Pane::Orders => {
                        if let Some((_, t)) = self.tab_rects.iter().find(|(r, _)| inside(*r)).copied() {
                            self.set_tab(t);
                        } else if inside(self.detail_rect) {
                            self.detail_focus = true;
                        } else if inside(self.body) {
                            let idx = self.top[self.tab.index()] + (m.row - self.body.y) as usize;
                            if idx < self.len() {
                                let again = idx == self.sel_idx() && !self.detail_focus;
                                self.detail_focus = false;
                                self.set_sel(idx);
                                if again && self.detail_rect.width == 0 {
                                    self.toggle_detail();
                                }
                            }
                        }
                    }
                    Pane::Gtt => {
                        if inside(self.gtt_body) && !self.gtt_detail {
                            let idx = self.gtop + (m.row - self.gtt_body.y) as usize;
                            if idx < self.gtts.len() {
                                let again = idx == self.gtt_idx();
                                self.set_gtt_sel(idx);
                                if again {
                                    self.gtt_detail = true;
                                    self.gtt_scroll = 0;
                                }
                            }
                        }
                    }
                    Pane::Alerts => {
                        if inside(self.alert_body) {
                            let idx = self.atop + (m.row - self.alert_body.y) as usize;
                            if idx < self.alerts.len() {
                                self.set_alert_sel(idx);
                            }
                        }
                    }
                }
                true
            }
            _ => false,
        }
    }

    fn render(&mut self, f: &mut Frame, area: Rect, cx: &Cx) {
        self.last_render = Some(Instant::now());
        self.ro = cx.read_only;
        self.draw(f, area, cx);
    }

    fn selected(&self) -> Option<Instrument> {
        match self.pane() {
            Pane::Orders => self.current_order().and_then(|r| r.inst.clone()),
            Pane::Gtt => self.current_gtt().and_then(|g| g.inst.clone()),
            Pane::Alerts => None,
        }
    }

    fn hints(&self) -> Vec<(&'static str, &'static str)> {
        let mut h = vec![("Tab", "pane")];
        match self.pane() {
            Pane::Orders => {
                if self.detail_focus {
                    h.extend([("j/k", "scroll"), ("Esc", "back")]);
                } else {
                    h.extend([("j/k", "move"), ("[ ]", "tabs"), ("Enter", "detail")]);
                }
                if self.ro {
                    h.push(("m x X", "read-only"));
                } else {
                    h.extend([("m", "modify"), ("x", "cancel"), ("X", "cancel all")]);
                }
                h.extend([("c", "chart"), ("r", "refresh")]);
            }
            Pane::Gtt => {
                if self.gtt_detail {
                    h.extend([("j/k", "scroll"), ("Esc", "back")]);
                } else {
                    h.extend([("j/k", "move"), ("Enter", "detail")]);
                }
                if self.ro {
                    h.push(("m x", "read-only"));
                } else {
                    h.extend([("m", "modify GTT"), ("x", "cancel GTT")]);
                }
                h.extend([("c", "chart"), ("r", "refresh")]);
            }
            Pane::Alerts => {
                h.push(("j/k", "move"));
                if self.ro {
                    h.push(("p d", "read-only"));
                } else {
                    h.extend([("p", "pause/resume"), ("d", "delete")]);
                }
                h.push(("r", "refresh"));
            }
        }
        h.extend(Board::HINTS);
        h
    }
}
