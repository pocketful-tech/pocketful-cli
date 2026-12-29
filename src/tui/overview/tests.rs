use super::model::{fixtures::mover_rows, parse_movers};
use super::*;
use crate::feed::Tick;
use crate::tui::core::Account;
use crate::tui::portfolio::model::fixtures as pf;
use crate::tui::widgets::{snapshot, test_cx};
use ratatui::crossterm::event::KeyModifiers;
use serde_json::json;

fn key(c: KeyCode) -> KeyEvent {
    KeyEvent::new(c, KeyModifiers::NONE)
}

fn signed_in_cx() -> Cx {
    let mut cx = test_cx();
    cx.account = Some(Account { client_id: "AB1234".into(), name: "TEST USER".into(), profile: "default".into(), read_only: true });
    cx.read_only = true;
    cx
}

/// Twelve more movers on top of the fixture so the lists have to scroll.
fn many_movers() -> Vec<Mover> {
    let mut v = parse_movers(&mover_rows());
    for i in 0..12u64 {
        let up = i % 2 == 0;
        let pct = 0.2 + i as f64 / 10.0;
        let r = json!({"symbol": format!("STOCK{i}"), "tradingSymbol": format!("STOCK{i}-EQ"), "companyName": "X LTD", "exchange": "NSE", "instrumentToken": 5000 + i,
            "ltp": 100.0 + i as f64, "netPrice": if up { pct } else { -pct }, "tradedQuantity": 250_000 * (i + 1)});
        v.extend(parse_movers(&json!({"gainers": [r]})));
    }
    v
}

fn loaded_view() -> OverviewView {
    let mut v = OverviewView::new();
    v.pos.data = Some(pf::position_items());
    let hold = pf::holdings();
    v.hold_order = (0..hold.len()).collect();
    v.hold.data = Some(hold);
    v.funds.data = Some(pf::fund_rows());
    v.orders.data = Some(2);
    v.gtt = Some(1);
    v.movers.data = Some(many_movers());
    v
}

fn with_ticks(cx: &mut Cx) {
    for (i, (_, inst)) in indices().iter().enumerate() {
        let t = Tick {
            exchange: inst.exchange,
            token: inst.token as u32,
            ltp: Some(25000.0 + i as f64 * 100.0),
            change: Some(if i == 4 { -0.4 } else { 120.5 }),
            ..Default::default()
        };
        cx.ticks.insert((t.exchange, t.token), t);
    }
}

fn shot(v: &mut OverviewView, cx: &Cx, w: u16, h: u16) -> String {
    let s = snapshot(w, h, |f| v.render(f, f.area(), cx));
    if std::env::var_os("PF_SNAPSHOT").is_some() {
        println!("--- overview {w}x{h}\n{s}");
    }
    s
}

#[test]
fn layout_at_160x45() {
    let mut cx = signed_in_cx();
    with_ticks(&mut cx);
    let mut v = loaded_view();
    let s = shot(&mut v, &cx, 160, 45);
    for want in [
        "Portfolio value",
        "Day P&L",
        "Total P&L",
        "Available funds",
        "Positions (3)",
        "Holdings (4)",
        "Indices",
        "Movers · Nifty 50",
        "GAINERS",
        "LOSERS",
        "Account",
        "NIFTY 50",
        "INDIA VIX",
        "TRENT",
        "BEL",
        "₹1,25,000.50",
        "Open orders 2",
        "GTT 1",
        "Holdings 4",
        "Positions 4 (3 open)",
    ] {
        assert!(s.contains(want), "missing {want:?}\n{s}");
    }
    assert!(s.lines().all(|l| l.chars().count() <= 160));
    // Every pane got its own rect and they do not overlap.
    let r = v.pane_rects;
    for (i, a) in r.iter().enumerate() {
        assert!(a.width > 0 && a.height > 0, "pane {i} missing");
        for b in r.iter().skip(i + 1) {
            assert!(a.intersection(*b).area() == 0, "{a:?} overlaps {b:?}");
        }
    }
}

#[test]
fn layout_at_100x30() {
    let mut cx = signed_in_cx();
    with_ticks(&mut cx);
    let mut v = loaded_view();
    let s = shot(&mut v, &cx, 100, 30);
    for want in ["Portfolio value", "Positions", "Holdings", "Indices", "Movers", "GAINERS", "LOSERS", "Account", "NIFTY 50", "SYMBOL", "Open orders 2"] {
        assert!(s.contains(want), "missing {want:?}\n{s}");
    }
    let r = v.pane_rects;
    for (i, a) in r.iter().enumerate() {
        assert!(a.width > 0 && a.height > 0, "pane {i} missing");
        for b in r.iter().skip(i + 1) {
            assert!(a.intersection(*b).area() == 0);
        }
    }
}

#[test]
fn tiny_terminals_do_not_panic() {
    let mut cx = signed_in_cx();
    with_ticks(&mut cx);
    for (w, h) in [(80, 24), (60, 16), (40, 10), (20, 6), (10, 3), (1, 1), (200, 70)] {
        let mut v = loaded_view();
        let _ = shot(&mut v, &cx, w, h);
        v.board.zoom = true;
        for p in 0..4 {
            v.board.focus = p;
            let _ = shot(&mut v, &cx, w, h);
        }
    }
    // Nothing loaded yet, and failed loads.
    let mut v = OverviewView::new();
    let s = shot(&mut v, &cx, 120, 36);
    assert!(s.contains("Positions (0)") && s.contains("—"), "{s}");
    v.pos.err = Some("boom".into());
    assert!(shot(&mut v, &cx, 120, 36).contains("boom"));
}

#[test]
fn signed_out_shows_a_prompt() {
    let cx = test_cx();
    let mut v = loaded_view();
    let s = shot(&mut v, &cx, 100, 30);
    assert!(s.contains("Sign in to see your portfolio"), "{s}");
    assert!(!s.contains("Positions (") && !s.contains("TRENT"));
    assert_eq!(v.hints(), vec![("Enter", "sign in")]);
    assert!(v.selected().is_none());
    let mut cx = cx;
    assert!(v.on_key(key(KeyCode::Enter), &mut cx));
    assert!(cx.req_modal.is_some(), "Enter opens the sign-in screen");
}

#[test]
fn focus_keys_and_hints_follow_the_pane() {
    let mut cx = signed_in_cx();
    let mut v = loaded_view();
    shot(&mut v, &cx, 160, 45);
    assert_eq!(v.board.focus, POS);
    assert!(v.hints().iter().all(|h| h.0 != "h/l"));
    assert!(v.on_key(key(KeyCode::Tab), &mut cx));
    assert_eq!(v.board.focus, HOLD);
    v.on_key(key(KeyCode::Tab), &mut cx);
    v.on_key(key(KeyCode::Tab), &mut cx);
    assert_eq!(v.board.focus, MOV);
    assert!(v.hints().contains(&("h/l", "gainers / losers")));
    assert!(v.hints().contains(&("z", "zoom")));
    v.on_key(key(KeyCode::Tab), &mut cx);
    assert_eq!(v.board.focus, POS, "Tab wraps");
    v.on_key(key(KeyCode::BackTab), &mut cx);
    assert_eq!(v.board.focus, MOV);
    // Unused keys fall through to the shell.
    assert!(!v.on_key(key(KeyCode::Char('x')), &mut cx));
}

#[test]
fn enter_opens_the_selected_row_in_chart() {
    let mut cx = signed_in_cx();
    let mut v = loaded_view();
    shot(&mut v, &cx, 160, 45);
    // Positions: the first row is the first open position.
    v.on_key(key(KeyCode::Enter), &mut cx);
    let (ws, inst) = cx.req_goto.take().expect("goto");
    assert_eq!(ws, Ws::Chart);
    assert!(inst.is_some());
    // Holdings, second row.
    v.board.focus = HOLD;
    v.on_key(key(KeyCode::Char('j')), &mut cx);
    assert_eq!(v.selected().map(|i| i.token), Some(1660));
    v.on_key(key(KeyCode::Enter), &mut cx);
    assert_eq!(cx.req_goto.take().and_then(|g| g.1).map(|i| i.token), Some(1660));
    // Movers: gainers first, then h/l switches to the losers.
    v.board.focus = MOV;
    shot(&mut v, &cx, 160, 45);
    v.on_key(key(KeyCode::Enter), &mut cx);
    assert_eq!(cx.req_goto.take().and_then(|g| g.1).map(|i| i.token), Some(1964), "TRENT is the top gainer");
    v.on_key(key(KeyCode::Char('l')), &mut cx);
    shot(&mut v, &cx, 160, 45);
    v.on_key(key(KeyCode::Enter), &mut cx);
    assert_eq!(cx.req_goto.take().and_then(|g| g.1).map(|i| i.token), Some(383), "BEL is the biggest loser");
    // Indices.
    v.board.focus = IDX;
    v.on_key(key(KeyCode::Down), &mut cx);
    assert_eq!(v.selected().map(|i| i.token), Some(26009));
    // Selection never runs off the end.
    v.on_key(key(KeyCode::End), &mut cx);
    v.on_key(key(KeyCode::Down), &mut cx);
    assert_eq!(v.sel[IDX], 4);
    v.on_key(key(KeyCode::Home), &mut cx);
    assert_eq!(v.sel[IDX], 0);
}

#[test]
fn zoom_gives_the_focused_pane_everything() {
    let cx = signed_in_cx();
    let mut v = loaded_view();
    shot(&mut v, &cx, 160, 45);
    let normal = v.pane_rects[HOLD];
    v.board.focus = HOLD;
    v.board.zoom = true;
    let s = shot(&mut v, &cx, 160, 45);
    assert!(v.pane_rects[HOLD].width > normal.width && v.pane_rects[HOLD].height > normal.height);
    assert_eq!(v.pane_rects[POS], Rect::ZERO);
    assert!(s.contains("Holdings (4)") && !s.contains("Positions ("), "{s}");
}

#[test]
fn clicking_a_pane_focuses_it_and_a_row_selects_it() {
    let mut cx = signed_in_cx();
    let mut v = loaded_view();
    shot(&mut v, &cx, 160, 45);
    let rows = v.rows[HOLD];
    assert!(rows.height >= 3);
    let click = |col, row| MouseEvent { kind: MouseEventKind::Down(MouseButton::Left), column: col, row, modifiers: KeyModifiers::NONE };
    assert!(v.on_mouse(click(rows.x + 3, rows.y + 2), Rect::ZERO, &mut cx));
    assert_eq!((v.board.focus, v.sel[HOLD]), (HOLD, 2));
    let g = v.mrows[1];
    assert!(v.on_mouse(click(g.x + 2, g.y + 1), Rect::ZERO, &mut cx));
    assert_eq!((v.board.focus, v.mcol, v.sel[MOV]), (MOV, 1, 1));
}

#[test]
fn movers_follow_live_ticks() {
    let mut cx = signed_in_cx();
    let mut v = loaded_view();
    v.ranked = v.live_movers(&cx);
    assert_eq!(v.ranked.0[0].symbol, "TRENT");
    // SBIN (a loser) turns into the biggest gainer.
    cx.ticks
        .insert((instruments::NSE, 3045), Tick { exchange: instruments::NSE, token: 3045, ltp: Some(1200.0), prev_close: Some(1101.8), ..Default::default() });
    v.ranked = v.live_movers(&cx);
    assert_eq!(v.ranked.0[0].symbol, "SBIN");
    assert!(v.ranked.1.iter().all(|m| m.symbol != "SBIN"));
    assert!(v.ranked.0.len() <= MOVERS_N && v.ranked.1.len() <= MOVERS_N);
}

#[test]
fn cards_show_numbers_and_dashes() {
    let mut cx = signed_in_cx();
    with_ticks(&mut cx);
    let mut v = loaded_view();
    let s = shot(&mut v, &cx, 160, 45);
    let sm = v.summary(&cx).expect("summary");
    assert!(s.contains(&format!("₹{}", money(sm.value))), "{s}");
    let mut empty = OverviewView::new();
    let s = shot(&mut empty, &cx, 160, 45);
    assert!(s.lines().nth(1).is_some_and(|l| l.contains('—')), "{s}");
}

#[test]
fn sessions_reset_and_jobs_drop_stale_results() {
    let mut cx = signed_in_cx();
    let mut v = loaded_view();
    v.on_session(&mut cx);
    assert!(v.pos.data.is_none() && v.hold.data.is_none() && v.movers.data.is_none());
    assert!(v.pos.loading && v.hold.loading && v.funds.loading && v.orders.loading && v.movers.loading, "everything reloads");
    // An old result (wrong seq) is ignored.
    let done = JobDone { owner: ID, tag: "funds:0".into(), result: Ok(Box::new(FundsLoad(pf::fund_rows()))) };
    v.on_job(done, &mut cx);
    assert!(v.funds.data.is_none());
    let done = JobDone { owner: ID, tag: format!("funds:{}", v.funds.seq), result: Ok(Box::new(FundsLoad(pf::fund_rows()))) };
    v.on_job(done, &mut cx);
    assert!(v.funds.data.is_some() && !v.funds.loading);
    let done = JobDone { owner: ID, tag: format!("movers:{}", v.movers.seq), result: Err(Error::other("Boom", "no screener")) };
    v.on_job(done, &mut cx);
    assert!(v.movers.err.as_deref().is_some_and(|e| e.contains("no screener")));
}
