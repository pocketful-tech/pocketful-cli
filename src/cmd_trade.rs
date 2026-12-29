//! buy / sell / margin / modify / cancel / exit / convert / gtt. Every write goes through `App::confirm`.

use crate::app::App;
use crate::cli::{AmoMode, CancelArgs, ConvertArgs, ExitArgs, GttArgs, GttCmd, MarginArgs, ModifyArgs, OrderArgs, Product, SideArg};
use crate::error::{Error, Result};
use crate::instruments::{Instrument, exchange_name};
use crate::out::{Style, Table, col, m2, money, rcol, styled};
use crate::planner::{self, Ctx, OType, Plan, Ticket, Variant};
use crate::util::{Row, find_key, num, s};
use crate::wire;
use serde_json::{Value, json};
use std::time::{Duration, Instant};

pub fn product_str(p: Option<Product>, mis: bool) -> String {
    if mis { "MIS".into() } else { p.map(|x| x.as_str().to_string()).unwrap_or_default() }
}

pub fn units(qty: f64, lots: bool, inst: &Instrument) -> f64 {
    if lots { qty * inst.lot_size.max(1) as f64 } else { qty }
}

/// Order type from the price / trigger flags.
pub fn otype(price: Option<f64>, trigger: Option<f64>) -> OType {
    match (price, trigger) {
        (Some(_), Some(_)) => OType::StopLimit,
        (None, Some(_)) => OType::Stop,
        (Some(_), None) => OType::Limit,
        (None, None) => OType::Market,
    }
}

pub fn describe(t: &Ticket, inst: &Instrument, plan: &Plan) -> String {
    let side = if t.side == 1 { "BUY" } else { "SELL" };
    let px = match t.otype {
        OType::Market => "MARKET".to_string(),
        OType::Limit => format!("LIMIT @ {}", m2(t.limit.unwrap_or(0.0))),
        OType::Stop => format!("SL-M trigger {}", m2(t.stop.unwrap_or(0.0))),
        OType::StopLimit => format!("SL @ {} trigger {}", m2(t.limit.unwrap_or(0.0)), m2(t.stop.unwrap_or(0.0))),
    };
    let field = |k: &str| plan.body.as_ref().map(|b| s(b.get(k))).unwrap_or_default();
    let tail = [field("product"), field("validity")].iter().filter(|x| !x.is_empty()).cloned().collect::<Vec<_>>().join("  ");
    let kind = match plan.kind.as_str() {
        "regular" => String::new(),
        k => format!("  [{}]", k.to_ascii_uppercase()),
    };
    format!("{side} {} {}  {px}{}{kind}", money(t.qty, 0), inst.id(), if tail.is_empty() { String::new() } else { format!("  {tail}") })
}

/// Order id from a place / modify response.
pub fn order_id(v: &Value) -> Option<String> {
    for k in ["omsOrderId", "orderId", "oms_order_id", "order_id", "id"] {
        if let Some(x) = find_key(v, k, 3) {
            let t = s(Some(x));
            if !t.is_empty() {
                return Some(t);
            }
        }
    }
    None
}

pub struct Preview {
    pub ltp: f64,
    pub margin: Option<f64>,
    pub charges: Option<f64>,
    pub available: Option<f64>,
}

pub fn preview(app: &mut App, t: &Ticket, inst: &Instrument, ltp: f64) -> Preview {
    let c = app.session().unwrap_or_default();
    let px = t.limit.or(t.stop).unwrap_or(ltp);
    let reference = if matches!(t.otype, OType::StopLimit) { t.limit.unwrap_or(0.0).max(t.stop.unwrap_or(0.0)) } else { px };
    let margin = planner::margin_body(t, inst, reference)
        .ok()
        .and_then(|b| app.api().post("v1/orderapis/marginCalculations", &b).ok())
        .and_then(|d| planner::margin_required(&d, exchange_name(inst.exchange)));
    let charges = planner::charges_body(t, inst, px, &c)
        .ok()
        .and_then(|b| app.api().post("v2/charges/brokerCharges", &b).ok())
        .map(|d| num(find_key(&d, "totalCharge", 3)));
    let available = app.funds().ok().map(|f| wire::available_margin(&f));
    Preview { ltp, margin, charges, available }
}

pub fn place(app: &mut App, a: OrderArgs, side: i8) -> Result<()> {
    let c = app.session()?;
    let inst = app.resolve(&a.symbol)?;
    let qty = units(a.qty, a.lots, &inst);
    let mut t = Ticket::new(side, otype(a.price, a.trigger), qty);
    t.limit = a.price;
    t.stop = a.trigger;
    t.product = product_str(a.product, a.mis);
    if t.product.is_empty() && a.sl.is_some() {
        t.product = "MIS".into(); // cover / bracket orders are intraday
    }
    t.validity = if a.ioc { "IOC".into() } else { "DAY".into() };
    t.stop_loss = a.sl;
    t.take_profit = a.target;
    t.disclosed = a.disclosed;
    t.legs = a.legs;
    if a.iceberg {
        t.variant = Variant::Iceberg;
    }

    let ex = exchange_name(inst.exchange);
    let amo = match a.amo {
        AmoMode::Yes => true,
        AmoMode::No => false,
        AmoMode::Auto => match app.session_rows() {
            Ok(rows) => wire::is_amo_window(&rows, ex, crate::util::now_ms()),
            Err(e) => {
                app.out.warn(&format!("market session unknown ({e}); sending as a regular order"));
                false
            }
        },
    };
    let ltp = app.ltp(&inst).unwrap_or(0.0);
    let plan = planner::plan_place(&t, &Ctx { client_id: &c, inst: &inst, ltp: Some(ltp).filter(|x| *x > 0.0), amo })?;
    let summary = describe(&t, &inst, &plan);

    // Warnings the exchange / RMS would otherwise surprise you with.
    if let Some(sv) = &inst.surveillance {
        app.out.warn(&format!("{} is under surveillance ({sv})", inst.trading_symbol));
    }
    if let (Some((lo, hi)), Some(p)) = (inst.dpr, t.limit.or(t.stop))
        && (p < lo || p > hi)
    {
        app.out.warn(&format!("price {} is outside today's band {} - {}", m2(p), m2(lo), m2(hi)));
    }
    if plan.kind == "amo" {
        app.out.info(&app.out.ec(Style::Yellow, &format!("{ex} is closed: this goes as an after-market order (AMO)")));
    }
    let value = t.limit.unwrap_or(ltp) * qty;
    let pv = if a.no_preview || app.g.dry_run && app.g.json { None } else { Some(preview(app, &t, &inst, ltp)) };
    if let Some(p) = &pv {
        if !app.g.json {
            let mut parts = vec![];
            if p.ltp > 0.0 {
                parts.push(format!("LTP {}", crate::out::price(p.ltp, inst.tick_size)));
            }
            parts.push(format!("value {}", m2(value)));
            if let Some(m) = p.margin {
                parts.push(format!("margin {}", m2(m)));
            }
            if let Some(ch) = p.charges {
                parts.push(format!("charges {}", m2(ch)));
            }
            if let Some(av) = p.available {
                parts.push(format!("available {}", m2(av)));
            }
            app.out.info(&app.out.ec(Style::Dim, &parts.join(" · ")));
        }
        if let (Some(m), Some(av)) = (p.margin, p.available)
            && m > av
        {
            app.out.warn(&format!("required margin {} is more than available {}", m2(m), m2(av)));
        }
    }

    if !app.confirm(&summary, std::slice::from_ref(&plan), Some(value))? {
        return Ok(());
    }
    let resp = app.send(&plan)?;
    let id = order_id(&resp);
    if app.g.json && !a.wait {
        app.out.json(&json!({"ok": true, "orderId": id, "kind": plan.kind, "response": resp,
            "preview": pv.map(|p| json!({"ltp": p.ltp, "margin": p.margin, "charges": p.charges, "available": p.available}))}));
        return Ok(());
    }
    app.out.success(&format!("Order placed{}", id.as_ref().map(|i| format!(": {i}")).unwrap_or_default()));
    if a.wait {
        match id {
            Some(id) => return follow(app, &id),
            None => app.out.warn("the response had no order id; see `pf orders`"),
        }
    }
    Ok(())
}

/// Follow an order on the user channel (and by polling the order book) until it reaches a final state.
pub fn follow(app: &mut App, id: &str) -> Result<()> {
    let c = app.session()?;
    let token = app.token().unwrap_or_default();
    let mut feed = crate::feed::Feed::new(&app.feed_host(), &c, &token, app.g.debug);
    let feed_ok = feed.connect().and_then(|_| feed.subscribe_user()).is_ok();
    let started = Instant::now();
    let mut last_poll = Instant::now() - Duration::from_secs(10);
    let mut last_status = String::new();
    let timeout = Duration::from_secs(120);
    loop {
        let mut row: Option<Row> = None;
        if feed_ok {
            if let Some(crate::feed::Frame::User("order", v)) = feed.next(Duration::from_millis(500)) {
                let (r, is_order) = wire::parse_order_frame(&v);
                if is_order && s(r.get("omsOrderId")) == id {
                    row = Some(r);
                }
            }
        } else {
            std::thread::sleep(Duration::from_millis(500));
        }
        if row.is_none() && last_poll.elapsed() > Duration::from_secs(3) {
            last_poll = Instant::now();
            row = app.find_order(id).ok().map(|x| x.0);
        }
        if let Some(r) = row {
            let st = s(r.get("orderStatus"));
            if st != last_status {
                last_status = st.clone();
                let label = wire::status_label(&st);
                let state = wire::order_state(&st);
                let reason = wire::reject_reason(&r);
                if app.g.json {
                    app.out.line(&crate::cmd_account::order_json(&r));
                } else {
                    let style = match state {
                        "filled" => Style::Green,
                        "rejected" => Style::Red,
                        _ => Style::Yellow,
                    };
                    let fill = num(r.get("filledQuantity"));
                    let extra = if fill > 0.0 {
                        let avg = crate::cmd_account::avg_price(&r);
                        format!(" {} @ {}", money(fill, 0), m2(avg))
                    } else {
                        String::new()
                    };
                    eprintln!("  {}{extra}{}", app.out.ec(style, &label), if reason.is_empty() { String::new() } else { format!(": {reason}") });
                }
                if wire::is_terminal(&st) {
                    feed.close();
                    return match state {
                        "rejected" => {
                            Err(Error::other("OrderRejected", if reason.is_empty() { "Order rejected".into() } else { format!("Order rejected: {reason}") }))
                        }
                        "cancelled" => Err(Error::other("OrderCancelled", "Order cancelled")),
                        _ => Ok(()),
                    };
                }
            }
        }
        if started.elapsed() > timeout {
            feed.close();
            app.out.hint(&format!(
                "still {}; follow it with `pf order {id}`",
                if last_status.is_empty() { "pending".into() } else { wire::status_label(&last_status) }
            ));
            return Ok(());
        }
    }
}

pub fn margin(app: &mut App, a: MarginArgs) -> Result<()> {
    let c = app.session()?;
    let inst = app.resolve(&a.symbol)?;
    let qty = units(a.qty, a.lots, &inst);
    let side = if a.side == SideArg::Buy { 1 } else { -1 };
    let mut t = Ticket::new(side, otype(a.price, None), qty);
    t.limit = a.price;
    t.product = product_str(a.product, false);
    let ltp = app.ltp(&inst).unwrap_or(0.0);
    let px = a.price.unwrap_or(ltp);
    let mb = planner::margin_body(&t, &inst, px)?;
    let md = app.api().post("v1/orderapis/marginCalculations", &mb)?;
    let required = planner::margin_required(&md, exchange_name(inst.exchange));
    let cd = app.api().post("v2/charges/brokerCharges", &planner::charges_body(&t, &inst, px, &c)?).ok();
    let avail = app.funds().ok().map(|f| wire::available_margin(&f));
    let ch = |k: &str| cd.as_ref().map(|d| num(find_key(d, k, 3))).unwrap_or(0.0);
    if app.g.json {
        app.out.json(&json!({"symbol": inst.id(), "quantity": qty, "price": px, "value": px * qty, "requiredMargin": required, "availableMargin": avail,
            "charges": cd.as_ref().map(|_| json!({"brokerage": ch("brokarage"), "stt": ch("sttOrCtt"), "exchange": ch("transactionCharges"),
                "sebi": ch("sebiCharges"), "stamp": ch("stampCharges"), "gst": ch("gst"), "total": ch("totalCharge")})), "margin": md}));
        return Ok(());
    }
    let mut rows = vec![
        ("Instrument", format!("{} ({})", inst.label(), inst.id())),
        ("Order", format!("{} {} @ {}", if side == 1 { "BUY" } else { "SELL" }, money(qty, 0), m2(px))),
        ("Value", m2(px * qty)),
        ("Margin", required.map(m2).unwrap_or_else(|| "n/a".into())),
    ];
    if let Some(av) = avail {
        let short = required.map(|r| r > av).unwrap_or(false);
        rows.push(("Available", if short { app.out.c(Style::Red, &format!("{} (short)", m2(av))) } else { m2(av) }));
    }
    if cd.is_some() {
        rows.extend([
            ("Brokerage", m2(ch("brokarage"))),
            ("STT/CTT", m2(ch("sttOrCtt"))),
            ("Exchange", m2(ch("transactionCharges"))),
            ("SEBI", m2(ch("sebiCharges"))),
            ("Stamp", m2(ch("stampCharges"))),
            ("GST", m2(ch("gst"))),
            ("Charges", m2(ch("totalCharge"))),
        ]);
    }
    app.out.kv(&rows);
    Ok(())
}

pub fn modify(app: &mut App, a: ModifyArgs) -> Result<()> {
    let c = app.session()?;
    let (row, pending) = app.find_order(&a.id)?;
    if !pending || wire::is_terminal(&s(row.get("orderStatus"))) {
        return Err(Error::other("NotModifiable", format!("Order {} is {}", a.id, wire::status_label(&s(row.get("orderStatus"))))));
    }
    let inst = app.inst_of_row(&row)?;
    let ex = exchange_name(inst.exchange);
    let side = if s(row.get("orderSide")).eq_ignore_ascii_case("SELL") { -1 } else { 1 };
    let lot = inst.lot_size.max(1) as f64;
    let qty = a.qty.unwrap_or_else(|| wire::from_wire_qty(num(row.get("quantity")), lot, ex));
    let row_type = OType::from_wire(&s(row.get("orderType")));
    let price = if a.market { None } else { a.price.or_else(|| Some(num(row.get("price"))).filter(|x| *x > 0.0)) };
    let trigger = a.trigger.or_else(|| Some(num(row.get("triggerPrice"))).filter(|x| *x > 0.0 && matches!(row_type, OType::Stop | OType::StopLimit)));
    let ot = if a.market {
        if trigger.is_some() { OType::Stop } else { OType::Market }
    } else if a.price.is_none() && a.trigger.is_none() {
        row_type
    } else {
        otype(price, trigger)
    };
    let mut t = Ticket::new(side, ot, qty);
    t.limit = price.filter(|_| matches!(ot, OType::Limit | OType::StopLimit));
    t.stop = trigger.filter(|_| matches!(ot, OType::Stop | OType::StopLimit));
    t.validity = if a.ioc { "IOC".into() } else { s(row.get("validity")) };
    let exec = wire::exec_type(&row);
    let leg = s(row.get("legOrderIndicator")).to_ascii_uppercase();
    let mut parent_ref = None;
    if exec == "BO" || exec == "CO" {
        let reference = t.limit.unwrap_or_else(|| num(row.get("price")));
        let sf = f64::from(side);
        t.stop_loss = a.sl.or_else(|| (num(row.get("stopLossValue")) != 0.0).then(|| reference - sf * num(row.get("stopLossValue")).abs()));
        if exec == "BO" {
            t.take_profit = a.target.or_else(|| (num(row.get("squareOffValue")) != 0.0).then(|| reference + sf * num(row.get("squareOffValue")).abs()));
        }
        if leg == "SECOND" || leg == "THIRD" {
            let oms = s(row.get("omsOrderId"));
            parent_ref = app
                .orders(true)?
                .into_iter()
                .chain(app.orders(false)?)
                .find(|r| s(r.get("omsOrderId")) == oms && matches!(s(r.get("legOrderIndicator")).to_ascii_uppercase().as_str(), "ENTRY" | ""))
                .map(|r| [r.get("averagePrice"), r.get("price")].iter().map(|v| num(*v)).find(|x| *x > 0.0).unwrap_or(0.0))
                .filter(|x| *x > 0.0);
        }
    }
    let ltp = app.ltp(&inst).ok().filter(|x| *x > 0.0);
    let plan = planner::plan_modify(&t, &row, &Ctx { client_id: &c, inst: &inst, ltp, amo: exec == "AMO" }, parent_ref)?;
    let summary = format!("Modify {} → {}", a.id, describe(&t, &inst, &plan));
    if !app.confirm(&summary, std::slice::from_ref(&plan), Some(t.limit.or(ltp).unwrap_or(0.0) * qty))? {
        return Ok(());
    }
    let resp = app.send(&plan)?;
    if app.g.json {
        app.out.json(&json!({"ok": true, "orderId": a.id, "response": resp}));
    } else {
        app.out.success(&format!("Modify sent for {}", a.id));
    }
    Ok(())
}

pub fn cancel(app: &mut App, a: CancelArgs) -> Result<()> {
    let c = app.session()?;
    let pending = app.orders(true)?;
    let working: Vec<&Row> = pending.iter().filter(|r| !wire::is_terminal(&s(r.get("orderStatus")))).collect();
    let rows: Vec<&Row> = if a.all {
        working.clone()
    } else {
        let mut v = vec![];
        for id in &a.ids {
            let found: Vec<&Row> = working.iter().copied().filter(|r| s(r.get("omsOrderId")) == *id || s(r.get("exchangeOrderId")) == *id).collect();
            if found.is_empty() {
                return Err(Error::hinted("NotFound", format!("No working order {id}"), "see `pf orders --open`"));
            }
            // BO / CO: one row per leg; prefer the leg the exit endpoint wants.
            let pick = found.iter().copied().find(|r| s(r.get("legOrderIndicator")).eq_ignore_ascii_case("THIRD")).unwrap_or(found[0]);
            v.push(pick);
        }
        v
    };
    if rows.is_empty() {
        app.out.info("No working orders.");
        return Ok(());
    }
    let steps = planner::plan_cancel(&rows, &c)?;
    let names: Vec<String> = rows.iter().map(|r| format!("{} {}", s(r.get("omsOrderId")), s(r.get("tradingSymbol")))).collect();
    let summary = if names.len() == 1 { format!("Cancel {}", names[0]) } else { format!("Cancel {} orders", names.len()) };
    if !app.out.json && names.len() > 1 && !app.g.dry_run {
        for n in &names {
            app.out.info(&format!("  {n}"));
        }
    }
    if !app.confirm(&summary, &steps, None)? {
        return Ok(());
    }
    let mut results = vec![];
    let mut failed = 0;
    for st in &steps {
        match app.send(st) {
            Ok(v) => results.push(json!({"ok": true, "path": st.path, "response": v})),
            Err(e) => {
                failed += 1;
                app.out.warn(&format!("{}: {e}", st.path));
                results.push(json!({"ok": false, "path": st.path, "error": e.to_string()}));
            }
        }
    }
    if app.g.json {
        app.out.json(&json!({"ok": failed == 0, "results": results}));
    } else if failed == 0 {
        app.out.success(&format!("Cancel sent ({} order{})", rows.len(), if rows.len() == 1 { "" } else { "s" }));
    }
    if failed > 0 { Err(Error::other("PartialFailure", format!("{failed} cancel request(s) failed"))) } else { Ok(()) }
}

/// Positions matching symbols (trading symbol, or resolved instrument) and product.
fn pick_positions(app: &mut App, symbols: &[String], product: Option<Product>) -> Result<Vec<crate::cmd_account::Pos>> {
    let all: Vec<_> = app.positions()?.iter().filter_map(|r| crate::cmd_account::pos_of(r, None)).filter(|p| p.units != 0.0).collect();
    let mut keys = vec![];
    for sym in symbols {
        let up = sym.to_ascii_uppercase();
        let direct: Vec<_> = all.iter().filter(|p| p.symbol.eq_ignore_ascii_case(&up) || p.symbol.to_ascii_uppercase().trim_end_matches("-EQ") == up).collect();
        if !direct.is_empty() {
            keys.extend(direct.iter().map(|p| (p.ex_code, p.token)));
        } else {
            let i = app.resolve(sym)?;
            keys.push((i.exchange, i.token));
        }
    }
    Ok(all
        .into_iter()
        .filter(|p| symbols.is_empty() || keys.contains(&(p.ex_code, p.token)))
        .filter(|p| product.map(|x| p.product.eq_ignore_ascii_case(x.as_str())).unwrap_or(true))
        .collect())
}

pub fn exit(app: &mut App, a: ExitArgs) -> Result<()> {
    if a.symbols.is_empty() && !a.all {
        return Err(Error::usage_hint("Name the positions to exit", "pf exit RELIANCE, or pf exit --all"));
    }
    let c = app.session()?;
    let list = pick_positions(app, &a.symbols, a.product)?;
    let input: Vec<planner::SquareOff> = list
        .iter()
        .map(|p| planner::SquareOff { exchange: p.exchange.clone(), token: p.token, net: num(p.row.get("netQuantity")), product: p.product.clone() })
        .collect();
    let skipped = list.iter().filter(|p| p.product == "CNC" && p.units < 0.0).count();
    if skipped > 0 {
        app.out.warn(&format!("{skipped} short CNC position(s) cannot be squared off here"));
    }
    let Some(plan) = planner::plan_square_off(&input, &c) else {
        app.out.info("No open positions to exit.");
        return Ok(());
    };
    for p in &list {
        if !(p.product == "CNC" && p.units < 0.0) {
            app.out.info(&format!("  {} {} {} ({})", if p.units > 0.0 { "SELL" } else { "BUY" }, money(p.units.abs(), 0), p.symbol, p.product));
        }
    }
    let n = input.len() - skipped;
    if !app.confirm(&format!("Square off {n} position{}", if n == 1 { "" } else { "s" }), std::slice::from_ref(&plan), None)? {
        return Ok(());
    }
    let resp = app.send(&plan)?;
    if app.g.json {
        app.out.json(&json!({"ok": true, "response": resp}));
    } else {
        app.out.success("Square-off sent");
    }
    Ok(())
}

pub fn convert(app: &mut App, a: ConvertArgs) -> Result<()> {
    let c = app.session()?;
    let list = pick_positions(app, std::slice::from_ref(&a.symbol), a.from)?;
    let p = match list.len() {
        0 => return Err(Error::hinted("NotFound", format!("No open position in {}", a.symbol), "see `pf positions --open`")),
        1 => &list[0],
        _ => return Err(Error::usage_hint(format!("{} has several positions", a.symbol), "pick one with --from cnc|nrml|mis")),
    };
    let to = a.to.map(|x| x.as_str().to_string()).unwrap_or_else(|| wire::convert_target(&p.product, &p.exchange).to_string());
    let to = wire::product_to_wire(&to, &p.exchange).map_err(Error::Validation)?.to_string();
    if to.eq_ignore_ascii_case(&p.product) {
        return Err(Error::usage(format!("The position is already {to}")));
    }
    let cf = num(p.row.get("cfBuyQuantity")) != 0.0 || num(p.row.get("cfSellQuantity")) != 0.0;
    let m = wire::position_math(&p.row);
    let plan = planner::plan_convert(
        &planner::Convert {
            exchange: p.exchange.clone(),
            token: p.token,
            product: p.product.clone(),
            new_product: to.clone(),
            net: m.net,
            multiplier: m.multiplier,
            units: a.qty,
            carried_forward: cf,
        },
        &c,
    )?;
    let q = a.qty.unwrap_or(p.units.abs());
    if !app.confirm(&format!("Convert {} {} from {} to {to}", money(q, 0), p.symbol, p.product), std::slice::from_ref(&plan), None)? {
        return Ok(());
    }
    let resp = app.send(&plan)?;
    if app.g.json {
        app.out.json(&json!({"ok": true, "response": resp}));
    } else {
        app.out.success(&format!("Converted {} {} to {to}", money(q, 0), p.symbol));
    }
    Ok(())
}

/* ---------------------------------------------------------------- GTT */

fn gtt_inner(r: &Row) -> Row {
    r.get("order").and_then(Value::as_object).cloned().unwrap_or_default()
}

pub fn gtt(app: &mut App, cmd: GttCmd) -> Result<()> {
    let c = app.session()?;
    match cmd {
        GttCmd::List => {
            let rows = app.gtts()?;
            if app.g.json {
                app.out.json(&rows);
                return Ok(());
            }
            let mut t = Table::new(vec![
                col("ID").p(8),
                col("SYMBOL").p(9),
                col("TYPE").p(5),
                col("SIDE").p(7),
                rcol("QTY").p(7),
                rcol("TRIGGER").p(8),
                rcol("PRICE").p(6),
                rcol("SL TRG / PX").p(4),
                col("STATUS").p(8),
                col("UPDATED").p(2),
            ])
            .empty("No GTT orders.");
            for r in &rows {
                let o = gtt_inner(r);
                let oco = s(r.get("actionType")) == "oco";
                let side = s(o.get("orderSide")).to_ascii_uppercase();
                let st = s(r.get("status"));
                t.push(vec![
                    s(r.get("id")).into(),
                    s(o.get("tradingSymbol")).into(),
                    (if oco { "OCO" } else { "single" }).into(),
                    styled(side.clone(), Some(if side == "BUY" { Style::Green } else { Style::Red })),
                    money(num(o.get("quantity")), 0).into(),
                    m2(num(o.get("triggerPrice"))).into(),
                    m2(num(o.get("price"))).into(),
                    if oco { format!("{} / {}", m2(num(o.get("slTriggerPrice"))), m2(num(o.get("slOrderPrice")))) } else { String::new() }.into(),
                    styled(st.clone(), Some(if st.eq_ignore_ascii_case("active") { Style::Green } else { Style::Dim })),
                    s(r.get("updatedAt")).into(),
                ]);
            }
            app.out.table(&t);
        }
        GttCmd::Create(a) => gtt_create(app, &c, a)?,
        GttCmd::Modify { id, qty, trigger, price, sl_trigger, sl_price } => {
            let rows = app.gtts()?;
            let r = rows.into_iter().find(|r| s(r.get("id")) == id).ok_or_else(|| Error::hinted("NotFound", format!("No GTT {id}"), "see `pf gtt list`"))?;
            let o = gtt_inner(&r);
            let inst = app.inst_of_row(&o)?;
            let side = if s(o.get("orderSide")).eq_ignore_ascii_case("SELL") { -1 } else { 1 };
            let mut t = Ticket::new(side, OType::StopLimit, qty.unwrap_or_else(|| num(o.get("quantity"))));
            t.stop = Some(trigger.unwrap_or_else(|| num(o.get("triggerPrice"))));
            t.limit = Some(price.unwrap_or_else(|| num(o.get("price"))));
            t.product = "CNC".into();
            t.sl_trigger = sl_trigger.or_else(|| Some(num(o.get("slTriggerPrice"))).filter(|x| *x > 0.0));
            t.sl_price = sl_price.or_else(|| Some(num(o.get("slOrderPrice"))).filter(|x| *x > 0.0));
            let plan = planner::plan_modify_gtt(&t, &r, &Ctx { client_id: &c, inst: &inst, ltp: None, amo: false })?;
            if !app.confirm(&format!("Modify GTT {id} ({})", inst.trading_symbol), std::slice::from_ref(&plan), None)? {
                return Ok(());
            }
            let resp = app.send(&plan)?;
            if app.g.json {
                app.out.json(&json!({"ok": true, "response": resp}));
            } else {
                app.out.success(&format!("GTT {id} modified"));
            }
        }
        GttCmd::Cancel { id } => {
            let rows = app.gtts()?;
            let r = rows.into_iter().find(|r| s(r.get("id")) == id).ok_or_else(|| Error::hinted("NotFound", format!("No GTT {id}"), "see `pf gtt list`"))?;
            let plan = planner::plan_cancel_gtt(&r, &c);
            if !app.confirm(&format!("Cancel GTT {id} ({})", s(gtt_inner(&r).get("tradingSymbol"))), std::slice::from_ref(&plan), None)? {
                return Ok(());
            }
            let resp = app.send(&plan)?;
            if app.g.json {
                app.out.json(&json!({"ok": true, "response": resp}));
            } else {
                app.out.success(&format!("GTT {id} cancelled"));
            }
        }
    }
    Ok(())
}

fn gtt_create(app: &mut App, c: &str, a: GttArgs) -> Result<()> {
    let inst = app.resolve(&a.symbol)?;
    let mut t = Ticket::new(if a.sell { -1 } else { 1 }, OType::StopLimit, a.qty);
    t.stop = Some(a.trigger);
    t.limit = Some(a.price.unwrap_or(a.trigger));
    t.product = "CNC".into();
    t.variant = if a.sl_trigger.is_some() { Variant::GttOco } else { Variant::Gtt };
    t.sl_trigger = a.sl_trigger;
    t.sl_price = a.sl_price.or(a.sl_trigger);
    let plan = planner::plan_place(&t, &Ctx { client_id: c, inst: &inst, ltp: None, amo: false })?;
    let what = if t.variant == Variant::GttOco {
        format!("GTT OCO SELL {} {}: target {} / stop {}", money(a.qty, 0), inst.trading_symbol, m2(a.trigger), m2(a.sl_trigger.unwrap_or(0.0)))
    } else {
        format!(
            "GTT {} {} {} when price hits {} (limit {})",
            if a.sell { "SELL" } else { "BUY" },
            money(a.qty, 0),
            inst.trading_symbol,
            m2(a.trigger),
            m2(t.limit.unwrap_or(0.0))
        )
    };
    if !app.confirm(&what, std::slice::from_ref(&plan), Some(t.limit.unwrap_or(0.0) * a.qty))? {
        return Ok(());
    }
    let resp = app.send(&plan)?;
    if app.g.json {
        app.out.json(&json!({"ok": true, "response": resp}));
    } else {
        app.out.success("GTT created");
    }
    Ok(())
}
