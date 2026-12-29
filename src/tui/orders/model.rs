//! Pure data layer of the Orders workspace: tabs, order / GTT row wrappers, status mapping, live-frame merging and
//! toast texts. No drawing and no I/O, so it is unit-tested directly.

use crate::cmd_account::{avg_price, order_time};
use crate::instruments::Instrument;
use crate::out;
use crate::tui::core::Level;
use crate::util::{Row, num, s};
use crate::wire;
use std::time::Instant;

/* ------------------------------------------------------------------ tabs */

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Tab {
    Open,
    Executed,
    All,
    Trades,
    Gtt,
}

impl Tab {
    pub const ALL: [Tab; 5] = [Tab::Open, Tab::Executed, Tab::All, Tab::Trades, Tab::Gtt];
    pub fn label(self) -> &'static str {
        match self {
            Tab::Open => "Open",
            Tab::Executed => "Executed",
            Tab::All => "All",
            Tab::Trades => "Trades",
            Tab::Gtt => "GTT",
        }
    }
    pub fn index(self) -> usize {
        Tab::ALL.iter().position(|t| *t == self).unwrap_or(0)
    }
    pub fn next(self) -> Tab {
        Tab::ALL[(self.index() + 1) % Tab::ALL.len()]
    }
    pub fn prev(self) -> Tab {
        Tab::ALL[(self.index() + Tab::ALL.len() - 1) % Tab::ALL.len()]
    }
    pub fn empty_msg(self) -> &'static str {
        match self {
            Tab::Open => "No open orders",
            Tab::Executed => "No executed orders today",
            Tab::All => "No orders today",
            Tab::Trades => "No trades today",
            Tab::Gtt => "No GTT orders",
        }
    }
    /// Does an order row belong on this tab? (GTT rows are a separate list.)
    pub fn takes(self, r: &OrdRow) -> bool {
        match self {
            Tab::Open => r.is_open(),
            Tab::Executed => !r.is_open(),
            Tab::All => true,
            Tab::Trades => r.filled() > 0.0,
            Tab::Gtt => false,
        }
    }
}

/* ------------------------------------------------------------------ flashes */

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Flash {
    Good,
    Bad,
    Neutral,
}

pub const FLASH_MS: u128 = 1600;

/* ------------------------------------------------------------------ order rows */

#[derive(Clone)]
pub struct OrdRow {
    pub row: Row,
    /// Resolved instrument (for chart / modify / LTP). None until the load job has resolved it.
    pub inst: Option<Instrument>,
    pub flash: Option<(Instant, Flash)>,
}

pub fn row_key(r: &Row) -> String {
    format!("{}|{}", s(r.get("omsOrderId")), s(r.get("legOrderIndicator")))
}

impl OrdRow {
    pub fn new(row: Row, inst: Option<Instrument>) -> OrdRow {
        OrdRow { row, inst, flash: None }
    }
    pub fn key(&self) -> String {
        row_key(&self.row)
    }
    pub fn id(&self) -> String {
        s(self.row.get("omsOrderId"))
    }
    pub fn side(&self) -> i8 {
        let v = s(self.row.get("orderSide").or_else(|| self.row.get("transactionType")));
        if v.eq_ignore_ascii_case("SELL") { -1 } else { 1 }
    }
    pub fn side_label(&self) -> &'static str {
        if self.side() > 0 { "BUY" } else { "SELL" }
    }
    pub fn symbol(&self) -> String {
        s(self.row.get("tradingSymbol"))
    }
    pub fn exchange(&self) -> String {
        s(self.row.get("exchange"))
    }
    pub fn product(&self) -> String {
        s(self.row.get("product")).to_ascii_uppercase()
    }
    pub fn raw_status(&self) -> String {
        s(self.row.get("orderStatus"))
    }
    pub fn state(&self) -> &'static str {
        wire::order_state(&self.raw_status())
    }
    pub fn is_open(&self) -> bool {
        !wire::is_terminal(&self.raw_status())
    }
    pub fn qty(&self) -> f64 {
        num(self.row.get("quantity"))
    }
    pub fn filled(&self) -> f64 {
        num(self.row.get("filledQuantity"))
    }
    pub fn pending(&self) -> f64 {
        if crate::util::numf(self.row.get("remainingQuantity")).is_finite() {
            num(self.row.get("remainingQuantity"))
        } else {
            (self.qty() - self.filled()).max(0.0)
        }
    }
    pub fn price(&self) -> f64 {
        num(self.row.get("price"))
    }
    pub fn trigger(&self) -> f64 {
        num(self.row.get("triggerPrice"))
    }
    pub fn avg(&self) -> f64 {
        avg_price(&self.row)
    }
    pub fn time_ms(&self) -> i64 {
        order_time(&self.row)
    }
    pub fn reason(&self) -> String {
        let r = wire::reject_reason(&self.row);
        if r.is_empty() { s(self.row.get("rejectReason")).trim().to_string() } else { r }
    }
    pub fn exec(&self) -> String {
        wire::exec_type(&self.row)
    }
    /// Market-style order (no limit price).
    pub fn is_market(&self) -> bool {
        self.price() <= 0.0
    }
    pub fn type_name(&self) -> String {
        let t = s(self.row.get("orderType")).trim().to_ascii_uppercase();
        match t.as_str() {
            "SLM" | "SL_M" | "SL-M" | "STOP_LOSS_MARKET" => "SL-M".into(),
            "STOP_LOSS" | "STOPLOSS" => "SL".into(),
            "" => "-".into(),
            _ => t,
        }
    }
    /// "LIMIT", "SL-M CO", "LIMIT AMO".
    pub fn type_short(&self) -> String {
        let ex = self.exec();
        let tag = match ex.as_str() {
            "REGULAR" => "",
            "AMO" => " AMO",
            "CO" => " CO",
            "BO" => " BO",
            "ICEBERG" => " ICE",
            "SPREAD" => " SPR",
            _ => " *",
        };
        format!("{}{tag}", self.type_name())
    }
    pub fn variant_long(&self) -> &'static str {
        match self.exec().as_str() {
            "REGULAR" => "Regular",
            "AMO" => "After market (AMO)",
            "CO" => "Cover",
            "BO" => "Bracket",
            "ICEBERG" => "Iceberg",
            "SPREAD" => "Spread",
            _ => "Other",
        }
    }
    pub fn leg_label(&self) -> &'static str {
        match s(self.row.get("legOrderIndicator")).to_ascii_uppercase().as_str() {
            "FIRST" => "Entry leg",
            "SECOND" => "Stop-loss leg",
            "THIRD" => "Target leg",
            _ => "",
        }
    }
    /// Status text for the chip; an open order with some fills reads PARTIAL.
    pub fn status_text(&self) -> String {
        let raw = self.raw_status();
        let l = wire::status_label(&raw);
        if self.state() == "working" && self.filled() > 0.0 && self.filled() < self.qty() && (l == "OPEN" || l == "MODIFIED" || l == "PARTIAL TRADE") {
            return "PARTIAL".into();
        }
        match l.as_str() {
            "PARTIAL TRADE" => "PARTIAL".into(),
            "AMO REQ RECEIVED" => "AMO RECEIVED".into(),
            _ => match l.strip_suffix(" CONFIRMED") {
                Some(head) => format!("{head} OPEN"),
                None => l,
            },
        }
    }
    pub fn fill_frac(&self) -> f64 {
        if self.qty() > 0.0 { (self.filled() / self.qty()).clamp(0.0, 1.0) } else { 0.0 }
    }
    pub fn trade_id(&self) -> String {
        for k in ["tradeNumber", "tradeId", "exchangeTradeId", "lastTradeId"] {
            let v = s(self.row.get(k));
            if !v.is_empty() {
                return v;
            }
        }
        self.id()
    }
    pub fn value(&self) -> f64 {
        self.filled() * self.avg()
    }
    /// One-line summary for confirms and toasts: "BUY 10 INFY".
    pub fn summary(&self) -> String {
        format!("{} {} {}", self.side_label(), out::money(self.qty(), 0), self.symbol())
    }
}

/* ------------------------------------------------------------------ GTT rows */

#[derive(Clone)]
pub struct GttRow {
    pub row: Row,
    pub inst: Option<Instrument>,
}

impl GttRow {
    pub fn new(row: Row, inst: Option<Instrument>) -> GttRow {
        GttRow { row, inst }
    }
    pub fn order(&self) -> Row {
        self.row.get("order").and_then(|v| v.as_object()).cloned().unwrap_or_default()
    }
    pub fn id(&self) -> String {
        s(self.row.get("id"))
    }
    pub fn is_oco(&self) -> bool {
        let a = s(self.row.get("actionType")).to_ascii_lowercase();
        a == "oco" || a.contains("oco")
    }
    pub fn type_label(&self) -> &'static str {
        if self.is_oco() { "OCO" } else { "Single" }
    }
    pub fn side(&self) -> i8 {
        if s(self.order().get("orderSide")).eq_ignore_ascii_case("SELL") { -1 } else { 1 }
    }
    pub fn symbol(&self) -> String {
        s(self.order().get("tradingSymbol"))
    }
    pub fn exchange(&self) -> String {
        s(self.order().get("exchange"))
    }
    pub fn qty(&self) -> f64 {
        num(self.order().get("quantity"))
    }
    pub fn trigger(&self) -> f64 {
        num(self.order().get("triggerPrice"))
    }
    pub fn price(&self) -> f64 {
        num(self.order().get("price"))
    }
    pub fn sl_trigger(&self) -> f64 {
        num(self.order().get("slTriggerPrice"))
    }
    pub fn sl_price(&self) -> f64 {
        num(self.order().get("slOrderPrice"))
    }
    pub fn status(&self) -> String {
        s(self.row.get("status"))
    }
    pub fn product(&self) -> String {
        let o = self.order();
        let p = s(o.get("product").or_else(|| o.get("prodType")));
        p.to_ascii_uppercase()
    }
    /// "MM-DD HH:MM" from the "YYYY-MM-DD HH:MM:SS" string.
    pub fn created_short(&self) -> String {
        let c = s(self.row.get("createdAt"));
        c.get(5..16).map(str::to_string).unwrap_or(c)
    }
    pub fn reject(&self) -> String {
        let r = s(self.row.get("rejectReason")).trim().to_string();
        if r.is_empty() || r.eq_ignore_ascii_case("NONE") { String::new() } else { r }
    }
}

/// Distance of a trigger from the last price, in percent of the last price.
pub fn dist_pct(target: f64, ltp: f64) -> Option<f64> {
    if target > 0.0 && ltp > 0.0 { Some((target - ltp) / ltp * 100.0) } else { None }
}

/// active = info, triggered = up, rejected / failed = down, everything else muted.
pub fn gtt_state(status: &str) -> &'static str {
    match status.trim().to_ascii_lowercase().as_str() {
        "active" | "pending" | "open" => "working",
        "triggered" | "executed" | "completed" | "complete" => "filled",
        "rejected" | "failed" | "error" => "rejected",
        _ => "cancelled",
    }
}

/* ------------------------------------------------------------------ live frames */

pub struct Merged {
    pub key: String,
    pub is_new: bool,
    pub old_status: String,
    pub old_filled: f64,
}

/// Fold a websocket order frame into the list (update in place, or insert a new row) and keep newest-first order.
pub fn merge_frame(rows: &mut Vec<OrdRow>, frame: Row, now_ms: i64) -> Merged {
    let key = row_key(&frame);
    let oms = s(frame.get("omsOrderId"));
    let leg_missing = s(frame.get("legOrderIndicator")).is_empty();
    let pos = rows.iter().position(|r| r.key() == key).or_else(|| if leg_missing { rows.iter().position(|r| r.id() == oms) } else { None });
    let merged = match pos {
        Some(i) => {
            let old_status = rows[i].raw_status();
            let old_filled = rows[i].filled();
            for (k, v) in frame {
                let empty = v.is_null() || matches!(&v, serde_json::Value::String(x) if x.is_empty());
                if !empty {
                    rows[i].row.insert(k, v);
                }
            }
            Merged { key: rows[i].key(), is_new: false, old_status, old_filled }
        }
        None => {
            let mut row = frame;
            if order_time(&row) == 0 {
                row.insert("orderEntryTime".into(), serde_json::Value::from(now_ms));
            }
            let k = row_key(&row);
            rows.push(OrdRow::new(row, None));
            Merged { key: k, is_new: true, old_status: String::new(), old_filled: 0.0 }
        }
    };
    rows.sort_by_key(|r| std::cmp::Reverse(r.time_ms()));
    merged
}

/// What changed on this order since `old_status` / `old_filled`, as a toast (level, text) and a row flash.
pub fn change_of(r: &OrdRow, is_new: bool, old_status: &str, old_filled: f64) -> Option<(Level, String, Flash)> {
    let st = r.raw_status();
    let state = r.state();
    let status_changed = !st.eq_ignore_ascii_case(old_status);
    let more_fills = r.filled() > old_filled && state == "working";
    if !is_new && !status_changed && !more_fills {
        return None;
    }
    if state == "placing" {
        return None;
    }
    let qty = out::money(r.qty(), 0);
    let head = format!("{} {} {}", r.side_label(), qty, r.symbol());
    let reason = r.reason();
    if wire::is_action_rejected(&st) {
        let why = if reason.is_empty() {
            wire::status_label(&st).to_ascii_lowercase()
        } else {
            format!("{} ({reason})", wire::status_label(&st).to_ascii_lowercase())
        };
        return Some((Level::Warn, format!("{head}: {why}"), Flash::Bad));
    }
    match state {
        "filled" => {
            let avg = r.avg();
            let at = if avg > 0.0 { format!(" @ {}", out::money(avg, 2)) } else { String::new() };
            Some((Level::Success, format!("{head}: complete{at}"), Flash::Good))
        }
        "rejected" => {
            let why = if reason.is_empty() { String::new() } else { format!(" ({reason})") };
            Some((Level::Error, format!("{head}: rejected{why}"), Flash::Bad))
        }
        "cancelled" => Some((Level::Info, format!("{head}: cancelled"), Flash::Bad)),
        _ if is_new => None,
        _ if r.filled() > 0.0 && r.filled() < r.qty() => {
            let avg = r.avg();
            let at = if avg > 0.0 { format!(" @ {}", out::money(avg, 2)) } else { String::new() };
            Some((Level::Info, format!("{head}: {} of {qty} filled{at}", out::money(r.filled(), 0)), Flash::Good))
        }
        _ => Some((Level::Info, format!("{head}: {}", wire::status_label(&st).to_ascii_lowercase()), Flash::Neutral)),
    }
}

/* ------------------------------------------------------------------ timeline */

#[derive(Clone, Debug)]
pub struct Event {
    pub ms: i64,
    pub label: String,
    pub filled: f64,
}

/// Placed time, then every live status change we saw. The API has no history endpoint, so without live
/// events the last exchange update stands in.
pub fn timeline(r: &OrdRow, live: &[Event]) -> Vec<(i64, String)> {
    let mut v = vec![];
    let entry = {
        let t = num(r.row.get("orderEntryTime"));
        if t <= 0.0 {
            0
        } else if t > 1e11 {
            t as i64
        } else {
            (t * 1000.0) as i64
        }
    };
    if entry > 0 {
        v.push((entry, "Placed".to_string()));
    }
    if live.is_empty() {
        let ex = order_time(&r.row);
        if ex > 0 && ex != entry || entry == 0 && ex > 0 {
            v.push((ex, r.status_text()));
        }
    } else {
        for e in live {
            let fills = if e.filled > 0.0 { format!("  {} filled", out::money(e.filled, 0)) } else { String::new() };
            v.push((e.ms, format!("{}{fills}", e.label)));
        }
    }
    v
}
