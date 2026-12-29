use super::table::{Col, plan_cols};
use super::*;
use crate::error::Error;
use crate::feed::Tick;
use crate::instruments;
use crate::tui::core::{Cx, JobDone};
use crate::tui::widgets::{snapshot, test_cx};

fn inst(ex: u8, token: u64, sym: &str, strike: Option<f64>, ot: Option<&str>) -> Instrument {
    Instrument {
        exchange: ex,
        exchange_name: instruments::exchange_name(ex).to_string(),
        token,
        trading_symbol: sym.into(),
        symbol: "NIFTY".into(),
        name: "NIFTY".into(),
        instrument_type: if ot.is_some() { "OPTIDX".into() } else { "INDEX".into() },
        segment: None,
        expiry: Some("2026-12-03".into()),
        strike,
        option_type: ot.map(|s| s.to_string()),
        lot_size: 75,
        tick_size: 0.05,
        freeze_qty: None,
        underlying_token: Some(26000),
        is_index: ot.is_none(),
        isin: None,
        is_tradable: None,
        alternate_token: None,
        dpr: None,
        surveillance: None,
        trading_unit_factor: None,
        agri: false,
        mtf_eligible: None,
    }
}

fn fixture() -> ChainData {
    let mut strikes = vec![];
    for n in 0..30u64 {
        let k = 23_300.0 + 50.0 * n as f64;
        let mk = |side: &str, base: u64| Leg {
            inst: inst(instruments::NFO, base + n, &format!("NIFTY26DEC{}{side}", k as u64), Some(k), Some(side)),
            close: ((24_000.0 - k).abs() * 0.4 + 20.0).max(1.0),
        };
        strikes.push(StrikeRow { strike: k, call: Some(mk("CE", 1000)), put: Some(mk("PE", 2000)) });
    }
    let exp = |d: &str| Expiry { label: d.into(), date: d.into(), strikes: vec![] };
    let mut e0 = exp("2026-12-03");
    e0.strikes = strikes;
    ChainData {
        label: "Nifty 50".into(),
        spot_inst: inst(instruments::NSE, 26000, "Nifty 50", None, None),
        spot: 24_020.35,
        expiries: vec![e0, exp("2026-12-10"), exp("2026-12-31")],
        lot: 75,
    }
}

fn ready_view(cx: &mut Cx) -> ChainView {
    let mut v = ChainView::new();
    let d = fixture();
    for (n, r) in d.expiries[0].strikes.iter().enumerate() {
        let oi_c = 100_000.0 + 40_000.0 * (10 - (n as i64 - 18).abs()).max(0) as f64;
        let oi_p = 120_000.0 + 30_000.0 * (10 - (n as i64 - 10).abs()).max(0) as f64;
        for (l, oi) in [(r.call.as_ref(), oi_c), (r.put.as_ref(), oi_p)] {
            let Some(l) = l else { continue };
            cx.ticks.insert(
                (l.inst.exchange, l.inst.token as u32),
                Tick {
                    kind: "marketdata",
                    exchange: l.inst.exchange,
                    token: l.inst.token as u32,
                    ltp: Some(l.close + 1.5),
                    change: Some(1.2),
                    prev_close: Some(l.close),
                    oi: Some(oi),
                    oi_change: Some(if n % 2 == 0 { 12_500.0 } else { -8_000.0 }),
                    volume: Some(150_000 + n as u32 * 1000),
                    iv: Some(13.4),
                    delta: Some(0.5),
                    ..Default::default()
                },
            );
        }
    }
    cx.ticks.insert(
        (instruments::NSE, 26000),
        Tick {
            kind: "compact",
            exchange: instruments::NSE,
            token: 26000,
            ltp: Some(24_020.35),
            change: Some(45.2),
            prev_close: Some(23_975.15),
            ..Default::default()
        },
    );
    v.data = Some(d);
    v.state = State::Ready;
    v.row = 14;
    v.center = true;
    v
}

fn draw(v: &mut ChainView, cx: &Cx, w: u16, h: u16) -> String {
    let s = snapshot(w, h, |f| v.render(f, f.area(), cx));
    if std::env::var_os("PF_SNAPSHOT").is_some() {
        println!("---- {w}x{h}\n{s}");
    }
    s
}

#[test]
fn maths() {
    let mk = |k: f64| StrikeRow {
        strike: k,
        call: Some(Leg { inst: inst(instruments::NFO, k as u64, "C", Some(k), Some("CE")), close: 0.0 }),
        put: Some(Leg { inst: inst(instruments::NFO, k as u64 + 5000, "P", Some(k), Some("PE")), close: 0.0 }),
    };
    let rows = vec![mk(100.0), mk(110.0), mk(120.0)];
    let oi = |i: &Instrument| -> Option<f64> {
        Some(match (i.option_type.as_deref(), i.strike) {
            (Some("CE"), Some(100.0)) => 10.0,
            (Some("CE"), Some(110.0)) => 20.0,
            (Some("CE"), _) => 30.0,
            (_, Some(100.0)) => 30.0,
            (_, Some(110.0)) => 20.0,
            _ => 10.0,
        })
    };
    // Calls total 60, puts total 60.
    assert_eq!(pcr(&rows, &oi), Some(1.0));
    // At 100: puts 20*10+10*20=400. At 110: calls 10*10 + puts 10*10 = 200. At 120: calls 10*20+20*10=400.
    assert_eq!(max_pain(&rows, &oi), Some(110.0));
    assert_eq!(pcr(&[], &oi), None);
    assert_eq!(nearest_index(&rows, 118.0), 2);
}

#[test]
fn dates() {
    let now = days_from_civil(2026, 12, 29) * 86_400 + 12 * 3600;
    assert_eq!(days_to("2026-12-31", now), Some(2));
    assert_eq!(days_to("2026-12-29", now), Some(0));
    assert_eq!(short_date("2026-12-03"), "03 Dec");
    assert_eq!(qty(1_234_567.0), "12.35L");
}

#[test]
fn columns_degrade() {
    let (c, _) = plan_cols(78, false);
    assert!(c.contains(&Col::Oi) && c.contains(&Col::Ltp));
    let (c, b) = plan_cols(158, true);
    assert_eq!(c.len(), 8);
    assert!(b >= 8);
    let (c, _) = plan_cols(30, true);
    assert!(c.contains(&Col::Oi) && c.contains(&Col::Ltp));
}

#[test]
fn snapshots() {
    let mut cx = test_cx();
    for (w, h) in [(160u16, 45u16), (120, 32), (80, 24)] {
        let mut v = ready_view(&mut cx);
        let s = draw(&mut v, &cx, w, h);
        assert!(s.contains("PCR"), "{s}");
        assert!(s.contains("Max pain"), "{s}");
        assert!(s.contains("STRIKE"), "{s}");
        assert!(s.contains("spot 24,020.35"), "{s}");
        assert!(s.contains("24,000"), "{s}");
        assert!(s.contains("LTP") && s.contains("OI"), "{s}");
        assert!(s.contains("ATM 24,000"), "{s}");
    }
    let mut v = ready_view(&mut cx);
    v.greeks = true;
    let s = draw(&mut v, &cx, 160, 45);
    assert!(s.contains("Delta") && s.contains("IV"), "{s}");
    let s = draw(&mut v, &cx, 80, 24);
    assert!(s.contains("LTP"), "{s}");
}

#[test]
fn selection_and_keys() {
    let mut cx = test_cx();
    let mut v = ready_view(&mut cx);
    draw(&mut v, &cx, 120, 32);
    let before = v.selected().map(|i| i.trading_symbol);
    assert_eq!(before.as_deref(), Some("NIFTY26DEC24000CE"));
    let k = |c| KeyEvent::new(c, KeyModifiers::NONE);
    assert!(v.on_key(k(KeyCode::Right), &mut cx));
    assert_eq!(v.selected().map(|i| i.option_type.unwrap_or_default()).as_deref(), Some("PE"));
    assert!(v.on_key(k(KeyCode::Down), &mut cx));
    draw(&mut v, &cx, 120, 32);
    assert_eq!(v.selected().and_then(|i| i.strike), Some(24_050.0));
    assert!(v.on_key(k(KeyCode::Char(']')), &mut cx));
    assert_eq!(v.exp, 1);
    draw(&mut v, &cx, 80, 24);
    assert!(v.selected().is_none());
    assert!(v.on_key(k(KeyCode::Char('u')), &mut cx));
    assert!(v.captures_input());
    let s = draw(&mut v, &cx, 80, 24);
    assert!(s.contains("Underlying"), "{s}");
    v.on_key(k(KeyCode::Esc), &mut cx);
    assert!(!v.captures_input());
    for (w, h) in [(20u16, 4u16), (40, 8), (250, 70), (80, 10)] {
        let mut v = ready_view(&mut cx);
        draw(&mut v, &cx, w, h);
    }
}

#[test]
fn states() {
    let cx = test_cx();
    let mut v = ChainView::new();
    assert!(draw(&mut v, &cx, 80, 24).contains("option chain"));
    v.state = State::Error("No options listed for X".into());
    assert!(draw(&mut v, &cx, 80, 24).contains("No options listed"));
}

fn k(c: KeyCode) -> KeyEvent {
    KeyEvent::new(c, KeyModifiers::NONE)
}

fn click(col: u16, row: u16) -> MouseEvent {
    MouseEvent { kind: MouseEventKind::Down(MouseButton::Left), column: col, row, modifiers: KeyModifiers::NONE }
}

#[test]
fn oi_reads_in_lakh_and_crore() {
    assert_eq!(oi_compact(26_390.0), "26,390");
    assert_eq!(oi_compact(99_999.0), "99,999");
    assert_eq!(oi_compact(1_158_000.0), "11.58L");
    assert_eq!(oi_compact(16_500_000.0), "1.65Cr");
}

#[test]
fn columns_for_a_chain_at_55_percent() {
    let (c, _) = plan_cols(86, false);
    assert_eq!(c, vec![Col::Oi, Col::OiChg, Col::Ltp, Col::Chg]);
    let (c, _) = plan_cols(86, true);
    assert_eq!(c, vec![Col::Oi, Col::Delta, Col::Iv, Col::Ltp, Col::Chg]);
    let (c, _) = plan_cols(70, true);
    assert!(c.contains(&Col::Chg) && c.contains(&Col::Ltp) && c.contains(&Col::Oi));
}

#[test]
fn board_layout_160x45() {
    let mut cx = test_cx();
    let mut v = ready_view(&mut cx);
    let s = draw(&mut v, &cx, 160, 45);
    for needle in ["Nifty 50 option chain", "Underlying", "Leg chart", "STRIKE", "spot 24,020.35", "ATM 24,000", "Expiry 03 Dec", "PCR", "Chg%"] {
        assert!(s.contains(needle), "missing {needle}\n{s}");
    }
    let [chain, under, leg] = v.rects;
    assert_eq!(chain.x, 0);
    assert!((86..=90).contains(&chain.width), "chain is about 55%: {}", chain.width);
    assert_eq!((under.x, leg.x), (chain.width, chain.width));
    assert_eq!(under.width, 160 - chain.width);
    assert_eq!((under.y, under.y + under.height, leg.height + leg.y), (0, leg.y, 45));
    assert!(v.show_charts);
    if let Ok(path) = std::env::var("PF_SNAP_OUT") {
        std::fs::write(path, &s).unwrap();
    }
}

#[test]
fn board_layout_100x30_collapses() {
    let mut cx = test_cx();
    let mut v = ready_view(&mut cx);
    let s = draw(&mut v, &cx, 100, 30);
    assert!(!s.contains("Leg chart") && !s.contains("Underlying"), "{s}");
    assert!(s.contains("STRIKE") && s.contains("ATM 24,000") && s.contains("Nifty 50 option chain"), "{s}");
    assert_eq!(v.rects, [Rect::new(0, 0, 100, 30), Rect::ZERO, Rect::ZERO]);
    // Tab has nothing to go to.
    assert!(!v.on_key(k(KeyCode::Tab), &mut cx));
    // `C` brings the charts back at 100 columns, and hides them again.
    assert!(v.on_key(k(KeyCode::Char('C')), &mut cx));
    let s = draw(&mut v, &cx, 100, 30);
    assert!(s.contains("Leg chart") && s.contains("Underlying"), "{s}");
    assert!(v.on_key(k(KeyCode::Tab), &mut cx));
    assert!(v.on_key(k(KeyCode::Char('C')), &mut cx));
    let s = draw(&mut v, &cx, 100, 30);
    assert!(!s.contains("Leg chart"), "{s}");
    assert!(v.board.is_focused(PANE_CHAIN), "focus returns to the chain when the charts hide");
    // `C` can force the charts off on a wide terminal too.
    let mut v = ready_view(&mut cx);
    draw(&mut v, &cx, 160, 45);
    assert!(v.on_key(k(KeyCode::Char('C')), &mut cx));
    assert!(!draw(&mut v, &cx, 160, 45).contains("Leg chart"));
}

#[test]
fn small_terminals_do_not_panic() {
    let mut cx = test_cx();
    for (w, h) in [(60u16, 14u16), (70, 20), (80, 24), (120, 20), (130, 9), (200, 60)] {
        let mut v = ready_view(&mut cx);
        v.charts_override = Some(true);
        draw(&mut v, &cx, w, h);
        v.board.zoom = true;
        v.board.focus = PANE_LEG;
        draw(&mut v, &cx, w, h);
    }
}

#[test]
fn leg_chart_follows_cursor_with_debounce() {
    let mut cx = test_cx();
    let mut v = ready_view(&mut cx);
    draw(&mut v, &cx, 160, 45);
    let t0 = Instant::now();
    // The first leg shown loads at once: strike 24,000 call.
    v.sync_leg(t0, false, &mut cx);
    assert_eq!(v.leg_req, Some((instruments::NFO, 1014)));
    // Two quick moves: nothing loads before the debounce, and the first stop is never loaded.
    assert!(v.on_key(k(KeyCode::Down), &mut cx));
    assert!(v.on_key(k(KeyCode::Down), &mut cx));
    assert_eq!(v.leg_req, Some((instruments::NFO, 1014)), "still the old contract");
    assert_eq!(v.leg_pending.as_ref().map(|p| p.0.token), Some(1016));
    v.sync_leg(Instant::now() + Duration::from_millis(100), false, &mut cx);
    assert_eq!(v.leg_req, Some((instruments::NFO, 1014)), "inside the debounce");
    v.sync_leg(Instant::now() + Duration::from_secs(1), false, &mut cx);
    assert_eq!(v.leg_req, Some((instruments::NFO, 1016)));
    assert!(v.leg_pending.is_none());
    // The side follows too: `p` swaps to the put of the same strike.
    assert!(v.on_key(k(KeyCode::Char('p')), &mut cx));
    v.sync_leg(Instant::now() + Duration::from_secs(1), false, &mut cx);
    assert_eq!(v.leg_req, Some((instruments::NFO, 2016)));
    assert!(v.on_key(k(KeyCode::Left), &mut cx));
    v.sync_leg(Instant::now() + Duration::from_secs(2), false, &mut cx);
    assert_eq!(v.leg_req, Some((instruments::NFO, 1016)));
    // Coming back inside the debounce to the loaded contract cancels the pending change.
    v.on_key(k(KeyCode::Down), &mut cx);
    assert!(v.leg_pending.is_some());
    v.on_key(k(KeyCode::Up), &mut cx);
    assert!(v.leg_pending.is_none());
}

#[test]
fn leg_chart_waits_while_charts_are_hidden() {
    let mut cx = test_cx();
    let mut v = ready_view(&mut cx);
    draw(&mut v, &cx, 100, 30);
    v.sync_leg(Instant::now(), true, &mut cx);
    v.sync_under(&mut cx);
    assert!(v.leg_req.is_none() && v.under_req.is_none());
    // Turning the charts on loads both.
    v.on_key(k(KeyCode::Char('C')), &mut cx);
    assert_eq!(v.under_req, Some((instruments::NSE, 26000)));
    assert_eq!(v.leg_req, Some((instruments::NFO, 1014)));
}

#[test]
fn chain_job_points_both_charts() {
    let mut cx = test_cx();
    let mut v = ChainView::new();
    draw(&mut v, &cx, 160, 45);
    v.seq = 1;
    v.state = State::Loading;
    let done = JobDone { owner: "chain", tag: "load:1".into(), result: Ok(Box::new(fixture())) };
    v.on_job(done, &mut cx);
    assert!(matches!(v.state, State::Ready));
    assert_eq!(v.under_req, Some((instruments::NSE, 26000)));
    assert_eq!(v.leg_req.map(|x| x.0), Some(instruments::NFO));
    // A stale chain job is dropped.
    let stale = JobDone { owner: "chain", tag: "load:0".into(), result: Err(Error::not_found("old")) };
    v.on_job(stale, &mut cx);
    assert!(matches!(v.state, State::Ready));
}

#[test]
fn jobs_go_to_the_right_pane() {
    let mut cx = test_cx();
    let mut v = ready_view(&mut cx);
    v.seq = 1;
    draw(&mut v, &cx, 160, 45);
    v.sync_under(&mut cx);
    v.sync_leg(Instant::now(), true, &mut cx);
    // Chart panes number their loads from 1; each answer reaches only its own pane.
    let fail = |tag: &str, msg: &str| JobDone { owner: "chain", tag: tag.into(), result: Err(Error::not_found(msg.to_string())) };
    v.on_job(fail("under|load:1", "underlying history failed"), &mut cx);
    v.on_job(fail("leg|load:1", "contract history failed"), &mut cx);
    assert!(matches!(v.state, State::Ready), "chart jobs are not chain jobs");
    let s = draw(&mut v, &cx, 160, 45);
    let [_, under, leg] = v.rects;
    let line_in =
        |r: Rect, needle: &str| s.lines().skip(r.y as usize).take(r.height as usize).any(|l| l.chars().skip(r.x as usize).collect::<String>().contains(needle));
    assert!(line_in(under, "underlying history failed") && !line_in(leg, "underlying history failed"), "{s}");
    assert!(line_in(leg, "contract history failed") && !line_in(under, "contract history failed"), "{s}");
    // A chain job with a chart-like number still reaches the chain.
    v.on_job(fail("load:1", "chain failed"), &mut cx);
    assert!(matches!(v.state, State::Error(_)));
    // A job for another owner prefix is nobody's.
    assert!(!v.under.owns(&JobDone { owner: "market", tag: "under|load:1".into(), result: Err(Error::not_found("x")) }));
}

#[test]
fn focus_keys_and_hints() {
    let mut cx = test_cx();
    let mut v = ready_view(&mut cx);
    draw(&mut v, &cx, 160, 45);
    assert!(v.board.is_focused(PANE_CHAIN));
    let h = v.hints();
    assert!(h.iter().any(|x| x.1 == "greeks") && !h.iter().any(|x| x.1 == "interval") && h.iter().any(|x| x.0 == "z") && h.iter().any(|x| x.0 == "Tab"));
    // Chart keys do nothing on the chain: `i` is no interval change.
    let iv = v.under.interval();
    assert!(!v.on_key(k(KeyCode::Char('i')), &mut cx));
    assert_eq!(v.under.interval(), iv);
    // Tab: underlying chart. Its keys work there and the chain keys stay put.
    assert!(v.on_key(k(KeyCode::Tab), &mut cx));
    assert!(v.board.is_focused(PANE_UNDER));
    let h = v.hints();
    assert!(h.iter().any(|x| x.1 == "interval") && !h.iter().any(|x| x.1 == "greeks"));
    let row = v.row;
    assert!(v.on_key(k(KeyCode::Char('i')), &mut cx));
    assert_ne!(v.under.interval(), iv);
    v.on_key(k(KeyCode::Char('j')), &mut cx);
    assert_eq!(v.row, row, "chain keys do not move the cursor from a chart");
    let leg_iv = v.leg.interval();
    // Next: the leg chart, and its interval is its own.
    assert!(v.on_key(k(KeyCode::Tab), &mut cx));
    assert!(v.board.is_focused(PANE_LEG));
    assert_eq!(v.leg.interval(), leg_iv);
    // Workspace keys still reach the chain from a chart.
    assert!(v.on_key(k(KeyCode::Char('u')), &mut cx) && v.captures_input());
    v.on_key(k(KeyCode::Esc), &mut cx);
    assert!(v.on_key(k(KeyCode::Tab), &mut cx));
    assert!(v.board.is_focused(PANE_CHAIN));
    assert!(v.on_key(k(KeyCode::BackTab), &mut cx));
    assert!(v.board.is_focused(PANE_LEG));
    // z zooms the focused chart; Esc undoes it.
    assert!(v.on_key(k(KeyCode::Char('z')), &mut cx));
    let s = draw(&mut v, &cx, 160, 45);
    assert!(s.contains("Leg chart") && !s.contains("STRIKE") && !s.contains("Underlying"), "{s}");
    assert_eq!(v.rects[PANE_LEG], Rect::new(0, 0, 160, 45));
    assert!(v.on_key(k(KeyCode::Esc), &mut cx));
    assert!(draw(&mut v, &cx, 160, 45).contains("STRIKE"));
    // = starts divider mode and swallows keys.
    assert!(v.on_key(k(KeyCode::Char('=')), &mut cx) && v.board.dividers);
    assert!(v.on_key(k(KeyCode::Char('j')), &mut cx));
    assert!(v.on_key(k(KeyCode::Esc), &mut cx) && !v.board.dividers);
}

#[test]
fn clicks_focus_and_dividers_drag() {
    let mut cx = test_cx();
    let mut v = ready_view(&mut cx);
    draw(&mut v, &cx, 160, 45);
    let area = Rect::new(0, 0, 160, 45);
    let [chain, under, leg] = v.rects;
    v.on_mouse(click(under.x + 5, under.y + 5), area, &mut cx);
    assert!(v.board.is_focused(PANE_UNDER));
    v.on_mouse(click(leg.x + 5, leg.y + 5), area, &mut cx);
    assert!(v.board.is_focused(PANE_LEG));
    // A click on a strike row focuses the chain and moves the cursor.
    let (y, i) = v.hit_rows[3];
    v.on_mouse(click(chain.x + 6, y), area, &mut cx);
    assert!(v.board.is_focused(PANE_CHAIN) && v.row == i && v.side == Side::Call);
    // Drag the vertical divider left.
    let before = v.board.splits[0].pct;
    let x = chain.x + chain.width - 1;
    let ev = |kind, column| MouseEvent { kind, column, row: 10, modifiers: KeyModifiers::NONE };
    assert!(v.on_mouse(ev(MouseEventKind::Down(MouseButton::Left), x), area, &mut cx));
    assert!(v.on_mouse(ev(MouseEventKind::Drag(MouseButton::Left), 64), area, &mut cx));
    // (No release: it would save the size for every test that follows.)
    assert!(v.board.splits[0].pct < before);
    // Wheel over the chain still scrolls it.
    let top = v.top;
    let wheel = MouseEvent { kind: MouseEventKind::ScrollDown, column: 10, row: 20, modifiers: KeyModifiers::NONE };
    assert!(v.on_mouse(wheel, area, &mut cx));
    assert!(v.top > top || v.rows().len() <= v.rows_visible);
}

#[test]
fn ticks_reach_both_charts() {
    let mut cx = test_cx();
    let mut v = ready_view(&mut cx);
    draw(&mut v, &cx, 160, 45);
    // Not loaded yet, so a tick changes nothing, but it must not panic and must close an open debounce.
    v.on_tick(instruments::NSE, 26000, &mut cx);
    v.on_key(k(KeyCode::Down), &mut cx);
    v.on_tick(instruments::NFO, 1015, &mut cx);
    v.on_second(&mut cx);
}
