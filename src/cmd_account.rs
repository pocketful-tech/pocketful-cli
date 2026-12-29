//! funds / holdings / positions / summary / orders / order / trades

use crate::app::App;
use crate::cli::{HoldingSort, HoldingsArgs, OrdersArgs, PositionsArgs};
use crate::error::Result;
use crate::instruments;
use crate::out::{Style, Table, col, compact, m2, money, pct, rcol, signed_cell, signed_money, styled};
use crate::util::{Row, ist_datetime, ist_time, num, s};
use crate::wire::{self, Holding};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::time::{Duration, Instant};

pub fn funds(app: &mut App) -> Result<()> {
    let rows = app.funds()?;
    if app.g.json {
        let mut o = serde_json::Map::new();
        for (k, v) in &rows {
            o.insert(k.clone(), json!(v));
        }
        app.out.json(&json!({"availableMargin": wire::available_margin(&rows), "values": o}));
        return Ok(());
    }
    let mut t = Table::new(vec![col("").p(9), rcol("AMOUNT").p(9)]).empty("No fund details returned.");
    for (k, v) in &rows {
        let cell = if k.contains("MTM") { signed_cell(*v, m2(*v)) } else { m2(*v).into() };
        t.push(vec![k.as_str().into(), cell]);
    }
    app.out.table(&t);
    Ok(())
}

fn holding_json(h: &Holding) -> Value {
    json!({"symbol": h.trading_symbol, "exchange": h.exchange, "token": h.token, "name": h.name, "isin": h.isin, "quantity": h.quantity,
        "availableQty": h.available, "pledgedQty": h.pledged, "usedQty": h.used, "t1Qty": h.t1, "avgPrice": h.avg, "ltp": h.ltp,
        "prevClose": h.prev_close, "invested": h.invested, "value": h.value, "pnl": h.pnl, "pnlPct": h.pnl_pct, "dayPnl": h.day_pnl})
}

pub struct Totals {
    pub invested: f64,
    pub value: f64,
    pub pnl: f64,
    pub day: f64,
}

pub fn holdings_list(app: &mut App) -> Result<(Vec<Holding>, Totals)> {
    let list: Vec<Holding> = app.holdings_raw()?.iter().filter_map(wire::holding_from_row).collect();
    let t = Totals {
        invested: list.iter().map(|h| h.invested).sum(),
        value: list.iter().map(|h| h.value).sum(),
        pnl: list.iter().map(|h| h.pnl).sum(),
        day: list.iter().map(|h| h.day_pnl).sum(),
    };
    Ok((list, t))
}

pub fn holdings(app: &mut App, a: HoldingsArgs) -> Result<()> {
    let (mut list, tot) = holdings_list(app)?;
    match a.sort {
        HoldingSort::Name => list.sort_by(|x, y| x.trading_symbol.cmp(&y.trading_symbol)),
        HoldingSort::Value => list.sort_by(|x, y| y.value.total_cmp(&x.value)),
        HoldingSort::Pnl => list.sort_by(|x, y| y.pnl.total_cmp(&x.pnl)),
        HoldingSort::Day => list.sort_by(|x, y| y.day_pnl.total_cmp(&x.day_pnl)),
        HoldingSort::Pct => list.sort_by(|x, y| y.pnl_pct.total_cmp(&x.pnl_pct)),
    }
    let pct_of = |p: f64, base: f64| if base > 0.0 { p / base * 100.0 } else { 0.0 };
    if app.g.json {
        app.out.json(&json!({"holdings": list.iter().map(holding_json).collect::<Vec<_>>(), "totals": {"invested": tot.invested, "value": tot.value,
            "pnl": tot.pnl, "pnlPct": crate::util::round(pct_of(tot.pnl, tot.invested), 2), "dayPnl": tot.day}}));
        return Ok(());
    }
    let mut t = Table::new(vec![
        col("SYMBOL").p(9),
        rcol("QTY").p(8),
        rcol("AVG").p(6),
        rcol("LTP").p(7),
        rcol("INVESTED").p(3),
        rcol("VALUE").p(5),
        rcol("P&L").p(8),
        rcol("P&L%").p(4),
        rcol("DAY P&L").p(6),
    ])
    .empty("No holdings.");
    for h in &list {
        let qty = if h.available != h.quantity { format!("{} ({})", money(h.quantity, 0), money(h.available, 0)) } else { money(h.quantity, 0) };
        t.push(vec![
            h.trading_symbol.trim_end_matches("-EQ").into(),
            qty.into(),
            m2(h.avg).into(),
            m2(h.ltp).into(),
            m2(h.invested).into(),
            m2(h.value).into(),
            signed_cell(h.pnl, signed_money(h.pnl)),
            signed_cell(h.pnl, pct(h.pnl_pct)),
            signed_cell(h.day_pnl, signed_money(h.day_pnl)),
        ]);
    }
    app.out.table(&t);
    if !list.is_empty() {
        app.out.blank();
        app.out.kv(&[
            ("Invested", m2(tot.invested)),
            ("Current", m2(tot.value)),
            ("P&L", app.out.signed(tot.pnl, &format!("{}  {}", signed_money(tot.pnl), pct(pct_of(tot.pnl, tot.invested))))),
            ("Day P&L", app.out.signed(tot.day, &format!("{}  {}", signed_money(tot.day), pct(pct_of(tot.day, tot.value - tot.day))))),
        ]);
    }
    Ok(())
}

/* ---------------------------------------------------------------- positions */

pub struct Pos {
    pub row: Row,
    pub symbol: String,
    pub exchange: String,
    pub ex_code: u8,
    pub token: u64,
    pub product: String,
    pub units: f64,
    pub avg: f64,
    pub ltp: f64,
    pub mtm: f64,
}

pub fn pos_of(row: &Row, ltp: Option<f64>) -> Option<Pos> {
    let ex = instruments::parse_exchange(row.get("exchange"))?;
    let m = wire::position_math(row);
    let l = ltp.filter(|x| *x > 0.0).unwrap_or_else(|| num(row.get("ltp")));
    let mtm = if l > 0.0 { wire::position_mtm(row, l) } else { num(row.get("realizedMtm")) };
    Some(Pos {
        symbol: s(row.get("tradingSymbol")),
        exchange: instruments::exchange_name(ex.0).into(),
        ex_code: ex.0,
        token: num(row.get("instrumentToken").or_else(|| row.get("token"))) as u64,
        product: s(row.get("product")).to_ascii_uppercase(),
        units: m.net * m.multiplier,
        avg: wire::position_avg(row),
        ltp: l,
        mtm,
        row: row.clone(),
    })
}

fn pos_json(p: &Pos) -> Value {
    json!({"symbol": p.symbol, "exchange": p.exchange, "token": p.token, "product": p.product, "quantity": p.units, "avgPrice": p.avg,
        "ltp": p.ltp, "pnl": p.mtm, "open": p.units != 0.0})
}

fn positions_table(app: &App, list: &[Pos]) -> Table {
    let mut t = Table::new(vec![col("SYMBOL").p(9), col("PRODUCT").p(4), rcol("QTY").p(8), rcol("AVG").p(6), rcol("LTP").p(7), rcol("P&L").p(9)])
        .empty("No positions today.");
    for p in list {
        let qty = if p.units == 0.0 { styled("0", Some(Style::Dim)) } else { signed_cell(p.units, money(p.units, 0)) };
        t.push(vec![
            format!(
                "{}{}",
                p.symbol,
                if p.exchange != "NSE" && p.exchange != "NFO" { format!(" {}", app.out.c(Style::Dim, &p.exchange)) } else { String::new() }
            )
            .into(),
            p.product.as_str().into(),
            qty,
            if p.avg > 0.0 { m2(p.avg) } else { String::new() }.into(),
            if p.ltp > 0.0 { m2(p.ltp) } else { String::new() }.into(),
            signed_cell(p.mtm, signed_money(p.mtm)),
        ]);
    }
    t
}

pub fn positions(app: &mut App, a: PositionsArgs) -> Result<()> {
    let filter = |p: &Pos| (!a.open || p.units != 0.0) && (!a.closed || p.units == 0.0);
    let rows = app.positions()?;
    let mut list: Vec<Pos> = rows.iter().filter_map(|r| pos_of(r, None)).filter(|p| filter(p)).collect();
    list.sort_by(|x, y| (x.units == 0.0).cmp(&(y.units == 0.0)).then(x.symbol.cmp(&y.symbol)));
    if !a.live {
        if app.g.json {
            let total: f64 = list.iter().map(|p| p.mtm).sum();
            app.out.json(&json!({"positions": list.iter().map(pos_json).collect::<Vec<_>>(), "totalPnl": crate::util::round(total, 2)}));
            return Ok(());
        }
        app.out.table(&positions_table(app, &list));
        if !list.is_empty() {
            let total: f64 = list.iter().map(|p| p.mtm).sum();
            app.out.blank();
            app.out.kv(&[("Total P&L", app.out.signed(total, &signed_money(total)))]);
        }
        return Ok(());
    }
    // Live MTM: compact ticks for every position, redraw at most 4x a second.
    let c = app.session()?;
    let token = app.token().unwrap_or_default();
    let mut feed = crate::feed::Feed::new(&app.feed_host(), &c, &token, app.g.debug);
    feed.connect()?;
    for p in &list {
        feed.subscribe(p.ex_code, p.token as u32, crate::feed::FeedMode::Compact)?;
    }
    let mut ltp: HashMap<(u8, u64), f64> = HashMap::new();
    let mut last = Instant::now() - Duration::from_secs(1);
    loop {
        if let Some(crate::feed::Frame::Tick(t)) = feed.next(Duration::from_millis(250))
            && let Some(l) = t.ltp
        {
            ltp.insert((t.exchange, u64::from(t.token)), l);
        }
        if last.elapsed() < Duration::from_millis(250) {
            continue;
        }
        last = Instant::now();
        let cur: Vec<Pos> = list.iter().filter_map(|p| pos_of(&p.row, ltp.get(&(p.ex_code, p.token)).copied())).collect();
        let total: f64 = cur.iter().map(|p| p.mtm).sum();
        if app.g.json {
            app.out.line(
                &json!({"time": crate::util::now_ms(), "totalPnl": crate::util::round(total, 2), "positions": cur.iter().map(pos_json).collect::<Vec<_>>()}),
            );
            continue;
        }
        let body = positions_table(app, &cur).render(app.out.width, app.out.color);
        app.out.print(&format!(
            "\x1b[H\x1b[2J{body}\n\n{}  {}   {}",
            app.out.c(Style::Dim, "Total P&L"),
            app.out.signed(total, &signed_money(total)),
            app.out.c(Style::Dim, &format!("live {} · Ctrl+C to stop", ist_time(crate::util::now_ms())))
        ));
    }
}

pub fn summary(app: &mut App) -> Result<()> {
    let funds = app.funds()?;
    let (holdings, ht) = holdings_list(app)?;
    let pos: Vec<Pos> = app.positions()?.iter().filter_map(|r| pos_of(r, None)).collect();
    let pending = app.orders(true)?.into_iter().filter(|r| !wire::is_terminal(&s(r.get("orderStatus")))).count();
    let mtm: f64 = pos.iter().map(|p| p.mtm).sum();
    let open = pos.iter().filter(|p| p.units != 0.0).count();
    let avail = wire::available_margin(&funds);
    let used = wire::fund(&funds, "Margin Used").unwrap_or(0.0);
    if app.g.json {
        app.out.json(&json!({"availableMargin": avail, "marginUsed": used, "holdings": {"count": holdings.len(), "invested": ht.invested,
            "value": ht.value, "pnl": ht.pnl, "dayPnl": ht.day}, "positions": {"open": open, "total": pos.len(), "pnl": crate::util::round(mtm, 2)},
            "workingOrders": pending}));
        return Ok(());
    }
    let p = |n: f64| app.out.signed(n, &signed_money(n));
    app.out.print(&app.out.c(Style::Bold, "Funds"));
    app.out.kv(&[("  Available", m2(avail)), ("  Used", m2(used))]);
    app.out.print(&app.out.c(Style::Bold, &format!("Holdings ({})", holdings.len())));
    app.out.kv(&[("  Value", format!("{}  ({} invested)", m2(ht.value), compact(ht.invested))), ("  P&L", p(ht.pnl)), ("  Day", p(ht.day))]);
    app.out.print(&app.out.c(Style::Bold, &format!("Positions ({open} open of {})", pos.len())));
    app.out.kv(&[("  P&L", p(mtm))]);
    app.out.print(&app.out.c(Style::Bold, "Orders"));
    app.out.kv(&[("  Working", pending.to_string())]);
    Ok(())
}

/* ---------------------------------------------------------------- orders */

pub fn order_time(r: &Row) -> i64 {
    let t = num(r.get("exchangeTime"));
    let t = if t > 0.0 { t } else { num(r.get("orderEntryTime")) };
    if t <= 0.0 {
        0
    } else if t > 1e11 {
        t as i64
    } else {
        (t * 1000.0) as i64
    }
}

/// Average fill price of an order row (0 when none).
pub fn avg_price(r: &Row) -> f64 {
    [r.get("averagePrice"), r.get("averageTradePrice"), r.get("tradePrice")].iter().map(|v| num(*v)).find(|x| *x > 0.0).unwrap_or(0.0)
}

pub fn order_json(r: &Row) -> Value {
    let st = s(r.get("orderStatus"));
    let reason = {
        let x = wire::reject_reason(r);
        if x.is_empty() && wire::is_action_rejected(&st) { wire::status_label(&st) } else { x }
    };
    let t = order_time(r);
    json!({
        "id": s(r.get("omsOrderId")), "exchangeOrderId": s(r.get("exchangeOrderId")), "symbol": s(r.get("tradingSymbol")),
        "exchange": s(r.get("exchange")), "token": num(r.get("instrumentToken")), "side": s(r.get("orderSide")), "type": s(r.get("orderType")),
        "product": s(r.get("product")), "variant": wire::exec_type(r), "leg": s(r.get("legOrderIndicator")), "validity": s(r.get("validity")),
        "quantity": num(r.get("quantity")), "filled": num(r.get("filledQuantity")), "pending": num(r.get("remainingQuantity")),
        "price": num(r.get("price")), "trigger": num(r.get("triggerPrice")),
        "avgPrice": avg_price(r),
        "status": wire::status_label(&st), "state": wire::order_state(&st), "rawStatus": st, "reason": reason,
        "time": if t > 0 { ist_datetime(t) } else { String::new() },
    })
}

fn status_cell(r: &Row) -> crate::out::Cell {
    let st = s(r.get("orderStatus"));
    let style = match wire::order_state(&st) {
        "filled" => Some(Style::Green),
        "rejected" => Some(Style::Red),
        "cancelled" => Some(Style::Dim),
        "working" | "placing" => Some(Style::Yellow),
        _ => None,
    };
    styled(wire::status_label(&st), style)
}

pub fn orders(app: &mut App, a: OrdersArgs) -> Result<()> {
    let mut rows = vec![];
    if !a.done {
        rows.extend(app.orders(true)?);
    }
    if !a.open {
        rows.extend(app.orders(false)?);
    }
    rows.retain(|r| match (a.open, a.done) {
        (true, _) => !wire::is_terminal(&s(r.get("orderStatus"))),
        (_, true) => wire::is_terminal(&s(r.get("orderStatus"))),
        _ => true,
    });
    // De-duplicate (a row can appear in both books while it changes state) and sort newest first.
    let mut seen = std::collections::HashSet::new();
    rows.retain(|r| seen.insert(format!("{}|{}", s(r.get("omsOrderId")), s(r.get("legOrderIndicator")))));
    rows.sort_by_key(|r| std::cmp::Reverse(order_time(r)));
    if app.g.json {
        app.out.json(&rows.iter().map(order_json).collect::<Vec<_>>());
        return Ok(());
    }
    let mut t = Table::new(vec![
        col("TIME").p(5),
        col("ID").p(7),
        col("SYMBOL").p(9),
        col("SIDE").p(8),
        col("TYPE").p(4),
        col("PRODUCT").p(3),
        rcol("QTY").p(8),
        rcol("PRICE").p(7),
        col("STATUS").p(9),
        col("REASON").p(2).max(40),
    ])
    .empty("No orders today.");
    for r in &rows {
        let j = order_json(r);
        let side = s(r.get("orderSide")).to_ascii_uppercase();
        let ty = {
            let ty = s(r.get("orderType"));
            let ex = wire::exec_type(r);
            if ex != "REGULAR" { format!("{ty} {ex}") } else { ty }
        };
        let price = {
            let p = num(r.get("price"));
            let tr = num(r.get("triggerPrice"));
            let avg = j["avgPrice"].as_f64().unwrap_or(0.0);
            if avg > 0.0 && num(r.get("filledQuantity")) > 0.0 {
                m2(avg)
            } else if tr > 0.0 && p > 0.0 {
                format!("{} / {}", m2(p), m2(tr))
            } else if tr > 0.0 {
                format!("trg {}", m2(tr))
            } else if p > 0.0 {
                m2(p)
            } else {
                "MKT".into()
            }
        };
        t.push(vec![
            j["time"].as_str().unwrap_or("").get(11..19).unwrap_or("").into(),
            s(r.get("omsOrderId")).into(),
            s(r.get("tradingSymbol")).into(),
            styled(side.clone(), Some(if side == "BUY" { Style::Green } else { Style::Red })),
            ty.into(),
            s(r.get("product")).into(),
            format!("{}/{}", money(num(r.get("filledQuantity")), 0), money(num(r.get("quantity")), 0)).into(),
            price.into(),
            status_cell(r),
            j["reason"].as_str().unwrap_or("").into(),
        ]);
    }
    app.out.table(&t);
    Ok(())
}

pub fn order(app: &mut App, id: &str) -> Result<()> {
    let (r, _) = app.find_order(id)?;
    if app.g.json {
        let mut j = order_json(&r);
        j["raw"] = Value::Object(r.clone());
        app.out.json(&j);
        return Ok(());
    }
    let j = order_json(&r);
    let g = |k: &str| match &j[k] {
        Value::String(x) => x.clone(),
        Value::Number(n) => n.as_f64().map(|f| if f == 0.0 { String::new() } else { crate::instruments::trim_num(f) }).unwrap_or_default(),
        _ => String::new(),
    };
    app.out.kv(&[
        ("Order", g("id")),
        ("Exchange id", g("exchangeOrderId")),
        ("Symbol", format!("{} ({})", g("symbol"), g("exchange"))),
        ("Side", g("side")),
        ("Type", format!("{} {}", g("type"), if g("variant") != "REGULAR" { g("variant") } else { String::new() }).trim().to_string()),
        ("Leg", g("leg")),
        ("Product", g("product")),
        ("Validity", g("validity")),
        ("Quantity", format!("{} filled of {}", g("filled").parse::<f64>().map(|_| g("filled")).unwrap_or_else(|_| "0".into()), g("quantity"))),
        ("Price", g("price")),
        ("Trigger", g("trigger")),
        ("Avg price", g("avgPrice")),
        ("Status", status_cell(&r).style.map(|st| app.out.c(st, &g("status"))).unwrap_or_else(|| g("status"))),
        ("Reason", g("reason")),
        ("Time", g("time")),
    ]);
    Ok(())
}

pub fn trades(app: &mut App) -> Result<()> {
    let mut rows: Vec<Row> = app.orders(false)?.into_iter().filter(|r| num(r.get("filledQuantity")) > 0.0).collect();
    rows.sort_by_key(|r| std::cmp::Reverse(order_time(r)));
    if app.g.json {
        app.out.json(&rows.iter().map(order_json).collect::<Vec<_>>());
        return Ok(());
    }
    let mut t = Table::new(vec![
        col("TIME").p(6),
        col("SYMBOL").p(9),
        col("SIDE").p(8),
        rcol("QTY").p(8),
        rcol("PRICE").p(8),
        rcol("VALUE").p(4),
        col("PRODUCT").p(3),
        col("ORDER").p(2),
    ])
    .empty("No trades today.");
    for r in &rows {
        let j = order_json(r);
        let q = num(r.get("filledQuantity"));
        let px = j["avgPrice"].as_f64().unwrap_or(0.0);
        let side = s(r.get("orderSide")).to_ascii_uppercase();
        t.push(vec![
            j["time"].as_str().unwrap_or("").get(11..19).unwrap_or("").into(),
            s(r.get("tradingSymbol")).into(),
            styled(side.clone(), Some(if side == "BUY" { Style::Green } else { Style::Red })),
            money(q, 0).into(),
            m2(px).into(),
            m2(q * px).into(),
            s(r.get("product")).into(),
            s(r.get("omsOrderId")).into(),
        ]);
    }
    app.out.table(&t);
    Ok(())
}
