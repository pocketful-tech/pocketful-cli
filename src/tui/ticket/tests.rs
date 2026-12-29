//! Ticket tests: fixtures, validation, plan equivalence with the CLI path, and text snapshots (PF_SNAPSHOT=1 prints them).

use super::form::{Field, Form, Market};
use super::*;
use crate::feed::{Level, Tick};
use crate::instruments::{Instrument, normalize};
use crate::planner::{self, Ctx, OType, Ticket as Order};
use crate::tui::widgets::{snapshot, test_cx};
use serde_json::{Value, json};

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
fn gold_fut() -> Instrument {
    inst(json!({"exchange": "MCX", "token": 99001, "tradingSymbol": "GOLDM26DECFUT", "symbol": "GOLDM", "tickSize": 1.0, "boardLotQuantity": 100}))
}

fn mk(ltp: f64) -> Market {
    Market { ltp: Some(ltp), band: None }
}

fn tick_for(i: &Instrument, ltp: f64) -> Tick {
    let mut t = Tick { exchange: i.exchange, token: i.token as u32, ltp: Some(ltp), change: Some(ltp * 0.01), ..Default::default() };
    t.lower_circuit = Some(ltp * 0.8);
    t.upper_circuit = Some(ltp * 1.2);
    let lv = |p: f64, q: u32| Level { price: p, qty: q, orders: 3 };
    t.bids = vec![lv(ltp - 0.05, 750), lv(ltp - 0.10, 1200), lv(ltp - 0.15, 300)];
    t.asks = vec![lv(ltp + 0.05, 450), lv(ltp + 0.10, 900), lv(ltp + 0.15, 1500)];
    t
}

fn cx_with(i: &Instrument, ltp: f64) -> Cx {
    let mut cx = test_cx();
    cx.ticks.insert((i.exchange, i.token as u32), tick_for(i, ltp));
    cx
}

#[test]
fn prefill_rounds_to_tick_and_defaults() {
    let f = Form::new(reliance(), 1, Some(2456.337));
    assert_eq!(f.price, "2456.35");
    assert_eq!(f.qty, "1");
    assert_eq!(f.product_name(), "CNC");
    let f = Form::new(nifty_opt(), -1, Some(120.52));
    assert_eq!(f.product_name(), "NRML");
    assert!(f.lots_mode());
    assert_eq!(f.units(), Some(75.0));
}

#[test]
fn bad_tick_is_flagged_and_blocks() {
    let mut f = Form::new(reliance(), 1, Some(100.0));
    f.price = "100.03".into();
    let ev = f.evaluate(&mk(100.0), "C1");
    assert!(ev.error_for(Field::Price, true).unwrap().contains("tick"));
    assert!(!ev.ok());
    f.price = "100.05".into();
    assert!(f.evaluate(&mk(100.0), "C1").ok());
}

#[test]
fn fractional_lots_and_zero_qty_rejected() {
    let mut f = Form::new(nifty_opt(), 1, Some(120.5));
    f.qty = "1.5".into();
    assert!(f.evaluate(&mk(120.5), "C1").error_for(Field::Qty, true).unwrap().contains("Whole lots"));
    f.qty = "0".into();
    assert!(f.evaluate(&mk(120.5), "C1").error_for(Field::Qty, true).unwrap().contains("at least 1"));
    f.qty = String::new();
    let ev = f.evaluate(&mk(120.5), "C1");
    assert!(ev.error_for(Field::Qty, false).is_none(), "empty input stays quiet until touched");
    assert!(ev.error_for(Field::Qty, true).is_some());
    // the planner itself refuses a non-multiple of the lot size
    let mut t = Order::new(1, OType::Limit, 80.0);
    t.limit = Some(120.5);
    t.product = "NRML".into();
    let n = nifty_opt();
    assert!(planner::plan_place(&t, &Ctx { client_id: "C1", inst: &n, ltp: None, amo: false }).is_err());
}

#[test]
fn market_order_clears_price() {
    let mut f = Form::new(reliance(), 1, Some(100.0));
    assert_eq!(f.order().limit, Some(100.0));
    f.cycle(Field::Type, 1, Some(100.0)); // Limit -> Market
    assert_eq!(f.otype, OType::Market);
    assert!(f.price.is_empty());
    let ev = f.evaluate(&mk(100.0), "C1");
    assert!(ev.ok());
    assert_eq!(ev.order.limit, None);
    assert_eq!(ev.plan.unwrap().body.unwrap()["price"], 0);
    // back to Limit re-prefills from LTP
    f.cycle(Field::Type, -1, Some(100.0));
    assert_eq!(f.price, "100.00");
}

#[test]
fn freeze_qty_warns_and_slices() {
    let mut f = Form::new(nifty_opt(), 1, Some(120.5));
    f.qty = "30".into(); // 2250 units > 1800
    let ev = f.evaluate(&mk(120.5), "C1");
    assert!(ev.warn_for(Field::Qty).unwrap().contains("freeze"));
    assert_eq!(ev.plan.unwrap().slices, 2);
}

#[test]
fn price_band_is_enforced() {
    let mut f = Form::new(reliance(), 1, Some(100.0));
    f.price = "130.00".into();
    let m = Market { ltp: Some(100.0), band: Some((80.0, 120.0)) };
    assert!(f.evaluate(&m, "C1").error_for(Field::Price, true).unwrap().contains("band"));
}

#[test]
fn stop_limit_trigger_side_rules() {
    let mut f = Form::new(reliance(), 1, Some(100.0));
    f.otype = OType::StopLimit;
    f.price = "100.00".into();
    f.trigger = "101.00".into();
    assert!(f.evaluate(&mk(100.0), "C1").error_for(Field::Trigger, true).is_some());
    f.trigger = "99.50".into();
    assert!(f.evaluate(&mk(100.0), "C1").ok());
}

#[test]
fn stepping_by_tick_and_lots() {
    let mut f = Form::new(reliance(), 1, Some(100.0));
    f.step(Field::Price, 1, Some(100.0));
    assert_eq!(f.price, "100.05");
    f.step(Field::Price, -1, Some(100.0));
    f.step(Field::Price, -1, Some(100.0));
    assert_eq!(f.price, "99.95");
    f.step(Field::Qty, 1, None);
    assert_eq!(f.qty, "2");
    f.step(Field::Qty, -1, None);
    f.step(Field::Qty, -1, None);
    assert_eq!(f.qty, "1");
}

#[test]
fn sl_and_target_promote_to_bracket_intraday() {
    let mut f = Form::new(reliance(), 1, Some(100.0));
    f.advanced = true;
    f.sl = "98.00".into();
    f.target = "104.00".into();
    let ev = f.evaluate(&mk(100.0), "C1");
    let p = ev.plan.unwrap();
    assert_eq!(p.kind, "bracket");
    assert_eq!(p.body.unwrap()["product"], "MIS");
    f.sl = "101.00".into();
    assert!(f.evaluate(&mk(100.0), "C1").error_for(Field::StopLoss, true).unwrap().contains("below"));
}

/// The ticket must build byte-identical bodies to what `cmd_trade::place` builds for the same inputs.
#[test]
fn plan_matches_cli_path_equity_limit() {
    let r = reliance();
    let mut f = Form::new(r.clone(), 1, Some(1500.05));
    f.qty = "10".into();
    f.price = "1500.05".into();
    let mine = f.evaluate(&mk(1500.05), "C1").plan.unwrap();
    let mut t = Order::new(1, crate::cmd_trade::otype(Some(1500.05), None), 10.0);
    t.limit = Some(1500.05);
    t.product = "CNC".into();
    t.validity = "DAY".into();
    let cli = planner::plan_place(&t, &Ctx { client_id: "C1", inst: &r, ltp: Some(1500.05), amo: false }).unwrap();
    assert_eq!(mine.path, cli.path);
    assert_eq!(mine.body, cli.body);
}

#[test]
fn plan_matches_cli_path_option_lots_sl_ioc() {
    let n = nifty_opt();
    let mut f = Form::new(n.clone(), -1, Some(120.5));
    f.qty = "2".into();
    f.otype = OType::StopLimit;
    f.price = "119.00".into();
    f.trigger = "119.50".into();
    f.ioc = true;
    f.product = 1; // MIS
    let mine = f.evaluate(&mk(120.5), "C1").plan.unwrap();
    let mut t = Order::new(-1, crate::cmd_trade::otype(Some(119.0), Some(119.5)), 150.0);
    t.limit = Some(119.0);
    t.stop = Some(119.5);
    t.product = "MIS".into();
    t.validity = "IOC".into();
    let cli = planner::plan_place(&t, &Ctx { client_id: "C1", inst: &n, ltp: Some(120.5), amo: false }).unwrap();
    assert_eq!(mine.body, cli.body);
}

#[test]
fn plan_matches_cli_path_mcx_lots_on_wire() {
    let g = gold_fut();
    let mut f = Form::new(g.clone(), 1, Some(72000.0));
    f.qty = "3".into();
    f.otype = OType::Market;
    f.price.clear();
    let mine = f.evaluate(&mk(72000.0), "C1").plan.unwrap();
    assert_eq!(mine.body.as_ref().unwrap()["quantity"], 3); // MCX travels as lots
    let mut t = Order::new(1, OType::Market, 300.0);
    t.product = "NRML".into();
    let cli = planner::plan_place(&t, &Ctx { client_id: "C1", inst: &g, ltp: Some(72000.0), amo: false }).unwrap();
    assert_eq!(mine.body, cli.body);
}

fn order_row() -> Row {
    json!({"omsOrderId": "2412290001", "exchangeOrderId": "1100001", "orderSide": "BUY", "orderType": "LIMIT", "price": 120.5,
        "triggerPrice": 0, "quantity": 75, "product": "NRML", "validity": "DAY", "executionType": "REGULAR",
        "filledQuantity": 0, "remainingQuantity": 75, "lastActivityReference": 1700000000000000001u64, "orderStatus": "OPEN"})
    .as_object()
    .unwrap()
    .clone()
}

#[test]
fn modify_prefills_and_matches_cli_plan() {
    let n = nifty_opt();
    let row = order_row();
    let mut f = Form::for_modify(n.clone(), row.clone(), Some(120.0));
    assert_eq!(f.side, 1);
    assert_eq!(f.qty, "1"); // 75 units = 1 lot
    assert_eq!(f.price, "120.50");
    assert_eq!(f.product_name(), "NRML");
    assert!(!f.visible().contains(&Field::Side));
    f.price = "121.00".into();
    let mine = f.evaluate(&mk(120.0), "C1").plan.unwrap();
    let mut t = Order::new(1, OType::Limit, 75.0);
    t.limit = Some(121.0);
    t.validity = "DAY".into();
    let cli = planner::plan_modify(&t, &row, &Ctx { client_id: "C1", inst: &n, ltp: Some(120.0), amo: false }, None).unwrap();
    assert_eq!(mine.path, "v1/orderapis/modifyOrder");
    assert_eq!(mine.body, cli.body);
}

/* ------------------------------------------------------------------ rendering */

fn show(name: &str, s: &str) {
    if std::env::var("PF_SNAPSHOT").is_ok() {
        println!("---- {name} ----\n{s}");
    }
}

fn draw(t: &mut Ticket, cx: &Cx, w: u16, h: u16) -> String {
    snapshot(w, h, |f| t.render(f, f.area(), cx))
}

#[test]
fn snapshot_buy_equity_wide_and_narrow() {
    let r = reliance();
    let cx = cx_with(&r, 2456.30);
    let mut t = Ticket::new(r, 1, &cx);
    let a = draw(&mut t, &cx, 160, 45);
    show("buy 160x45", &a);
    assert!(a.contains("BUY RELIANCE · NSE"));
    assert!(a.contains("DEPTH") && a.contains("ESTIMATE"));
    let b = draw(&mut t, &cx, 80, 24);
    show("buy 80x24", &b);
    assert!(b.contains("Review BUY order"));
}

#[test]
fn snapshot_sell_option_lots_with_errors() {
    let n = nifty_opt();
    let cx = cx_with(&n, 120.50);
    let mut t = Ticket::new(n, -1, &cx);
    t.f.qty = "31".into(); // over the freeze limit
    t.f.touched.push(Field::Price);
    t.f.price = "120.53".into();
    t.f.advanced = true;
    let a = draw(&mut t, &cx, 160, 45);
    show("sell option 160x45", &a);
    assert!(a.contains("SELL NIFTY") && a.contains("Not on tick"));
    let b = draw(&mut t, &cx, 80, 24);
    show("sell option 80x24", &b);
    assert!(b.contains("lots · 1 lot = 75"));
}

#[test]
fn snapshot_stop_limit_and_review() {
    let r = reliance();
    let mut cx = cx_with(&r, 2456.30);
    let mut t = Ticket::new(r, 1, &cx);
    t.f.otype = OType::StopLimit;
    t.f.price = "2460.00".into();
    t.f.trigger = "2458.00".into();
    let a = draw(&mut t, &cx, 80, 24);
    show("stop-limit 80x24", &a);
    assert!(a.contains("Trigger"));
    t.on_key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL), &mut cx);
    assert!(matches!(t.stage, Stage::Confirm(_)));
    let c = draw(&mut t, &cx, 80, 24);
    show("review 80x24", &c);
    assert!(c.contains("BUY 1 RELIANCE @ 2,460.00 trigger 2,458.00 SL CNC"));
    t.on_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE), &mut cx);
    assert!(matches!(t.stage, Stage::Edit));
}

#[test]
fn snapshot_modify_and_readonly() {
    let n = nifty_opt();
    let mut cx = cx_with(&n, 120.50);
    cx.read_only = true;
    let mut t = Ticket::modify(n, order_row(), &cx);
    let a = draw(&mut t, &cx, 160, 45);
    show("modify read-only 160x45", &a);
    assert!(a.contains("MODIFY BUY") && a.contains("READ-ONLY PROFILE"));
    // sending is refused
    t.on_key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL), &mut cx);
    assert!(matches!(t.stage, Stage::Edit));
    cx.read_only = false;
    let mut t = Ticket::modify(nifty_opt(), order_row(), &cx);
    let b = draw(&mut t, &cx, 80, 24);
    show("modify 80x24", &b);
    assert!(b.contains("Send modified BUY order"));
}

#[test]
fn review_summary_text() {
    let n = nifty_opt();
    let f = Form::new(n.clone(), 1, Some(120.5));
    let mut f = f;
    f.price = "120.50".into();
    let ev = f.evaluate(&mk(120.5), "C1");
    let s = super::form::summary(&f, &ev.order, ev.plan.as_ref().unwrap(), Some(9037.0));
    assert_eq!(s, "BUY 1 lot (75) NIFTY 24850 CE @ 120.50 LIMIT NRML · margin ₹9,037");
}

#[test]
fn tiny_sizes_do_not_panic() {
    let r = reliance();
    let cx = cx_with(&r, 100.0);
    let mut t = Ticket::new(r, 1, &cx);
    for (w, h) in [(1, 1), (10, 5), (40, 12), (60, 20), (72, 24), (100, 30), (200, 60)] {
        let _ = draw(&mut t, &cx, w, h);
    }
}

#[test]
fn typing_replaces_prefill_then_appends() {
    let r = reliance();
    let mut cx = cx_with(&r, 100.0);
    let mut t = Ticket::new(r, 1, &cx);
    let key = |c| KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE);
    t.on_key(key('2'), &mut cx);
    t.on_key(key('5'), &mut cx);
    assert_eq!(t.f.qty, "25");
    t.on_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE), &mut cx);
    assert_eq!(t.focus, Field::Price);
    t.on_key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE), &mut cx);
    assert_eq!(t.f.price, "100.05");
    t.on_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE), &mut cx);
    assert!(cx.req_close_modal);
}
