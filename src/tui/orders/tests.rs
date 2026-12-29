use super::model::*;
use super::*;
use crate::feed::Tick;
use crate::tui::core::{Account, Level};
use crate::tui::widgets::{snapshot, test_cx};
use ratatui::crossterm::event::{KeyEventKind, KeyEventState};
use serde_json::json;

fn row(v: Value) -> Row {
    v.as_object().cloned().unwrap_or_default()
}

const T0: i64 = 1_767_000_000; // seconds

#[allow(clippy::too_many_arguments)]
fn order(id: &str, sym: &str, token: u64, side: &str, status: &str, qty: u32, filled: u32, price: f64, i: i64, extra: Value) -> Row {
    let mut r = row(json!({
        "omsOrderId": id, "exchangeOrderId": format!("1100{id}"), "tradingSymbol": sym, "exchange": "NSE", "instrumentToken": token,
        "orderSide": side, "orderType": if price > 0.0 { "LIMIT" } else { "MARKET" }, "product": "MIS", "validity": "DAY",
        "quantity": qty, "filledQuantity": filled, "remainingQuantity": qty - filled, "price": price, "triggerPrice": 0,
        "averagePrice": if filled > 0 { price - 0.2 } else { 0.0 }, "orderStatus": status, "executionType": "REGULAR",
        "legOrderIndicator": "", "rejectionReason": "NONE", "orderEntryTime": T0 + i * 61,
    }));
    if let Some(o) = extra.as_object() {
        for (k, v) in o {
            r.insert(k.clone(), v.clone());
        }
    }
    r
}

fn fixtures() -> Vec<Row> {
    vec![
        order("2601010001", "INFY-EQ", 1594, "BUY", "CONFIRMED", 10, 0, 1500.0, 0, json!({})),
        order("2601010002", "TCS-EQ", 11536, "SELL", "COMPLETE", 5, 5, 3500.0, 1, json!({"exchangeTime": T0 + 150})),
        order(
            "2601010003",
            "RELIANCE-EQ",
            2885,
            "BUY",
            "REJECTED",
            20,
            0,
            1250.0,
            2,
            json!({"rejectionReason": "RMS: Margin exceeds. Required 25,000, available 12,400"}),
        ),
        order("2601010004", "SBIN-EQ", 3045, "BUY", "PARTIAL_TRADE", 100, 40, 620.0, 3, json!({})),
        order("2601010005", "ITC-EQ", 1660, "BUY", "AMO_NEW_CONFIRMED", 50, 0, 410.0, 4, json!({"executionType": "AMO", "product": "CNC"})),
        order(
            "2601010006",
            "HDFCBANK-EQ",
            1333,
            "SELL",
            "CONFIRMED",
            15,
            0,
            1610.0,
            5,
            json!({"executionType": "CO", "orderType": "SL", "triggerPrice": 1600, "legOrderIndicator": "FIRST"}),
        ),
        order("2601010007", "WIPRO-EQ", 3787, "SELL", "CANCEL_CONFIRMED", 30, 0, 250.0, 6, json!({})),
    ]
}

fn gtts() -> Vec<Row> {
    vec![
        row(json!({"id": "g-1", "actionType": "single_order", "status": "Active", "createdAt": "2026-12-20 10:15:30", "updatedAt": "2026-12-20 10:15:30",
            "expiryTime": "2027-12-20", "order": {"exchange": "NSE", "token": 1594, "tradingSymbol": "INFY-EQ", "orderSide": "BUY", "quantity": 10, "price": 1450, "triggerPrice": 1455, "product": "CNC"}})),
        row(json!({"id": "g-2", "actionType": "oco", "status": "Triggered", "createdAt": "2026-12-18 09:30:00", "updatedAt": "2026-12-19 11:00:00",
            "order": {"exchange": "NSE", "token": 11536, "tradingSymbol": "TCS-EQ", "orderSide": "SELL", "quantity": 5, "price": 3700, "triggerPrice": 3690,
            "slOrderPrice": 3300, "slTriggerPrice": 3310, "product": "CNC"}})),
    ]
}

fn loaded_view() -> OrdersView {
    let mut v = OrdersView::new();
    v.orders = fixtures()
        .into_iter()
        .map(|r| {
            let inst = instruments::normalize(&r, None, false);
            OrdRow::new(r, inst)
        })
        .collect();
    v.orders.sort_by_key(|r| std::cmp::Reverse(r.time_ms()));
    v.gtts = gtts()
        .into_iter()
        .map(|r| {
            let inst = r.get("order").and_then(Value::as_object).and_then(|o| instruments::normalize(o, None, false));
            GttRow::new(r, inst)
        })
        .collect();
    v.loaded = true;
    v.last_ok = Some(Instant::now());
    v.last_render = Some(Instant::now());
    v
}

fn signed_in() -> Cx {
    let mut cx = test_cx();
    cx.account = Some(Account { client_id: "ABC123".into(), name: "T".into(), profile: "default".into(), read_only: false });
    let t = Tick { ltp: Some(1512.3), ..Default::default() };
    cx.ticks.insert((1, 1594), t);
    cx
}

fn key(c: KeyCode) -> KeyEvent {
    KeyEvent { code: c, modifiers: KeyModifiers::NONE, kind: KeyEventKind::Press, state: KeyEventState::NONE }
}

/* ------------------------------------------------------------------ model */

#[test]
fn tabs_filter_and_count() {
    let v = loaded_view();
    assert_eq!(v.count(Tab::All), 7);
    assert_eq!(v.count(Tab::Open), 4, "INFY, SBIN partial, ITC AMO, HDFCBANK cover");
    assert_eq!(v.count(Tab::Executed), 3, "complete, rejected, cancelled");
    assert_eq!(v.count(Tab::Trades), 2, "TCS and the partial SBIN fill");
    assert_eq!(v.count(Tab::Gtt), 2);
}

#[test]
fn status_mapping() {
    let v = loaded_view();
    let by = |sym: &str| v.orders.iter().find(|r| r.symbol() == sym).cloned().unwrap();
    assert_eq!(by("INFY-EQ").state(), "working");
    assert_eq!(by("TCS-EQ").state(), "filled");
    assert_eq!(by("RELIANCE-EQ").state(), "rejected");
    assert_eq!(by("WIPRO-EQ").state(), "cancelled");
    assert_eq!(by("SBIN-EQ").status_text(), "PARTIAL");
    assert_eq!(by("ITC-EQ").status_text(), "AMO NEW OPEN");
    assert_eq!(by("INFY-EQ").status_text(), "OPEN");
    assert_eq!(by("ITC-EQ").type_short(), "LIMIT AMO");
    assert_eq!(by("HDFCBANK-EQ").type_short(), "SL CO");
    assert_eq!(by("HDFCBANK-EQ").leg_label(), "Entry leg");
    assert!(by("RELIANCE-EQ").reason().starts_with("RMS"));
    assert!(by("TCS-EQ").reason().is_empty());
    assert_eq!(gtt_state("Active"), "working");
    assert_eq!(gtt_state("Triggered"), "filled");
    assert_eq!(gtt_state("Cancelled"), "cancelled");
}

#[test]
fn open_partial_reads_partial() {
    let r = OrdRow::new(order("1", "X", 1, "BUY", "CONFIRMED", 10, 4, 100.0, 0, json!({})), None);
    assert_eq!(r.status_text(), "PARTIAL");
    assert!((r.fill_frac() - 0.4).abs() < 1e-9);
}

#[test]
fn frame_updates_in_place_and_toasts() {
    let mut v = loaded_view();
    let frame = json!({"tlOrderUpdatePacket": {"oms_order_id": "2601010001", "order_status": "COMPLETE", "filled_quantity": 10, "average_price": 1512.3}});
    let (fr, is_order) = wire::parse_order_frame(&frame);
    assert!(is_order);
    let n = v.orders.len();
    let m = merge_frame(&mut v.orders, fr, 0);
    assert_eq!(v.orders.len(), n);
    assert!(!m.is_new);
    let r = v.orders.iter().find(|r| r.id() == "2601010001").unwrap();
    assert_eq!(r.state(), "filled");
    assert_eq!(r.symbol(), "INFY-EQ", "untouched fields survive the merge");
    let (lvl, text, fl) = change_of(r, false, &m.old_status, m.old_filled).unwrap();
    assert_eq!(lvl, Level::Success);
    assert_eq!(text, "BUY 10 INFY-EQ: complete @ 1,512.30");
    assert_eq!(fl, Flash::Good);
}

#[test]
fn rejected_frame_is_an_error_toast_with_reason() {
    let mut v = loaded_view();
    let frame = json!({"oms_order_id": "2601010001", "order_status": "REJECTED", "rejection_reason": "Price outside circuit limits"});
    let (fr, _) = wire::parse_order_frame(&frame);
    let m = merge_frame(&mut v.orders, fr, 0);
    let r = v.orders.iter().find(|r| r.id() == "2601010001").unwrap();
    let (lvl, text, _) = change_of(r, false, &m.old_status, m.old_filled).unwrap();
    assert_eq!(lvl, Level::Error);
    assert!(text.contains("rejected (Price outside circuit limits)"), "{text}");
}

#[test]
fn new_order_frame_is_inserted_on_top() {
    let mut v = loaded_view();
    let frame =
        json!({"oms_order_id": "9", "order_status": "CONFIRMED", "trading_symbol": "ZOMATO-EQ", "order_side": "BUY", "quantity": 3, "exchange_str": "NSE"});
    let (fr, is_order) = wire::parse_order_frame(&frame);
    assert!(is_order);
    let m = merge_frame(&mut v.orders, fr, 1_900_000_000_000);
    assert!(m.is_new);
    assert_eq!(v.orders[0].id(), "9");
    assert!(change_of(&v.orders[0], true, "", 0.0).is_none(), "a new working order is not toasted");
}

#[test]
fn partial_fill_toast() {
    let mut r = OrdRow::new(order("1", "SBIN-EQ", 1, "BUY", "PARTIAL_TRADE", 100, 40, 620.0, 0, json!({})), None);
    let c = change_of(&r, false, "CONFIRMED", 0.0).unwrap();
    assert_eq!(c.0, Level::Info);
    assert!(c.1.contains("40 of 100 filled"), "{}", c.1);
    r.row.insert("filledQuantity".into(), json!(40));
    assert!(change_of(&r, false, "PARTIAL_TRADE", 40.0).is_none());
}

#[test]
fn gtt_distance() {
    assert!((dist_pct(1530.0, 1500.0).unwrap() - 2.0).abs() < 1e-9);
    assert!(dist_pct(0.0, 1500.0).is_none());
    let g = GttRow::new(gtts().remove(1), None);
    assert!(g.is_oco());
    assert_eq!(g.sl_trigger(), 3310.0);
    assert_eq!(g.created_short(), "12-18 09:30");
}

/* ------------------------------------------------------------------ behaviour */

#[test]
fn cancel_opens_confirm_and_read_only_refuses() {
    let mut v = loaded_view();
    let mut cx = signed_in();
    assert!(v.on_key(key(KeyCode::Char('x')), &mut cx));
    assert!(cx.req_modal.is_some(), "x asks first");
    cx.req_modal = None;
    cx.read_only = true;
    v.on_key(key(KeyCode::Char('x')), &mut cx);
    assert!(cx.req_modal.is_none());
    assert!(cx.toasts.iter().any(|t| t.text.contains("read-only")));
    v.on_key(key(KeyCode::Char('m')), &mut cx);
    assert!(cx.req_modal.is_none());
}

#[test]
fn cancel_all_and_modify() {
    let mut v = loaded_view();
    let mut cx = signed_in();
    v.on_key(key(KeyCode::Char('X')), &mut cx);
    assert!(cx.req_modal.is_some());
    cx.req_modal = None;
    v.on_key(key(KeyCode::Char('m')), &mut cx);
    assert!(cx.req_modal.is_some(), "modify opens the ticket");
}

#[test]
fn executed_order_cannot_be_cancelled() {
    let mut v = loaded_view();
    let mut cx = signed_in();
    v.set_tab(Tab::Executed);
    v.on_key(key(KeyCode::Char('x')), &mut cx);
    assert!(cx.req_modal.is_none());
}

#[test]
fn gtt_cancel_confirm() {
    let mut v = loaded_view();
    let mut cx = signed_in();
    v.set_tab(Tab::Gtt);
    v.on_key(key(KeyCode::Char('x')), &mut cx);
    assert!(cx.req_modal.is_some());
}

#[test]
fn keys_switch_tabs_and_move() {
    let mut v = loaded_view();
    let mut cx = signed_in();
    assert!(v.on_key(key(KeyCode::Tab), &mut cx));
    assert_eq!(v.tab, Tab::Executed);
    assert!(v.on_key(key(KeyCode::Char('[')), &mut cx));
    assert_eq!(v.tab, Tab::Open);
    v.on_key(key(KeyCode::Char('G')), &mut cx);
    assert_eq!(v.sel_idx(), 3);
    v.on_key(key(KeyCode::Char('g')), &mut cx);
    assert_eq!(v.sel_idx(), 0);
    assert!(v.selected().is_some(), "selected instrument for c / b / s");
    assert!(!v.on_key(key(KeyCode::Char('z')), &mut cx));
}

#[test]
fn selection_follows_row_after_reload() {
    let mut v = loaded_view();
    let mut cx = signed_in();
    v.on_key(key(KeyCode::Down), &mut cx);
    let id = v.current_order().unwrap().id();
    let frame = json!({"oms_order_id": "77", "order_status": "CONFIRMED", "trading_symbol": "NEW", "order_side": "BUY", "quantity": 1, "exchange_str": "NSE"});
    v.on_user("order", &frame, &mut cx);
    assert_eq!(v.current_order().unwrap().id(), id);
}

#[test]
fn trade_push_without_order_fields_asks_for_reload() {
    let mut v = loaded_view();
    let mut cx = signed_in();
    v.on_user("trade", &json!({"foo": 1}), &mut cx);
    assert!(v.reload_at.is_some());
}

/* ------------------------------------------------------------------ render */

fn draw(v: &mut OrdersView, cx: &Cx, w: u16, h: u16) -> String {
    snapshot(w, h, |f| v.render(f, Rect::new(0, 0, w, h), cx))
}

#[test]
fn snapshots_every_tab_and_size() {
    let print = std::env::var("PF_SNAPSHOT").is_ok();
    for (w, h) in [(160u16, 45u16), (120, 32), (80, 24)] {
        for tab in Tab::ALL {
            let mut v = loaded_view();
            let cx = signed_in();
            v.set_tab(tab);
            let out = draw(&mut v, &cx, w, h);
            if print {
                println!("===== {} {w}x{h} =====\n{out}", tab.label());
            }
            assert!(out.contains("Orders"), "panel title");
            assert!(out.contains(&format!("{} {}", tab.label(), v.count(tab))), "tab label with count");
            match tab {
                Tab::Gtt => assert!(out.contains("INFY"), "{out}"),
                Tab::Open | Tab::All => assert!(out.contains("INFY"), "{out}"),
                Tab::Executed => assert!(out.contains("TCS"), "{out}"),
                Tab::Trades => assert!(out.contains("SBIN"), "{out}"),
            }
        }
    }
}

#[test]
fn detail_shows_rejection_reason_and_ltp() {
    let mut cx = signed_in();
    let mut v = loaded_view();
    v.set_tab(Tab::Executed);
    let idx = v.visible().iter().position(|i| v.orders[*i].symbol() == "RELIANCE-EQ").unwrap();
    v.set_sel(idx);
    let out = draw(&mut v, &cx, 160, 45);
    assert!(out.contains("RMS: Margin exceeds"), "{out}");
    assert!(out.contains("Timeline"));
    cx.ticks.clear();
    let mut v = loaded_view();
    v.set_sel(v.visible().iter().position(|i| v.orders[*i].symbol() == "INFY-EQ").unwrap());
    let out = draw(&mut v, &signed_in(), 160, 45);
    assert!(out.contains("1,512.30"), "live LTP in the pane\n{out}");
}

#[test]
fn small_screen_detail_is_full_screen() {
    let cx = signed_in();
    let mut v = loaded_view();
    v.on_key(key(KeyCode::Enter), &mut signed_in());
    let out = draw(&mut v, &cx, 80, 24);
    assert!(out.contains("Order detail"), "{out}");
    if std::env::var("PF_SNAPSHOT").is_ok() {
        println!("===== detail 80x24 =====\n{out}");
    }
    v.on_key(key(KeyCode::Esc), &mut signed_in());
    assert!(!v.detail_focus);
}

#[test]
fn states_never_blank() {
    let cx = signed_in();
    let mut v = OrdersView::new();
    assert!(draw(&mut v, &cx, 100, 30).contains("Loading"), "loading");
    v.error = Some("boom".into());
    assert!(draw(&mut v, &cx, 100, 30).contains("boom"), "error");
    v.loaded = true;
    assert!(draw(&mut v, &cx, 100, 30).contains("No open orders"), "empty");
    v.set_tab(Tab::Trades);
    assert!(draw(&mut v, &cx, 100, 30).contains("No trades today"));
    let mut v2 = OrdersView::new();
    assert!(draw(&mut v2, &test_cx(), 100, 30).contains("Not signed in"));
}

#[test]
fn no_panic_at_any_size() {
    for (w, h) in [(250u16, 70u16), (1, 1), (10, 3), (30, 8), (60, 12), (79, 23), (149, 31), (151, 29)] {
        for tab in Tab::ALL {
            for focus in [false, true] {
                let mut v = loaded_view();
                let mut cx = signed_in();
                cx.read_only = true;
                v.set_tab(tab);
                v.detail_focus = focus;
                let _ = draw(&mut v, &cx, w, h);
            }
        }
    }
}

#[test]
fn mouse_selects_row_and_tab() {
    let mut v = loaded_view();
    let mut cx = signed_in();
    let _ = draw(&mut v, &cx, 120, 32);
    let (r, t) = v.tab_rects[1];
    let click = |c: u16, row: u16| MouseEvent { kind: MouseEventKind::Down(MouseButton::Left), column: c, row, modifiers: KeyModifiers::NONE };
    assert!(v.on_mouse(click(r.x, r.y), Rect::default(), &mut cx));
    assert_eq!(v.tab, t);
    let _ = draw(&mut v, &cx, 120, 32);
    let b = v.body;
    assert!(v.on_mouse(click(b.x + 2, b.y + 1), Rect::default(), &mut cx));
    assert_eq!(v.sel_idx(), 1);
    let wheel = MouseEvent { kind: MouseEventKind::ScrollDown, column: b.x + 1, row: b.y, modifiers: KeyModifiers::NONE };
    v.on_mouse(wheel, Rect::default(), &mut cx);
    assert_eq!(v.sel_idx(), 2);
}
