//! Order request planning: validates an order ticket against an instrument and builds the exact HTTP request
//! (method + path + body) for every supported variant. Pure: no network, no clock; nothing here sends anything.
//! Port of chart-engine/src/connectors/pocketful/trading/requests.ts.
//!
//! Variants: regular | cover | bracket | iceberg | gtt | gtt-oco. A regular ticket with a stop loss becomes a cover
//! order, with stop loss + target a bracket order. AMO is decided by the caller (session window) and routes regular
//! orders to the AMO endpoints.

use crate::error::{Error, Result};
use crate::instruments::{Instrument, exchange_name};
use crate::util::{Row, num, s};
use crate::wire::{self, fix, is_equity, is_on_tick, jnum};
use serde::Serialize;
use serde_json::{Value, json};

/// Placeholders the web client sends as `userOrderId`.
const UOID_COVER: i64 = 91_261_928;
const UOID_BRACKET: i64 = 1_027_109;
const MAX_QTY: f64 = 9_999_999_999.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OType {
    Market,
    Limit,
    /// Stop-market (SLM)
    Stop,
    /// Stop-limit (SL)
    StopLimit,
}

impl OType {
    pub fn wire(self) -> &'static str {
        match self {
            OType::Market => "MARKET",
            OType::Limit => "LIMIT",
            OType::Stop => "SLM",
            OType::StopLimit => "SL",
        }
    }
    pub fn from_wire(t: &str) -> OType {
        match t.trim().to_ascii_uppercase().as_str() {
            "LIMIT" => OType::Limit,
            "SL" => OType::StopLimit,
            "SLM" | "SL-M" => OType::Stop,
            _ => OType::Market,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Variant {
    Regular,
    Cover,
    Bracket,
    Iceberg,
    Gtt,
    GttOco,
}

#[derive(Clone, Debug)]
pub struct Ticket {
    /// 1 buy, -1 sell
    pub side: i8,
    pub otype: OType,
    /// Units (shares / contracts), not lots.
    pub qty: f64,
    pub limit: Option<f64>,
    pub stop: Option<f64>,
    pub product: String,
    /// DAY | IOC
    pub validity: String,
    pub variant: Variant,
    pub stop_loss: Option<f64>,
    pub take_profit: Option<f64>,
    pub disclosed: Option<f64>,
    pub legs: Option<u64>,
    /// GTT OCO stop-loss leg.
    pub sl_price: Option<f64>,
    pub sl_trigger: Option<f64>,
}

impl Ticket {
    pub fn new(side: i8, otype: OType, qty: f64) -> Ticket {
        Ticket {
            side,
            otype,
            qty,
            limit: None,
            stop: None,
            product: String::new(),
            validity: "DAY".into(),
            variant: Variant::Regular,
            stop_loss: None,
            take_profit: None,
            disclosed: None,
            legs: None,
            sl_price: None,
            sl_trigger: None,
        }
    }
}

#[derive(Serialize, Clone, Debug)]
pub struct Plan {
    pub method: &'static str,
    /// Relative to the API base, no leading slash.
    pub path: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub query: Vec<(String, String)>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body: Option<Value>,
    /// regular | amo | cover | bracket | iceberg | gtt | gtt-oco | cancel | exit | square-off | convert ...
    pub kind: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
    pub slices: u64,
}

pub struct Ctx<'a> {
    pub client_id: &'a str,
    pub inst: &'a Instrument,
    /// Last traded price (reference for market cover orders).
    pub ltp: Option<f64>,
    /// Exchange is in its AMO window.
    pub amo: bool,
}

fn bad<T>(m: impl Into<String>) -> Result<T> {
    Err(Error::Validation(m.into()))
}
fn pos(v: Option<f64>) -> Option<f64> {
    v.filter(|x| x.is_finite() && *x > 0.0)
}
fn side_wire(side: i8) -> &'static str {
    if side == 1 { "BUY" } else { "SELL" }
}

/// Final variant: a regular ticket carrying SL (+ target) is promoted to cover (bracket).
pub fn variant_of(t: &Ticket) -> Result<Variant> {
    if t.variant == Variant::Regular && (t.take_profit.is_some() || t.stop_loss.is_some()) {
        if t.stop_loss.is_none() {
            return bad("A target needs a stop loss (bracket order)");
        }
        return Ok(if t.take_profit.is_some() { Variant::Bracket } else { Variant::Cover });
    }
    if t.variant == Variant::Cover && t.take_profit.is_some() {
        return bad("Cover orders take a stop loss only");
    }
    Ok(t.variant)
}

struct Intent<'a> {
    variant: Variant,
    ex: &'static str,
    token: String,
    side: i8,
    price: f64,
    trigger: f64,
    product: &'static str,
    validity: &'static str,
    units: f64,
    wire_qty: f64,
    disclosed_wire: f64,
    amo: bool,
    warnings: Vec<String>,
    slices: u64,
    t: &'a Ticket,
    inst: &'a Instrument,
}

fn build_intent<'a>(t: &'a Ticket, inst: &'a Instrument, amo_window: bool, variant: Option<Variant>) -> Result<Intent<'a>> {
    let ex = exchange_name(inst.exchange);
    if ex == "?" {
        return bad(format!("Unsupported exchange for {}", inst.trading_symbol));
    }
    if inst.is_index {
        return bad(format!("{} is an index and cannot be traded", inst.label()));
    }
    let variant = match variant {
        Some(v) => v,
        None => variant_of(t)?,
    };
    let mut warnings = vec![];
    if t.side != 1 && t.side != -1 {
        return bad("Invalid side");
    }
    if !t.qty.is_finite() || t.qty <= 0.0 || t.qty.fract() != 0.0 {
        return bad("Quantity must be a positive whole number");
    }
    if t.qty > MAX_QTY {
        return bad("Quantity is too large");
    }
    let lot = inst.lot_size.max(1) as f64;
    if !is_equity(ex) && lot > 1.0 && t.qty % lot != 0.0 {
        return bad(format!("Quantity must be a multiple of the lot size ({lot})"));
    }
    let wire_qty = wire::to_wire_qty(t.qty, lot, ex);
    if wire_qty <= 0.0 {
        return bad("Quantity must be at least one lot");
    }
    let product = wire::product_to_wire(&t.product, ex).map_err(Error::Validation)?;
    if product == "MTF" && !is_equity(ex) {
        return bad("MTF is only available on NSE / BSE");
    }

    let tick = inst.tick_size;
    let (mut price, mut trigger) = (0.0, 0.0);
    if matches!(t.otype, OType::Limit | OType::StopLimit) {
        let Some(l) = pos(t.limit) else { return bad("Enter a valid limit price") };
        if !is_on_tick(l, tick) {
            return bad(format!("Price must be a multiple of the tick size ({tick})"));
        }
        price = l;
    }
    if matches!(t.otype, OType::Stop | OType::StopLimit) {
        let Some(st) = pos(t.stop) else { return bad("Enter a valid trigger price") };
        if !is_on_tick(st, tick) {
            return bad(format!("Trigger price must be a multiple of the tick size ({tick})"));
        }
        trigger = st;
    }
    if t.otype == OType::StopLimit && !matches!(variant, Variant::Gtt | Variant::GttOco) {
        if t.side == 1 && trigger > price {
            return bad("Trigger price must be smaller than price");
        }
        if t.side == -1 && trigger < price {
            return bad("Trigger price must be greater than price");
        }
    }

    let mut validity = match t.validity.to_ascii_uppercase().as_str() {
        "" | "DAY" => "DAY",
        "IOC" => "IOC",
        v => return bad(format!("Validity {v} is not supported (DAY or IOC)")),
    };

    let amo = amo_window && variant == Variant::Regular && product != "MTF";
    if amo_window && matches!(variant, Variant::Cover | Variant::Bracket | Variant::Iceberg) {
        return bad("Orders placed outside market hours are AMO only: cover, bracket and iceberg orders are not allowed");
    }
    if amo && trigger > 0.0 {
        return bad("Trigger price is not allowed in an AMO order");
    }
    if validity == "IOC" && (product == "MTF" || matches!(variant, Variant::Cover | Variant::Bracket) || amo) {
        warnings.push("IOC is not available here; the order is sent as DAY".to_string());
        validity = "DAY";
    }

    let mut disclosed_wire = 0.0;
    let disclosed = t.disclosed.unwrap_or(0.0);
    if disclosed > 0.0 {
        if !disclosed.is_finite() || disclosed.fract() != 0.0 {
            return bad("Disclosed quantity must be a whole number");
        }
        if ex == "NFO" || ex == "BFO" {
            return bad("Disclosed quantity is not allowed for F&O");
        }
        if ex == "MCX" && format!("{} {}", inst.instrument_type, inst.trading_symbol).to_ascii_uppercase().contains("FUT") {
            return bad("Disclosed quantity is not allowed for MCX futures");
        }
        if validity == "IOC" || matches!(variant, Variant::Cover | Variant::Bracket) || amo {
            return bad("Disclosed quantity needs a regular DAY order");
        }
        if disclosed > t.qty {
            return bad("Disclosed quantity must be <= quantity");
        }
        let min_frac = if ex == "MCX" { 0.25 } else { 0.1 };
        if disclosed < (t.qty * min_frac - 1e-9).ceil() {
            return bad(format!("Disclosed quantity must be >= {}% of the quantity", min_frac * 100.0));
        }
        disclosed_wire = wire::to_wire_qty(disclosed, lot, ex);
    }

    let slices = wire::freeze_slices(wire_qty, inst.freeze_qty);
    if slices > 1 && variant != Variant::Iceberg {
        warnings.push(format!("Max quantity per order is {}; the order will be sliced into {slices} orders", inst.freeze_qty.unwrap_or(0)));
    }

    Ok(Intent {
        variant,
        ex,
        token: inst.token.to_string(),
        side: t.side,
        price,
        trigger,
        product,
        validity,
        units: t.qty,
        wire_qty,
        disclosed_wire,
        amo,
        warnings,
        slices,
        t,
        inst,
    })
}

fn require_intraday_equity(i: &Intent, what: &str) -> Result<()> {
    if i.product != "MIS" {
        return bad(format!("{what} orders are intraday (MIS) only"));
    }
    if !is_equity(i.ex) {
        return bad(format!("{what} orders are only available on NSE / BSE"));
    }
    Ok(())
}

/* ---------------------------------------------------------------- bodies */

fn regular_body(c: &str, i: &Intent) -> Value {
    json!({
        "clientId": c, "exchange": i.ex, "instrumentToken": i.token, "orderSide": side_wire(i.side), "orderType": i.t.otype.wire(),
        "price": jnum(i.price), "triggerPrice": jnum(i.trigger), "product": i.product, "quantity": jnum(i.wire_qty),
        "validity": i.validity, "disclosedQuantity": jnum(i.disclosed_wire), "executionType": "REGULAR", "device": "web",
        "noOfLegs": 1, "gttPrice": "-0,0", "gttSlPrice": "0", "gttTargetPrice": "0",
    })
}

fn amo_body(c: &str, i: &Intent) -> Value {
    json!({
        "clientId": c, "exchange": i.ex, "instrumentToken": i.token, "orderSide": side_wire(i.side), "orderType": i.t.otype.wire(),
        "price": jnum(i.price), "product": i.product, "quantity": jnum(i.wire_qty), "validity": "DAY",
        "disclosedQuantity": jnum(i.disclosed_wire), "executionType": "AMO",
    })
}

/// Cover: SLM entry when market, else LIMIT; SL as an offset from the entry reference.
fn cover_parts(i: &Intent, ltp: Option<f64>) -> Result<(&'static str, f64, f64)> {
    require_intraday_equity(i, "Cover")?;
    if !matches!(i.t.otype, OType::Market | OType::Limit) {
        return bad("Cover orders are market or limit");
    }
    let Some(sl) = pos(i.t.stop_loss) else { return bad("Enter a stop loss") };
    if !is_on_tick(sl, i.inst.tick_size) {
        return bad(format!("Stop loss must be a multiple of the tick size ({})", i.inst.tick_size));
    }
    let reference = if i.t.otype == OType::Limit { Some(i.price) } else { ltp };
    let Some(reference) = pos(reference) else { return bad("No reference price for the stop loss (no last price available)") };
    let off = wire::cover_sl_value(i.side, reference, sl);
    if off <= 0.0 {
        return bad(if i.side == 1 { "Stoploss must be smaller than price" } else { "Stoploss must be greater than price" });
    }
    let market = i.t.otype == OType::Market;
    Ok((if market { "SLM" } else { "LIMIT" }, if market { 0.0 } else { i.price }, off))
}

/// Bracket: (orderType, stopLossValue, squareOffValue)
fn bracket_parts(i: &Intent) -> Result<(&'static str, f64, f64)> {
    require_intraday_equity(i, "Bracket")?;
    if !matches!(i.t.otype, OType::Limit | OType::StopLimit) {
        return bad("Bracket orders need a limit (or stop-limit) entry price");
    }
    let Some(sl) = pos(i.t.stop_loss) else { return bad("Enter a stop loss") };
    let Some(tp) = pos(i.t.take_profit) else { return bad("Enter a target") };
    let tick = i.inst.tick_size;
    if !is_on_tick(sl, tick) || !is_on_tick(tp, tick) {
        return bad(format!("Stop loss and target must be multiples of the tick size ({tick})"));
    }
    let side = f64::from(i.side);
    if (i.price - sl) * side <= 0.0 {
        return bad(if i.side == 1 { "Stoploss must be smaller than price" } else { "Stoploss must be greater than price" });
    }
    if (tp - i.price) * side <= 0.0 {
        return bad(if i.side == 1 { "Target must be greater than price" } else { "Target must be smaller than price" });
    }
    let (slv, sqv) = wire::bracket_offsets(i.side, i.price, sl, tp);
    Ok((if i.t.otype == OType::StopLimit { "SL" } else { "LIMIT" }, slv, sqv))
}

fn iceberg_legs(i: &mut Intent) -> Result<u64> {
    if i.ex == "MCX" {
        return bad("Iceberg orders are not available on MCX");
    }
    if i.product == "MTF" {
        return bad("Iceberg orders are not available for MTF");
    }
    if !matches!(i.t.otype, OType::Limit | OType::StopLimit) {
        return bad("Iceberg orders are limit (or stop-limit) only");
    }
    let min = i.slices;
    let legs = i.t.legs.unwrap_or(min);
    if legs == 0 {
        return bad("Number of legs must be a positive whole number");
    }
    if legs < min {
        return bad(format!("At least {min} legs are needed for this quantity (freeze limit {})", i.inst.freeze_qty.unwrap_or(0)));
    }
    if legs as f64 > i.wire_qty {
        return bad("Number of legs cannot exceed the quantity");
    }
    if is_equity(i.ex) && i.price * i.units < 100_000.0 {
        i.warnings.push("Equity iceberg orders require a minimum value of Rs 1,00,000".into());
    }
    if (i.ex == "NFO" || i.ex == "BFO") && i.wire_qty / (i.inst.lot_size.max(1) as f64) < 5.0 {
        i.warnings.push("F&O iceberg orders require a minimum of 5 lots".into());
    }
    i.warnings.push(format!("This order will be placed into {legs} legs of {} each", (i.wire_qty / legs as f64).ceil()));
    Ok(legs)
}

fn gtt_fields(c: &str, i: &Intent, oco: bool) -> Result<serde_json::Map<String, Value>> {
    if !is_equity(i.ex) {
        return bad("GTT orders are only available on NSE / BSE");
    }
    if i.product != "CNC" {
        return bad("GTT orders are delivery (CNC) only");
    }
    if i.t.otype != OType::StopLimit {
        return bad("GTT needs a trigger price and an order price");
    }
    let mut o = json!({
        "clientId": c, "disclosedQuantity": 0, "exchange": i.ex, "expiryTime": "string", "instrumentToken": i.token,
        "marketProtectionPercentage": 0, "orderSide": side_wire(i.side), "orderType": "LIMIT", "price": jnum(i.price),
        "product": "CNC", "quantity": jnum(i.wire_qty), "slOrderPrice": 0, "slOrderQuantity": 0, "slTriggerPrice": 0,
        "triggerPrice": jnum(i.trigger), "userOrderId": 0,
    });
    let m = o.as_object_mut().expect("object");
    if !oco {
        m.insert("actionType".into(), json!("single_order"));
        return Ok(m.clone());
    }
    if i.side != -1 {
        return bad("GTT with stop loss and target (OCO) is available for SELL only");
    }
    let (Some(slp), Some(slt)) = (pos(i.t.sl_price), pos(i.t.sl_trigger)) else { return bad("Enter the stop-loss price and trigger") };
    let tick = i.inst.tick_size;
    if !is_on_tick(slp, tick) || !is_on_tick(slt, tick) {
        return bad(format!("Stop-loss prices must be multiples of the tick size ({tick})"));
    }
    if slt >= i.trigger {
        return bad("Stop-loss trigger must be below the target trigger");
    }
    m.insert("slOrderPrice".into(), jnum(fix(slp, 2)));
    m.insert("slTriggerPrice".into(), jnum(fix(slt, 2)));
    m.insert("slOrderQuantity".into(), jnum(i.wire_qty));
    m.insert("price".into(), jnum(fix(i.price, 2)));
    m.insert("triggerPrice".into(), jnum(fix(i.trigger, 2)));
    Ok(m.clone())
}

fn mk(kind: &str, method: &'static str, path: &str, body: Value, i: &Intent) -> Plan {
    Plan { method, path: path.into(), query: vec![], body: Some(body), kind: kind.into(), warnings: i.warnings.clone(), slices: i.slices }
}

/* ---------------------------------------------------------------- place */

pub fn plan_place(t: &Ticket, ctx: &Ctx) -> Result<Plan> {
    let mut i = build_intent(t, ctx.inst, ctx.amo, None)?;
    let c = ctx.client_id;
    Ok(match i.variant {
        Variant::Regular if i.amo => mk("amo", "POST", "v1/orderapis/placeAMOOrder", amo_body(c, &i), &i),
        Variant::Regular => mk("regular", "POST", "v1/orderapis/placeOrder", regular_body(c, &i), &i),
        Variant::Cover => {
            let (ot, price, slv) = cover_parts(&i, ctx.ltp)?;
            let body = json!({
                "clientId": c, "exchange": i.ex, "instrumentToken": i.token, "orderSide": side_wire(i.side), "orderType": ot,
                "price": jnum(price), "product": "MIS", "quantity": jnum(i.wire_qty), "disclosedQuantity": 0, "validity": "DAY",
                "stopLossValue": jnum(slv), "trailingStopLoss": 0, "userOrderId": UOID_COVER,
            });
            mk("cover", "POST", "v1/orderapis/placeCOOrder", body, &i)
        }
        Variant::Bracket => {
            let (ot, slv, sqv) = bracket_parts(&i)?;
            let body = json!({
                "clientId": c, "exchange": i.ex, "instrumentToken": i.token, "orderSide": side_wire(i.side), "orderType": ot,
                "price": jnum(i.price), "product": "MIS", "quantity": jnum(i.wire_qty), "disclosedQuantity": 0, "isTrailing": false,
                "trailingStopLoss": "0", "squareOffValue": jnum(sqv), "stopLossValue": jnum(slv), "triggerPrice": jnum(i.trigger),
                "userOrderId": UOID_BRACKET, "validity": "DAY",
            });
            mk("bracket", "POST", "v1/orderapis/placeBOOrder", body, &i)
        }
        Variant::Iceberg => {
            let legs = iceberg_legs(&mut i)?;
            let body = json!({
                "clientId": c, "device": "WEB", "disclosedQuantity": 0, "exchange": i.ex, "executionType": "ICEBERG", "gttPrice": "0,0",
                "instrumentToken": i.token, "marketProtectionPercentage": 0, "noOfLegs": legs.to_string(), "orderSide": side_wire(i.side),
                "orderType": i.t.otype.wire(), "price": jnum(i.price).to_string(), "product": i.product,
                "quantity": jnum(i.wire_qty).to_string(), "triggerPrice": jnum(i.trigger), "userOrderId": 0, "validity": i.validity,
            });
            mk("iceberg", "POST", "v1/orderapis/createIcebergOrder", body, &i)
        }
        Variant::Gtt => mk("gtt", "POST", "v1/orderapis/createGTTOrder", Value::Object(gtt_fields(c, &i, false)?), &i),
        Variant::GttOco => mk("gtt-oco", "POST", "v1/orderapis/PlaceGTTOcoOrder", Value::Object(gtt_fields(c, &i, true)?), &i),
    })
}

/* ---------------------------------------------------------------- modify */

/// Order-row identity fields every modify carries. `lastActivityReference` is a 19-digit integer: it is copied
/// through as the exact JSON value the server sent (serde_json keeps i64/u64 exact).
fn row_meta(row: &Row) -> serde_json::Map<String, Value> {
    let mut m = serde_json::Map::new();
    m.insert("omsOrderId".into(), json!(s(row.get("omsOrderId"))));
    m.insert("exchangeOrderId".into(), json!(s(row.get("exchangeOrderId"))));
    m.insert("filledQuantity".into(), jnum(num(row.get("filledQuantity"))));
    m.insert("remainingQuantity".into(), jnum(num(row.get("remainingQuantity"))));
    let lar = match row.get("lastActivityReference") {
        Some(v @ Value::Number(_)) => v.clone(),
        Some(Value::String(x)) if x.chars().all(|c| c.is_ascii_digit()) && !x.is_empty() => {
            x.parse::<u64>().map(Value::from).unwrap_or_else(|_| Value::String(x.clone()))
        }
        _ => json!(0),
    };
    m.insert("lastActivityReference".into(), lar);
    m
}

fn merge(mut a: Value, b: serde_json::Map<String, Value>) -> Value {
    if let Some(o) = a.as_object_mut() {
        for (k, v) in b {
            o.insert(k, v);
        }
    }
    a
}

/// Modify a working order. `row` is the raw order-book row; `t` the new ticket (side from the row).
pub fn plan_modify(t: &Ticket, row: &Row, ctx: &Ctx, parent_ref: Option<f64>) -> Result<Plan> {
    let exec = wire::exec_type(row);
    let leg = s(row.get("legOrderIndicator")).to_ascii_uppercase();
    let c = ctx.client_id;
    if (exec == "CO" || exec == "BO") && (leg == "SECOND" || leg == "THIRD") {
        return plan_leg_modify(t, row, &exec, &leg, ctx, parent_ref);
    }
    let mut t = t.clone();
    if row.get("product").is_some() {
        let p = s(row.get("product")).to_ascii_uppercase();
        t.product = p.strip_prefix("BO_").or_else(|| p.strip_prefix("CO_")).unwrap_or(&p).to_string();
    }
    t.variant = match exec.as_str() {
        "CO" => Variant::Cover,
        "BO" => Variant::Bracket,
        "ICEBERG" => Variant::Iceberg,
        _ => Variant::Regular,
    };
    let mut i = build_intent(&t, ctx.inst, exec == "AMO", Some(t.variant))?;
    Ok(match exec.as_str() {
        "REGULAR" => {
            let mut b = regular_body(c, &i);
            b.as_object_mut().expect("object").remove("orderSide");
            let b = merge(b, row_meta(row));
            mk("regular", "POST", "v1/orderapis/modifyOrder", b, &i)
        }
        "AMO" => {
            let mut b = amo_body(c, &i);
            b.as_object_mut().expect("object").insert("omsOrderId".into(), json!(s(row.get("omsOrderId"))));
            mk("amo", "POST", "v1/orderapis/modifyAMOOrder", b, &i)
        }
        "CO" => {
            let (ot, price, slv) = cover_parts(&i, ctx.ltp)?;
            let b = json!({
                "clientId": c, "exchange": i.ex, "instrumentToken": i.token, "orderSide": side_wire(i.side), "orderType": ot,
                "price": jnum(price), "product": "MIS", "quantity": jnum(i.wire_qty), "disclosedQuantity": 0, "validity": "DAY",
                "stopLossValue": jnum(slv), "trailingStopLoss": 0,
            });
            let mut b = merge(b, row_meta(row));
            let o = b.as_object_mut().expect("object");
            o.insert("legOrderIndicator".into(), json!(s(row.get("legOrderIndicator"))));
            o.insert("executionType".into(), json!("CO"));
            o.insert("triggerPrice".into(), json!(0));
            mk("cover", "POST", "v1/orderapis/modifyCOOrder", b, &i)
        }
        "BO" => {
            let (ot, _, _) = bracket_parts(&i)?;
            let side = f64::from(i.side);
            let signed_sl = wire::cover_sl_value(i.side, i.price, i.t.stop_loss.unwrap_or(0.0));
            let signed_tp = fix((i.t.take_profit.unwrap_or(0.0) - i.price) * side, 2);
            let row_type = s(row.get("orderType"));
            let b = json!({
                "clientId": c, "exchange": i.ex, "instrumentToken": i.token, "orderSide": side_wire(i.side),
                "orderType": if row_type.is_empty() { ot.to_string() } else { row_type }, "price": jnum(i.price), "product": "MIS",
                "quantity": jnum(i.wire_qty), "disclosedQuantity": 0, "isTrailing": false, "trailingStopLoss": 0,
                "squareOffValue": jnum(signed_tp), "stopLossValue": jnum(signed_sl), "triggerPrice": jnum(i.trigger), "validity": "DAY",
            });
            mk("bracket", "POST", "v1/orderapis/modifyBOOrder", merge(b, row_meta(row)), &i)
        }
        "ICEBERG" => {
            let legs = iceberg_legs(&mut i)?;
            let b = json!({
                "clientId": c, "device": "WEB", "disclosedQuantity": 0, "exchange": i.ex, "executionType": "ICEBERG", "gttPrice": "0,0",
                "instrumentToken": i.inst.token, "marketProtectionPercentage": 0, "noOfLegs": legs.to_string(),
                "orderSide": side_wire(i.side), "orderType": i.t.otype.wire(), "price": jnum(i.price).to_string(), "product": i.product,
                "quantity": jnum(i.wire_qty), "triggerPrice": jnum(i.trigger), "userOrderId": 0, "validity": i.validity,
            });
            let mut b = merge(b, row_meta(row));
            b.as_object_mut().expect("object").insert("stopLossValue".into(), jnum(num(row.get("stopLossValue"))));
            mk("iceberg", "PUT", "v1/orderapis/modifyIcebergOrder", b, &i)
        }
        other => return bad(format!("Orders of execution type \"{other}\" cannot be modified here")),
    })
}

/// BO / CO child legs: only the stop-loss (SECOND) / target (THIRD) price is editable.
fn plan_leg_modify(t: &Ticket, row: &Row, exec: &str, leg: &str, ctx: &Ctx, parent_ref: Option<f64>) -> Result<Plan> {
    let inst = ctx.inst;
    let ex = exchange_name(inst.exchange);
    let wire_type = s(row.get("orderType")).to_ascii_uppercase();
    let trigger = t.stop.unwrap_or_else(|| num(row.get("triggerPrice")));
    let price = t.limit.unwrap_or_else(|| num(row.get("price")));
    if pos(Some(if wire_type == "SLM" { trigger } else { price })).is_none() {
        return bad("Enter a valid price");
    }
    if !is_on_tick(price, inst.tick_size) || (trigger > 0.0 && !is_on_tick(trigger, inst.tick_size)) {
        return bad(format!("Price must be a multiple of the tick size ({})", inst.tick_size));
    }
    let offset = match parent_ref {
        Some(r) => {
            let px = if wire_type == "SLM" || leg == "SECOND" { if trigger != 0.0 { trigger } else { price } } else { price };
            fix((px - r).abs(), 2)
        }
        None => num(row.get(if leg == "SECOND" { "stopLossValue" } else { "squareOffValue" })),
    };
    let b = json!({
        "clientId": ctx.client_id, "exchange": ex, "instrumentToken": inst.token.to_string(), "orderSide": side_wire(t.side),
        "orderType": wire_type, "price": jnum(price), "product": "MIS",
        "quantity": jnum(wire::to_wire_qty(t.qty, inst.lot_size.max(1) as f64, ex)), "disclosedQuantity": 0, "validity": "DAY",
        "trailingStopLoss": 0,
    });
    let mut b = merge(b, row_meta(row));
    let o = b.as_object_mut().expect("object");
    o.insert("legOrderIndicator".into(), json!(leg));
    o.insert("executionType".into(), json!(exec));
    o.insert("triggerPrice".into(), jnum(trigger));
    o.insert("stopLossValue".into(), jnum(if leg == "SECOND" { offset } else { num(row.get("stopLossValue")) }));
    if exec == "BO" {
        o.insert("isTrailing".into(), json!(false));
        o.insert("squareOffValue".into(), jnum(if leg == "THIRD" { offset } else { num(row.get("squareOffValue")) }));
    }
    let (path, kind) = if exec == "CO" { ("v1/orderapis/modifyCOOrder", "cover-leg") } else { ("v1/orderapis/modifyBOOrder", "bracket-leg") };
    Ok(Plan { method: "POST", path: path.into(), query: vec![], body: Some(b), kind: kind.into(), warnings: vec![], slices: 1 })
}

/// GTT modify: `{actionType, expiryTime, id, order}` with the create fields.
pub fn plan_modify_gtt(t: &Ticket, gtt_row: &Row, ctx: &Ctx) -> Result<Plan> {
    let oco = s(gtt_row.get("actionType")) == "oco";
    let i = build_intent(t, ctx.inst, false, Some(if oco { Variant::GttOco } else { Variant::Gtt }))?;
    let mut fields = gtt_fields(ctx.client_id, &i, oco)?;
    fields.remove("actionType");
    Ok(Plan {
        method: "POST",
        path: "v1/orderapis/modifyGTTOrder".into(),
        query: vec![],
        body: Some(json!({"actionType": if oco { "oco" } else { "single_order" }, "expiryTime": s(gtt_row.get("expiryTime")),
            "id": s(gtt_row.get("id")), "order": fields})),
        kind: if oco { "gtt-oco" } else { "gtt" }.into(),
        warnings: i.warnings,
        slices: 1,
    })
}

/* ---------------------------------------------------------------- cancel / exit / convert */

pub fn plan_cancel_gtt(gtt_row: &Row, client_id: &str) -> Plan {
    let exec = gtt_row.get("order").map(|o| s(o.get("executionType"))).unwrap_or_default();
    Plan {
        method: "POST",
        path: "v1/orderapis/cancelGTTOrder".into(),
        query: vec![],
        body: Some(json!({"clientId": client_id, "executionType": exec, "id": s(gtt_row.get("id"))})),
        kind: "gtt-cancel".into(),
        warnings: vec![],
        slices: 1,
    }
}

/// Cancel routing by executionType. REGULAR / AMO rows are batched into one cancelPendingOrders call; BO / CO / SPREAD
/// use their exit endpoints; ICEBERG uses DELETE cancelIcebergOrder.
pub fn plan_cancel(rows: &[&Row], client_id: &str) -> Result<Vec<Plan>> {
    let mut steps = vec![];
    let mut batch = vec![];
    let single = rows.len() == 1;
    let step =
        |path: &str, body: Value| Plan { method: "POST", path: path.into(), query: vec![], body: Some(body), kind: "exit".into(), warnings: vec![], slices: 1 };
    for row in rows {
        let exec = wire::exec_type(row);
        let oms = s(row.get("omsOrderId"));
        let leg = s(row.get("legOrderIndicator"));
        let exo = s(row.get("exchangeOrderId"));
        match exec.as_str() {
            "REGULAR" | "AMO" => batch.push(json!({"executionType": exec, "omsOrderId": oms})),
            "BO" => {
                // Exit only a single selection or the target leg; the exit closes the other legs.
                if single || leg.eq_ignore_ascii_case("THIRD") {
                    steps.push(step(
                        "v1/orderapis/exitBOOrder",
                        json!({"clientId": client_id, "exchangeOrderId": exo, "legOrderIndicator": leg, "omsOrderId": oms, "status": "CONFIRMED"}),
                    ));
                }
            }
            "CO" => steps
                .push(step("v1/orderapis/exitCOOrder", json!({"clientId": client_id, "exchangeOrderId": exo, "legOrderIndicator": leg, "omsOrderId": oms}))),
            "SPREAD" => steps.push(step(
                "v1/orderapis/exitSpreadOrder",
                json!({"clientId": client_id, "exchangeOrderId": exo, "legOrderIndicator": leg, "omsOrderId": oms, "status": "CONFIRMED"}),
            )),
            "ICEBERG" => steps.push(Plan {
                method: "DELETE",
                path: "v1/orderapis/cancelIcebergOrder".into(),
                query: vec![("clientId".into(), client_id.into()), ("omsOrderId".into(), oms)],
                body: None,
                kind: "cancel".into(),
                warnings: vec![],
                slices: 1,
            }),
            other => return bad(format!("Orders of execution type \"{other}\" cannot be cancelled here")),
        }
    }
    if !batch.is_empty() {
        steps.insert(
            0,
            Plan {
                method: "POST",
                path: "v1/orderapis/cancelPendingOrders".into(),
                query: vec![],
                body: Some(json!({"clientId": client_id, "orders": batch})),
                kind: "cancel".into(),
                warnings: vec![],
                slices: 1,
            },
        );
    }
    Ok(steps)
}

pub struct SquareOff {
    pub exchange: String,
    pub token: u64,
    /// Signed wire quantity, as the position row carries it.
    pub net: f64,
    pub product: String,
}

/// squareOffPositions: `orderSideInitial` is the ORIGINAL side (the server places the opposite). CNC shorts skipped.
pub fn plan_square_off(list: &[SquareOff], client_id: &str) -> Option<Plan> {
    let positions: Vec<Value> = list
        .iter()
        .filter(|p| p.net != 0.0 && !(p.product.eq_ignore_ascii_case("CNC") && p.net < 0.0))
        .map(|p| {
            json!({"clientId": client_id, "exchange": p.exchange, "instrumentToken": p.token, "netQuantity": jnum(p.net),
                "orderSideInitial": if p.net > 0.0 { "BUY" } else { "SELL" }, "product": p.product})
        })
        .collect();
    if positions.is_empty() {
        return None;
    }
    Some(Plan {
        method: "POST",
        path: "v1/orderapis/squareOffPositions".into(),
        query: vec![],
        body: Some(json!({"clientId": client_id, "positions": positions})),
        kind: "square-off".into(),
        warnings: vec![],
        slices: 1,
    })
}

pub struct Convert {
    pub exchange: String,
    pub token: u64,
    pub product: String,
    pub new_product: String,
    pub net: f64,
    pub multiplier: f64,
    /// Units to convert (default: the whole position).
    pub units: Option<f64>,
    pub carried_forward: bool,
}

pub fn plan_convert(i: &Convert, client_id: &str) -> Result<Plan> {
    let mult = if i.multiplier > 0.0 { i.multiplier } else { 1.0 };
    let max = (i.net * mult).abs();
    let units = i.units.unwrap_or(max);
    if units <= 0.0 || units > max + 1e-9 {
        return bad(format!("Quantity must be between 1 and {max}"));
    }
    let p = i.product.to_ascii_uppercase();
    if matches!(p.as_str(), "MTF" | "BO_MIS" | "CO_MIS") {
        return bad(format!("{} positions cannot be converted", i.product));
    }
    if p == "CNC" && i.net < 0.0 {
        return bad("A short CNC position cannot be converted");
    }
    Ok(Plan {
        method: "POST",
        path: "v1/portfolioapis/convertPositions".into(),
        query: vec![],
        body: Some(json!({
            "clientId": client_id, "exchange": i.exchange, "instrumentToken": i.token, "newProduct": i.new_product,
            "orderSide": if i.net > 0.0 { "BUY" } else { "SELL" }, "product": i.product, "quantity": jnum((units / mult).abs()),
            "validity": if i.carried_forward { "CF" } else { "DAY" },
        })),
        kind: "convert".into(),
        warnings: vec![],
        slices: 1,
    })
}

/* ---------------------------------------------------------------- previews */

/// marginCalculations body for one leg (spec 02 §7.2).
pub fn margin_body(t: &Ticket, inst: &Instrument, reference_price: f64) -> Result<Value> {
    let ex = exchange_name(inst.exchange);
    let product = wire::product_to_wire(&t.product, ex).map_err(Error::Validation)?;
    let lot = inst.lot_size.max(1) as f64;
    Ok(json!({"data": [{
        "exchange": ex, "mode": "NEW", "price": format!("{reference_price:.2}"), "product": wire::margin_product_code(product),
        "quantity": jnum(wire::to_wire_qty(t.qty, lot, ex)).to_string(), "segment": wire::margin_segment(ex),
        "series": inst.instrument_type, "side": side_wire(t.side), "symbol": inst.trading_symbol, "token": inst.token.to_string(),
        "underlying": inst.underlying_token.unwrap_or(0).to_string(),
    }]}))
}

/// Required margin from a marginCalculations response.
pub fn margin_required(data: &Value, ex: &str) -> Option<f64> {
    let m = crate::util::find_key(data, "combinedMargin", 3)?;
    let f = |k: &str| num(m.get(k));
    let mut total = f("deliveryMargin") + f("exposureMargin") + f("span") + f("premiumMargin") + f("varMargin");
    if ex == "MCX" {
        total += f("additionalMargin");
    }
    Some(fix(total, 2))
}

/// brokerCharges body (spec 02 §7.3).
pub fn charges_body(t: &Ticket, inst: &Instrument, price: f64, client_id: &str) -> Result<Value> {
    let ex = exchange_name(inst.exchange);
    let product = wire::product_to_wire(&t.product, ex).map_err(Error::Validation)?;
    let segment = match ex {
        "CDS" => "currency",
        "MCX" => "commodity",
        _ => "equity",
    };
    let sub = if is_equity(ex) {
        if product == "MIS" { "intraday" } else { "delivery" }
    } else if inst.trading_symbol.to_ascii_uppercase().ends_with("FUT") {
        "futures"
    } else {
        "options"
    };
    let lot = inst.lot_size.max(1) as f64;
    let qty = if ex == "MCX" { t.qty * inst.trading_unit_factor.unwrap_or(1.0) } else { t.qty };
    let up = inst.symbol.to_ascii_uppercase();
    let group = match () {
        _ if ex != "MCX" => 1,
        _ if up.starts_with("CASTORSEED") => 2,
        _ if up.starts_with("KAPAS") => 3,
        _ if up.starts_with("PEPPER") => 4,
        _ if up.starts_with("RBDPALM") => 5,
        _ => 1,
    };
    Ok(json!({
        "clientId": client_id, "exchange": match ex { "NFO" => "NSE", "BFO" => "BSE", e => e }, "segment": segment,
        "subSegment": sub, "process": side_wire(t.side), "product": if product == "MTF" { "MTF" } else { "" },
        "price": jnum(fix(price, 2)), "quantity": jnum(qty), "lot": jnum(t.qty / lot), "perLotQuantity": jnum(lot), "groupInfo": group,
        "agriType": ex == "MCX" && inst.agri,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::instruments::normalize;

    fn inst(v: Value) -> Instrument {
        normalize(v.as_object().unwrap(), None, false).unwrap()
    }
    fn reliance() -> Instrument {
        inst(json!({"exchange": "NSE", "token": 2885, "tradingSymbol": "RELIANCE-EQ", "symbol": "RELIANCE", "tickSize": 0.05, "boardLotQuantity": 1}))
    }
    fn nifty_opt() -> Instrument {
        inst(json!({"exchange": "NFO", "token": 45678, "tradingSymbol": "NIFTY26DEC24850CE", "symbol": "NIFTY", "tickSize": 0.05,
            "boardLotQuantity": 75, "freeze": 1800, "strike": 2485000}))
    }
    fn ctx<'a>(i: &'a Instrument, amo: bool) -> Ctx<'a> {
        Ctx { client_id: "C1", inst: i, ltp: Some(1500.0), amo }
    }
    fn body(p: &Plan) -> &serde_json::Map<String, Value> {
        p.body.as_ref().unwrap().as_object().unwrap()
    }

    #[test]
    fn regular_limit_body() {
        let r = reliance();
        let mut t = Ticket::new(1, OType::Limit, 10.0);
        t.limit = Some(1500.05);
        t.product = "CNC".into();
        let p = plan_place(&t, &ctx(&r, false)).unwrap();
        assert_eq!(p.path, "v1/orderapis/placeOrder");
        let b = serde_json::to_string(p.body.as_ref().unwrap()).unwrap();
        assert_eq!(
            b,
            r#"{"clientId":"C1","exchange":"NSE","instrumentToken":"2885","orderSide":"BUY","orderType":"LIMIT","price":1500.05,"triggerPrice":0,"product":"CNC","quantity":10,"validity":"DAY","disclosedQuantity":0,"executionType":"REGULAR","device":"web","noOfLegs":1,"gttPrice":"-0,0","gttSlPrice":"0","gttTargetPrice":"0"}"#
        );
    }

    #[test]
    fn amo_routing_and_rules() {
        let r = reliance();
        let t = Ticket::new(-1, OType::Market, 5.0);
        let p = plan_place(&t, &ctx(&r, true)).unwrap();
        assert_eq!(p.kind, "amo");
        assert_eq!(body(&p)["executionType"], "AMO");
        assert!(!body(&p).contains_key("triggerPrice"));
        let mut t = Ticket::new(1, OType::StopLimit, 5.0);
        t.limit = Some(100.0);
        t.stop = Some(99.0);
        assert!(plan_place(&t, &ctx(&r, true)).is_err());
    }

    #[test]
    fn validation_rules() {
        let n = nifty_opt();
        let mut t = Ticket::new(1, OType::Limit, 70.0);
        t.limit = Some(100.0);
        assert!(plan_place(&t, &ctx(&n, false)).unwrap_err().to_string().contains("lot size"));
        t.qty = 75.0;
        t.limit = Some(100.03);
        assert!(plan_place(&t, &ctx(&n, false)).unwrap_err().to_string().contains("tick"));
        let mut t = Ticket::new(1, OType::StopLimit, 75.0);
        t.limit = Some(100.0);
        t.stop = Some(101.0);
        assert!(plan_place(&t, &ctx(&n, false)).unwrap_err().to_string().contains("Trigger"));
        let mut t = Ticket::new(1, OType::Limit, 3675.0);
        t.limit = Some(100.0);
        let p = plan_place(&t, &ctx(&n, false)).unwrap();
        assert_eq!(p.slices, 3);
        assert_eq!(body(&p)["product"], "NRML");
    }

    #[test]
    fn cover_and_bracket() {
        let r = reliance();
        let mut t = Ticket::new(1, OType::Market, 10.0);
        t.product = "MIS".into();
        t.stop_loss = Some(1490.0);
        let p = plan_place(&t, &ctx(&r, false)).unwrap();
        assert_eq!(p.kind, "cover");
        assert_eq!(body(&p)["orderType"], "SLM");
        assert_eq!(body(&p)["stopLossValue"], 10);
        let mut t = Ticket::new(-1, OType::Limit, 10.0);
        t.product = "MIS".into();
        t.limit = Some(1500.0);
        t.stop_loss = Some(1510.0);
        t.take_profit = Some(1480.0);
        let p = plan_place(&t, &ctx(&r, false)).unwrap();
        assert_eq!(p.path, "v1/orderapis/placeBOOrder");
        assert_eq!(body(&p)["squareOffValue"], 20);
        assert_eq!(body(&p)["stopLossValue"], 10);
        t.product = "CNC".into();
        assert!(plan_place(&t, &ctx(&r, false)).is_err());
    }

    #[test]
    fn iceberg_and_gtt() {
        let n = nifty_opt();
        let mut t = Ticket::new(1, OType::Limit, 3675.0);
        t.limit = Some(100.0);
        t.variant = Variant::Iceberg;
        let p = plan_place(&t, &ctx(&n, false)).unwrap();
        assert_eq!(body(&p)["noOfLegs"], "3");
        assert_eq!(body(&p)["quantity"], "3675");
        t.legs = Some(2);
        assert!(plan_place(&t, &ctx(&n, false)).is_err());

        let r = reliance();
        let mut t = Ticket::new(-1, OType::StopLimit, 10.0);
        t.limit = Some(1600.0);
        t.stop = Some(1605.0);
        t.product = "CNC".into();
        t.variant = Variant::GttOco;
        t.sl_price = Some(1400.0);
        t.sl_trigger = Some(1405.0);
        let p = plan_place(&t, &ctx(&r, false)).unwrap();
        assert_eq!(p.path, "v1/orderapis/PlaceGTTOcoOrder");
        assert_eq!(body(&p)["slOrderQuantity"], 10);
        assert!(!body(&p).contains_key("actionType"));
        t.variant = Variant::Gtt;
        assert_eq!(body(&plan_place(&t, &ctx(&r, false)).unwrap())["actionType"], "single_order");
    }

    #[test]
    fn modify_keeps_exact_activity_reference() {
        let r = reliance();
        let row: Row = serde_json::from_str(
            r#"{"omsOrderId":"O1","exchangeOrderId":"E1","executionType":"REGULAR","product":"CNC","lastActivityReference":1402567890123456789,"filledQuantity":0,"remainingQuantity":10,"orderSide":"BUY"}"#,
        )
        .unwrap();
        let mut t = Ticket::new(1, OType::Limit, 10.0);
        t.limit = Some(1490.0);
        let p = plan_modify(&t, &row, &ctx(&r, false), None).unwrap();
        let text = serde_json::to_string(p.body.as_ref().unwrap()).unwrap();
        assert!(text.contains("\"lastActivityReference\":1402567890123456789"));
        assert!(!text.contains("orderSide"));
        assert_eq!(p.path, "v1/orderapis/modifyOrder");
    }

    #[test]
    fn cancel_routing() {
        let a: Row = serde_json::from_value(json!({"omsOrderId": "A", "executionType": "REGULAR"})).unwrap();
        let b: Row = serde_json::from_value(json!({"omsOrderId": "B", "executionType": "AMO"})).unwrap();
        let c: Row = serde_json::from_value(json!({"omsOrderId": "C", "executionType": "ICEBERG"})).unwrap();
        let d: Row = serde_json::from_value(json!({"omsOrderId": "D", "executionType": "BO", "legOrderIndicator": "SECOND"})).unwrap();
        let steps = plan_cancel(&[&a, &b, &c, &d], "C1").unwrap();
        assert_eq!(steps.len(), 2);
        assert_eq!(steps[0].path, "v1/orderapis/cancelPendingOrders");
        assert_eq!(steps[0].body.as_ref().unwrap()["orders"].as_array().unwrap().len(), 2);
        assert_eq!(steps[1].method, "DELETE");
    }

    #[test]
    fn square_off_and_convert() {
        let p = plan_square_off(
            &[
                SquareOff { exchange: "NSE".into(), token: 1, net: 10.0, product: "MIS".into() },
                SquareOff { exchange: "NSE".into(), token: 2, net: -5.0, product: "CNC".into() },
            ],
            "C1",
        )
        .unwrap();
        assert_eq!(p.body.as_ref().unwrap()["positions"].as_array().unwrap().len(), 1);
        let c = plan_convert(
            &Convert {
                exchange: "NFO".into(),
                token: 9,
                product: "NRML".into(),
                new_product: "MIS".into(),
                net: 2.0,
                multiplier: 75.0,
                units: None,
                carried_forward: true,
            },
            "C1",
        )
        .unwrap();
        assert_eq!(c.body.as_ref().unwrap()["quantity"], 2);
        assert_eq!(c.body.as_ref().unwrap()["validity"], "CF");
    }
}
