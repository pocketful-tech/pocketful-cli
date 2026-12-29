//! Pure mappers for the broker wire format (spec: docs/broker/02-orders-and-portfolio.md).
//! Port of chart-engine/src/connectors/pocketful/trading/mapping.ts. No I/O, no clock (callers pass `now`).

use crate::util::{Row, num, round, s};
use serde_json::Value;

/// f64 -> JSON number, written as an integer when whole (matches what the web client sends).
pub fn jnum(n: f64) -> Value {
    if n.is_finite() && n.fract() == 0.0 && n.abs() < 9.0e15 { Value::from(n as i64) } else { Value::from(n) }
}

pub fn fix(n: f64, dp: i32) -> f64 {
    round(n, dp)
}

pub fn is_equity(ex: &str) -> bool {
    ex == "NSE" || ex == "BSE"
}
/// MCX quantities travel as lots.
pub fn uses_lots(ex: &str) -> bool {
    ex == "MCX"
}

pub fn to_wire_qty(units: f64, lot: f64, ex: &str) -> f64 {
    if uses_lots(ex) && lot > 1.0 { (units / lot).round() } else { units }
}
pub fn from_wire_qty(wire: f64, lot: f64, ex: &str) -> f64 {
    if uses_lots(ex) && lot > 1.0 { wire * lot } else { wire }
}

pub fn is_on_tick(price: f64, tick: f64) -> bool {
    if tick.is_nan() || tick <= 0.0 {
        return true;
    }
    let r = price / tick;
    (r - r.round()).abs() < 1e-6
}

/// Child orders the server creates for a quantity above the freeze limit (1 when none).
pub fn freeze_slices(qty: f64, freeze: Option<u64>) -> u64 {
    match freeze {
        Some(f) if f > 0 && qty > f as f64 => (qty / f as f64).ceil() as u64,
        _ => 1,
    }
}

/// Ticket product -> wire product. CNC / NRML / '' map to whichever "invest" product the exchange uses.
pub fn product_to_wire(product: &str, ex: &str) -> Result<&'static str, String> {
    let p = product.trim().to_ascii_uppercase();
    let p = p.strip_prefix("BO_").or_else(|| p.strip_prefix("CO_")).unwrap_or(&p);
    match p {
        "MIS" | "INTRADAY" => Ok("MIS"),
        "MTF" => Ok("MTF"),
        "" | "CNC" | "NRML" | "DELIVERY" | "CARRY" => Ok(if is_equity(ex) { "CNC" } else { "NRML" }),
        _ => Err(format!("Unsupported product \"{product}\" (CNC, NRML, MIS or MTF)")),
    }
}

/// Convert target: MIS -> CNC on cash exchanges else NRML; anything else -> MIS.
pub fn convert_target(product: &str, ex: &str) -> &'static str {
    if product.eq_ignore_ascii_case("MIS") {
        if is_equity(ex) { "CNC" } else { "NRML" }
    } else {
        "MIS"
    }
}

pub fn margin_product_code(p: &str) -> &'static str {
    match p {
        "MIS" => "2",
        "CNC" | "MTF" => "1",
        _ => "0",
    }
}
pub fn margin_segment(ex: &str) -> &'static str {
    match ex {
        "NSE" | "BSE" => "Capital",
        "CDS" => "Currency",
        _ => "FutOpt",
    }
}

pub fn exec_type(row: &Row) -> String {
    let t = s(row.get("executionType")).trim().to_ascii_uppercase();
    if t.is_empty() { "REGULAR".into() } else { t }
}

/* ---------------------------------------------------------------- session / AMO */

pub fn hhmm_minutes(v: Option<&Value>) -> i64 {
    let t = s(v);
    let mut it = t.trim().split(':');
    let h = it.next().and_then(|x| x.parse::<i64>().ok());
    let m = it.next().and_then(|x| x.get(..2).unwrap_or(x).parse::<i64>().ok());
    match (h, m) {
        (Some(h), Some(m)) => h * 60 + m,
        _ => 0,
    }
}

fn holiday(r: &Row) -> bool {
    s(r.get("isHoliday")).eq_ignore_ascii_case("YES")
}

fn row_live(r: &Row, now: i64) -> bool {
    if holiday(r) {
        return false;
    }
    let bs = hhmm_minutes(r.get("bufferStartTime"));
    let be = hhmm_minutes(r.get("bufferEndTime"));
    let as_ = hhmm_minutes(r.get("amoStartTime"));
    let ae = hhmm_minutes(r.get("amoEndTime"));
    if bs == 0 && be == 0 && (now > as_ || now <= ae) {
        return false;
    }
    (now >= be && now < as_) || (now >= ae && now < bs)
}

/// The exchange's amo/evng session rows.
pub fn session_rows<'a>(rows: &'a [Row], ex: &str) -> Vec<&'a Row> {
    rows.iter()
        .filter(|r| {
            let n = s(r.get("sessionName")).to_ascii_lowercase();
            s(r.get("exchange")).eq_ignore_ascii_case(ex) && (n.starts_with("amo") || n.starts_with("evng"))
        })
        .collect()
}

/// True when orders must go to the AMO endpoints: the exchange has amo/evng rows and none says the market is live now,
/// or it is a holiday. Without rows: regular (the server decides).
pub fn is_amo_window(rows: &[Row], ex: &str, now_ms: i64) -> bool {
    let mine = session_rows(rows, ex);
    if mine.is_empty() {
        return false;
    }
    if mine.iter().any(|r| holiday(r)) {
        return true;
    }
    let now = crate::util::ist_minutes(now_ms);
    !mine.iter().any(|r| row_live(r, now))
}

/* ---------------------------------------------------------------- cover / bracket */

pub fn cover_sl_value(side: i8, reference: f64, sl: f64) -> f64 {
    fix(if side == 1 { reference - sl } else { sl - reference }, 2)
}

pub fn bracket_offsets(side: i8, reference: f64, sl: f64, target: f64) -> (f64, f64) {
    (fix(cover_sl_value(side, reference, sl).abs(), 2), fix((target - reference).abs(), 2))
}

/* ---------------------------------------------------------------- status */

fn norm(raw: &str) -> String {
    let up = raw.trim().to_ascii_uppercase();
    let mut out = String::with_capacity(up.len());
    let mut sep = false;
    for c in up.chars() {
        if c.is_whitespace() || c == '-' {
            if !sep {
                out.push('_');
            }
            sep = true;
        } else {
            out.push(c);
            sep = false;
        }
    }
    out
}

const PLACING: &[&str] = &[
    "NEWORDER",
    "PENDINGOPEN",
    "VALIDATIONPENDING",
    "EXCHANGE_RESPONSE_PENDING",
    "AMO_REQ_RECEIVED",
    "AFTER_MARKET_ORDER_REQ_RECEIVED",
    "MODIFY_AFTER_MARKET_ORDER_REQ_RECEIVED",
];
const WORKING: &[&str] = &[
    "CONFIRMED",
    "OPEN",
    "TRIGGER_PENDING",
    "SL_TRIGGER_CONFIRMED",
    "PARTIALTRADE",
    "PARTIAL_TRADE",
    "MODORDER",
    "MODCONFIRMED",
    "MODIFY_CONFIRMED",
    "MODIFIED",
    "MODREJECTED",
    "MODIFY_REJECTED",
    "NOT_MODIFIED",
    "CANORDER",
    "CANREJECTED",
    "CANCEL_REJECTED",
    "ACCEPTED",
    "AMO_REQ_CONFIRMED",
    "AMO_REQ_MODIFIED",
    "AMO_NEW_CONFIRMED",
    "AMO_MODIFY_CONFIRMED",
];
const FILLED: &[&str] = &["COMPLETE", "COMPLETED", "EXECUTED"];
const CANCELLED: &[&str] = &["CANCONFIRMED", "CANCEL_CONFIRMED", "CANCELLED", "AMO_CANCEL_CONFIRMED", "CANCELLED_AFTER_MARKET_ORDER"];
const ACTION_REJECTED: &[&str] = &["MODREJECTED", "MODIFY_REJECTED", "NOT_MODIFIED", "CANREJECTED", "CANCEL_REJECTED"];
const NOTICES: &[&str] = &[
    "GTT_CREATED",
    "GTT_CANCELLED",
    "GTT_MODIFIED",
    "CREATED",
    "SIP_CREATED",
    "TPIN_CREATED",
    "UNPLEDGED",
    "LEDGER_STATEMENT_COMPLETED",
    "LEDGER_STATEMENT_REJECTED",
];

/// placing | working | filled | cancelled | rejected | inactive
pub fn order_state(raw: &str) -> &'static str {
    let n = norm(raw);
    let n = n.as_str();
    if n == "REJECTED" {
        "rejected"
    } else if FILLED.contains(&n) {
        "filled"
    } else if CANCELLED.contains(&n) {
        "cancelled"
    } else if PLACING.contains(&n) {
        "placing"
    } else if WORKING.contains(&n) {
        "working"
    } else {
        "inactive"
    }
}
pub fn is_terminal(raw: &str) -> bool {
    matches!(order_state(raw), "rejected" | "filled" | "cancelled")
}
pub fn is_action_rejected(raw: &str) -> bool {
    ACTION_REJECTED.contains(&norm(raw).as_str())
}
pub fn is_notice(raw: &str) -> bool {
    NOTICES.contains(&norm(raw).as_str())
}

pub fn status_label(raw: &str) -> String {
    let n = norm(raw);
    let l = match n.as_str() {
        "COMPLETE" | "COMPLETED" => "COMPLETED",
        "CONFIRMED" | "SL_TRIGGER_CONFIRMED" => "OPEN",
        "CANCEL_CONFIRMED" | "CANCONFIRMED" | "CANCELLED" => "CANCELLED",
        "AMO_CANCEL_CONFIRMED" => "AMO CANCELLED",
        "REJECTED" => "REJECTED",
        "CANCEL_REJECTED" | "CANREJECTED" => "CANCEL REJECTED",
        "MODREJECTED" | "MODIFY_REJECTED" => "MODIFY REJECTED",
        "MODIFY_CONFIRMED" | "MODIFIED" | "MODCONFIRMED" => "MODIFIED",
        "AMO_MODIFY_CONFIRMED" => "AMO MODIFIED",
        "AMO_REQ_RECEIVED" => "AMO REQ RECEIVED",
        "EXCHANGE_RESPONSE_PENDING" => "PENDING",
        "PARTIAL_TRADE" | "PARTIALTRADE" => "PARTIAL TRADE",
        _ => return n.replace('_', " "),
    };
    l.to_string()
}

/// Rejection text ('' when none; "NONE" means none).
pub fn reject_reason(row: &Row) -> String {
    let r = s(row.get("rejectionReason")).trim().to_string();
    if r.is_empty() || r.eq_ignore_ascii_case("NONE") { String::new() } else { r }
}

/// snake_case -> camelCase keys (websocket order frames); `exchange_str` wins for `exchange`.
pub fn camelize_row(frame: &Row) -> Row {
    let mut out = Row::new();
    for (k, v) in frame {
        let mut key = String::with_capacity(k.len());
        let mut up = false;
        for c in k.chars() {
            if c == '_' {
                up = true;
            } else if up {
                key.push(c.to_ascii_uppercase());
                up = false;
            } else {
                key.push(c);
            }
        }
        out.insert(key, v.clone());
    }
    if let Some(e) = out.get("exchangeStr").filter(|v| !s(Some(v)).is_empty()).cloned() {
        out.insert("exchange".into(), e);
    }
    out
}

/// Mode-50 JSON (possibly wrapped in tlOrderUpdatePacket) -> (row, is_order).
pub fn parse_order_frame(data: &Value) -> (Row, bool) {
    let inner = data.get("tlOrderUpdatePacket").or_else(|| data.get("tl_order_update_packet")).unwrap_or(data);
    let row = inner.as_object().map(camelize_row).unwrap_or_default();
    let is_order = !s(row.get("omsOrderId")).is_empty() && !is_notice(&s(row.get("orderStatus")));
    (row, is_order)
}

/* ---------------------------------------------------------------- positions */

pub struct PositionMath {
    pub net: f64,
    pub multiplier: f64,
    pub buy_qty: f64,
    pub sell_qty: f64,
    pub buy_amt: f64,
    pub sell_amt: f64,
}

pub fn position_math(row: &Row) -> PositionMath {
    let m = num(row.get("multiplier"));
    let mult = if m != 0.0 { m } else { 1.0 };
    let cf_buy = num(row.get("cfBuyQuantity")) * mult;
    let cf_sell = num(row.get("cfSellQuantity")) * mult;
    PositionMath {
        net: num(row.get("netQuantity")),
        multiplier: mult,
        buy_qty: num(row.get("buyQuantity")) * mult + cf_buy,
        sell_qty: num(row.get("sellQuantity")) * mult + cf_sell,
        buy_amt: num(row.get("actualAverageBuyPrice")) * cf_buy + num(row.get("buyAmount")),
        sell_amt: num(row.get("actualAverageSellPrice")) * cf_sell + num(row.get("sellAmount")),
    }
}

/// mtm = (buyQty - sellQty) * ltp - (buyAmt - sellAmt)
pub fn position_mtm(row: &Row, ltp: f64) -> f64 {
    let m = position_math(row);
    fix((m.buy_qty - m.sell_qty) * ltp - (m.buy_amt - m.sell_amt), 2)
}

/// Average entry of the open side.
pub fn position_avg(row: &Row) -> f64 {
    let m = position_math(row);
    if m.net > 0.0 {
        fix(m.buy_amt / if m.buy_qty != 0.0 { m.buy_qty } else { 1.0 }, 4)
    } else if m.net < 0.0 {
        fix(m.sell_amt / if m.sell_qty != 0.0 { m.sell_qty } else { 1.0 }, 4)
    } else {
        0.0
    }
}

/* ---------------------------------------------------------------- holdings */

pub struct Holding {
    pub exchange: String,
    pub token: u64,
    pub trading_symbol: String,
    pub name: String,
    pub isin: String,
    pub quantity: f64,
    pub available: f64,
    pub pledged: f64,
    pub used: f64,
    pub t1: f64,
    pub avg: f64,
    pub prev_close: f64,
    pub ltp: f64,
    pub invested: f64,
    pub value: f64,
    pub pnl: f64,
    pub pnl_pct: f64,
    pub day_pnl: f64,
}

pub fn holding_from_row(row: &Row) -> Option<Holding> {
    let det = row.get("instrumentDetails").and_then(Value::as_object).cloned().unwrap_or_default();
    let info = row.get("additionalInfo").and_then(Value::as_object).cloned().unwrap_or_default();
    let ex = crate::instruments::parse_exchange(det.get("exchange").or_else(|| row.get("exchange")))?;
    let token = num(det.get("instrumentToken").or_else(|| row.get("token")).or_else(|| row.get("instrumentToken")));
    let first = |vals: &[Option<&Value>]| vals.iter().map(|v| s(*v)).find(|x| !x.is_empty()).unwrap_or_default();
    let trading = first(&[det.get("tradingSymbol"), row.get("tradingSymbol"), row.get("symbol")]);
    let quantity = num(row.get("quantity"));
    let pledged = num(row.get("pledgeQuantity"));
    let used = num(row.get("usedQuantity"));
    let avg = [row.get("actualBuyAvg"), row.get("buyAvg"), row.get("avgPrice")].iter().map(|v| num(*v)).find(|x| *x != 0.0).unwrap_or(0.0);
    let mut h = Holding {
        exchange: crate::instruments::exchange_name(ex.0).to_string(),
        token: token as u64,
        name: first(&[info.get("companyName"), row.get("symbol")]).chars().collect::<String>(),
        trading_symbol: trading,
        isin: s(row.get("isin")),
        quantity,
        available: quantity + pledged - used,
        pledged,
        used,
        t1: num(row.get("t1Quantity")),
        avg,
        prev_close: num(row.get("previousClose")),
        ltp: num(row.get("ltp")),
        invested: 0.0,
        value: 0.0,
        pnl: 0.0,
        pnl_pct: 0.0,
        day_pnl: 0.0,
    };
    if h.name.is_empty() {
        h.name = h.trading_symbol.clone();
    }
    recompute_holding(&mut h);
    Some(h)
}

pub fn recompute_holding(h: &mut Holding) {
    h.invested = fix(h.avg * h.quantity, 2);
    h.value = fix(h.ltp * h.available, 2);
    h.pnl = fix(h.quantity * h.ltp - h.avg * h.quantity, 2);
    h.pnl_pct = if h.invested > 0.0 { fix(h.pnl / h.invested * 100.0, 2) } else { 0.0 };
    h.day_pnl = if h.prev_close > 0.0 { fix((h.ltp - h.prev_close) * h.available, 2) } else { 0.0 };
}

/* ---------------------------------------------------------------- funds */

/// `data.values` = [[name, value], ...] or (live gateway) [{"0": name, "1": value}, ...]
pub fn fund_rows(data: &Value) -> Vec<(String, f64)> {
    let vals = data.get("values").or_else(|| data.get("data").and_then(|d| d.get("values")));
    vals.and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|r| match r {
                    Value::Array(x) => Some((s(x.first()), num(x.get(1)))),
                    Value::Object(o) => Some((s(o.get("0")), num(o.get("1")))),
                    _ => None,
                })
                .filter(|(k, _)| !k.is_empty())
                .collect()
        })
        .unwrap_or_default()
}

pub fn fund(rows: &[(String, f64)], name: &str) -> Option<f64> {
    rows.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| *v)
}

/// "Available Margin", falling back to the first row.
pub fn available_margin(rows: &[(String, f64)]) -> f64 {
    fund(rows, "Available Margin").or_else(|| rows.first().map(|r| r.1)).unwrap_or(0.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn row(v: Value) -> Row {
        v.as_object().unwrap().clone()
    }

    #[test]
    fn ticks_and_lots() {
        assert!(is_on_tick(100.05, 0.05));
        assert!(!is_on_tick(100.03, 0.05));
        assert_eq!(to_wire_qty(200.0, 100.0, "MCX"), 2.0);
        assert_eq!(to_wire_qty(75.0, 75.0, "NFO"), 75.0);
        assert_eq!(freeze_slices(3600.0, Some(1800)), 2);
        assert_eq!(freeze_slices(3601.0, Some(1800)), 3);
        assert_eq!(freeze_slices(10.0, None), 1);
    }

    #[test]
    fn products() {
        assert_eq!(product_to_wire("cnc", "NFO").unwrap(), "NRML");
        assert_eq!(product_to_wire("", "NSE").unwrap(), "CNC");
        assert_eq!(product_to_wire("BO_MIS", "NSE").unwrap(), "MIS");
        assert!(product_to_wire("XYZ", "NSE").is_err());
        assert_eq!(convert_target("MIS", "NSE"), "CNC");
        assert_eq!(convert_target("MIS", "NFO"), "NRML");
        assert_eq!(convert_target("NRML", "NFO"), "MIS");
    }

    #[test]
    fn statuses() {
        assert_eq!(order_state("complete"), "filled");
        assert_eq!(order_state("cancel confirmed"), "cancelled");
        assert_eq!(order_state("TRIGGER_PENDING"), "working");
        assert!(is_terminal("REJECTED"));
        assert!(!is_terminal("OPEN"));
        assert_eq!(status_label("CONFIRMED"), "OPEN");
        assert_eq!(status_label("trigger_pending"), "TRIGGER PENDING");
    }

    #[test]
    fn amo_window() {
        // Live row shape (GET v1/info/session, NSE cash).
        let rows = vec![row(json!({"exchange": "NSE", "sessionName": "amo-nse-cm", "isHoliday": "NO", "amoStartTime": "16:00",
            "amoEndTime": "09:00", "bufferStartTime": "09:10", "bufferEndTime": "09:15", "marketCloseTime": "15:40"}))];
        let at = |hm: &str| crate::util::parse_time(&format!("2026-12-29 {hm}"), 0).unwrap();
        assert!(!is_amo_window(&rows, "NSE", at("10:00")));
        assert!(is_amo_window(&rows, "NSE", at("20:00")));
        assert!(is_amo_window(&rows, "NSE", at("07:00")));
        assert!(is_amo_window(&rows, "NSE", at("09:12")));
        assert!(!is_amo_window(&rows, "NSE", at("15:30")));
        // MCX: no buffer times; live until the AMO start.
        let mcx = vec![row(json!({"exchange": "MCX", "sessionName": "amo-mcx-fo", "isHoliday": "NO", "amoStartTime": "23:59",
            "amoEndTime": "09:00", "bufferStartTime": "00:00", "bufferEndTime": "00:00"}))];
        assert!(!is_amo_window(&mcx, "MCX", at("21:00")));
        assert!(!is_amo_window(&rows, "MCX", at("20:00")));
        let hol = vec![row(json!({"exchange": "NSE", "sessionName": "amo", "isHoliday": "YES"}))];
        assert!(is_amo_window(&hol, "NSE", at("10:00")));
    }

    #[test]
    fn position_and_holding_math() {
        let p = row(json!({"netQuantity": 10, "buyQuantity": 10, "buyAmount": 1000, "sellQuantity": 0, "multiplier": 1}));
        assert_eq!(position_mtm(&p, 110.0), 100.0);
        assert_eq!(position_avg(&p), 100.0);
        let h = holding_from_row(&row(json!({"instrumentDetails": {"exchange": "NSE", "instrumentToken": 2885, "tradingSymbol": "RELIANCE-EQ"},
            "quantity": 10, "pledgeQuantity": 0, "usedQuantity": 0, "actualBuyAvg": 100, "ltp": 120, "previousClose": 110}))).unwrap();
        assert_eq!(h.invested, 1000.0);
        assert_eq!(h.pnl, 200.0);
        assert_eq!(h.day_pnl, 100.0);
        assert_eq!(h.pnl_pct, 20.0);
    }

    #[test]
    fn frames_and_funds() {
        let (r, is_order) = parse_order_frame(&json!({"tlOrderUpdatePacket": {"oms_order_id": "X1", "order_status": "COMPLETE", "exchange_str": "NSE"}}));
        assert!(is_order);
        assert_eq!(s(r.get("omsOrderId")), "X1");
        assert_eq!(s(r.get("exchange")), "NSE");
        let f = fund_rows(&json!({"values": [["Available Margin", "1500.5"], ["Margin Used", 20]]}));
        assert_eq!(available_margin(&f), 1500.5);
        let live = fund_rows(&json!({"values": [{"0": "Available Margin", "1": "12.5"}, {"0": "Margin Used", "1": "0"}]}));
        assert_eq!(available_margin(&live), 12.5);
        assert_eq!(jnum(2500.0).to_string(), "2500");
        assert_eq!(jnum(2500.5).to_string(), "2500.5");
    }
}
