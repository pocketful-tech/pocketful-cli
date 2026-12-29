use super::*;
use crate::ipo::parse;
use crate::tui::widgets::{snapshot, test_cx};
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

const SAMPLE: &str = include_str!("../../ipo_sample.json");

fn key(c: KeyCode) -> KeyEvent {
    KeyEvent::new(c, KeyModifiers::NONE)
}

fn loaded() -> (IpoView, Cx) {
    let mut cx = test_cx();
    cx.account = Some(crate::tui::core::Account { client_id: "AB1234".into(), name: "Test User".into(), profile: "default".into(), read_only: true });
    let v: serde_json::Value = serde_json::from_str(SAMPLE).expect("sample");
    let mut view = IpoView::new();
    view.apply_loaded(parse(&v["ipos"], &v["orders"], crate::util::days_from_civil(2026, 12, 29)));
    (view, cx)
}

fn shot(view: &mut IpoView, cx: &Cx, w: u16, h: u16) -> String {
    snapshot(w, h, |f| view.render(f, Rect::new(0, 0, w, h), cx))
}

#[test]
fn list_and_applications_at_160x45() {
    let (mut v, cx) = loaded();
    let s = shot(&mut v, &cx, 160, 45);
    for want in [
        "IPO ",
        "IPO applications",
        "INSTRUMENT",
        "CONCEPTIA SME",
        "Conceptia Technologies Limited",
        "28-30 Dec",
        "77-81",
        "2,59,200",
        "1600",
        "open",
        "upcoming",
        "closed",
        "listed",
        "TBA",
        "SAMPLEAPP",
        "amo placed",
        "14,877",
        "All 7",
    ] {
        assert!(s.contains(want), "missing {want:?}\n{s}");
    }
    assert!(s.lines().all(|l| l.chars().count() <= 160));
    // Open first, then upcoming, then closed, then listed.
    let at = |w: &str| s.find(w).unwrap_or(usize::MAX);
    assert!(at("CONCEPTIA") < at("SAMPLEUP") && at("SAMPLEUP") < at("SAMPLECLOSED") && at("SAMPLECLOSED") < at("SUPREET"), "{s}");
    std::fs::write(std::env::temp_dir().join("ipo-160x45.txt"), &s).ok();
}

#[test]
fn small_terminal_degrades() {
    let (mut v, cx) = loaded();
    for (w, h) in [(100u16, 30u16), (80, 24), (60, 16), (40, 10), (20, 6)] {
        let s = shot(&mut v, &cx, w, h);
        assert!(s.lines().all(|l| l.chars().count() <= w as usize), "{w}x{h}\n{s}");
        if w >= 80 {
            assert!(s.contains("CONCEPTIA") && s.contains("STATUS"), "{w}x{h}\n{s}");
        }
    }
    let s = shot(&mut v, &cx, 100, 30);
    assert!(s.contains("IPO applications") && s.contains("SAMPLEAPP"), "{s}");
}

#[test]
fn sections_filter_the_list() {
    let (mut v, cx) = loaded();
    v.on_key_for_test(key(KeyCode::Char(']')));
    assert_eq!(v.section, Section::Open);
    let s = shot(&mut v, &cx, 160, 45);
    assert!(s.contains("OSWALCABLE") && !s.contains("SUPREET") && !s.contains("SAMPLEUP"), "{s}");
    v.on_key_for_test(key(KeyCode::Char(']')));
    assert_eq!(v.section, Section::Upcoming);
    v.on_key_for_test(key(KeyCode::Char('[')));
    v.on_key_for_test(key(KeyCode::Char('[')));
    assert_eq!(v.section, Section::All);
    v.on_key_for_test(key(KeyCode::Char('[')));
    assert_eq!(v.section, Section::Listed, "wraps");
    let s = shot(&mut v, &cx, 160, 45);
    assert!(s.contains("SUPREET") && !s.contains("CONCEPTIA"), "{s}");
}

#[test]
fn selection_and_focus_keys() {
    let (mut v, mut cx) = loaded();
    let _ = shot(&mut v, &cx, 160, 45);
    assert_eq!(v.current_ipo().map(|i| i.symbol.as_str()), Some("CONCEPTIA"));
    assert!(v.on_key(key(KeyCode::Char('j')), &mut cx));
    assert_eq!(v.current_ipo().map(|i| i.symbol.as_str()), Some("OSWALCABLE"));
    assert!(v.on_key(key(KeyCode::Char('G')), &mut cx));
    assert_eq!(v.sel, v.visible().len() - 1);
    assert!(v.on_key(key(KeyCode::Char('g')), &mut cx));
    assert_eq!(v.sel, 0);
    // Tab moves to the applications pane, whose hints differ.
    assert!(v.hints().iter().any(|h| h.0 == "[ ]"));
    assert!(v.on_key(key(KeyCode::Tab), &mut cx));
    assert_eq!(v.pane(), Pane::Apps);
    assert!(!v.hints().iter().any(|h| h.0 == "[ ]"));
    assert!(v.hints().iter().any(|h| h.0 == "z") && v.hints().iter().any(|h| h.0 == "="));
    assert!(v.on_key(key(KeyCode::BackTab), &mut cx));
    assert_eq!(v.pane(), Pane::List);
    // z zooms the focused pane.
    assert!(v.on_key(key(KeyCode::Char('z')), &mut cx));
    let s = shot(&mut v, &cx, 160, 45);
    assert!(!s.contains("IPO applications"), "{s}");
    assert!(v.on_key(key(KeyCode::Esc), &mut cx));
    // `=` enters divider mode and swallows keys; Esc leaves.
    assert!(v.on_key(key(KeyCode::Char('=')), &mut cx));
    assert!(v.on_key(key(KeyCode::Char('j')), &mut cx));
    assert!(v.board.dividers);
    assert!(v.on_key(key(KeyCode::Esc), &mut cx));
    assert!(!v.board.dividers);
    // Unknown keys fall through to the shell.
    assert!(!v.on_key(key(KeyCode::Char('x')), &mut cx));
}

#[test]
fn enter_opens_a_modal_for_each_pane() {
    let (mut v, mut cx) = loaded();
    let _ = shot(&mut v, &cx, 160, 45);
    v.on_key(key(KeyCode::Enter), &mut cx);
    let mut m = cx.req_modal.take().expect("ipo detail");
    let s = snapshot(120, 40, |f| m.render(f, Rect::new(0, 0, 120, 40), &cx));
    for want in [
        "Conceptia Technologies Limited",
        "SME",
        "Price band",
        "77 to 81",
        "Lot size",
        "1,600 shares",
        "Minimum amount",
        "2,59,200",
        "Listing",
        "4 Jan 2027",
        "Issue size",
        "Registrar",
    ] {
        assert!(s.contains(want), "missing {want:?}\n{s}");
    }
    v.on_key(key(KeyCode::Tab), &mut cx);
    v.on_key(key(KeyCode::Enter), &mut cx);
    let mut m = cx.req_modal.take().expect("application detail");
    let s = snapshot(120, 40, |f| m.render(f, Rect::new(0, 0, 120, 40), &cx));
    for want in ["application", "SAMPLEAPP", "Quantity", "87", "14,877", "cut-off", "amo placed"] {
        assert!(s.contains(want), "missing {want:?}\n{s}");
    }
    // Esc closes; `o` without a link only says so.
    m.on_key(key(KeyCode::Char('o')), &mut cx);
    assert!(cx.toasts.iter().any(|t| t.text.contains("No link")));
    m.on_key(key(KeyCode::Esc), &mut cx);
    assert!(cx.req_close_modal);
}

#[test]
fn signed_out_and_loading_and_empty() {
    let mut cx = test_cx();
    let mut v = IpoView::new();
    let s = shot(&mut v, &cx, 120, 30);
    assert!(s.contains("Sign in to see IPOs"), "{s}");
    cx.account = Some(crate::tui::core::Account::default());
    let s = shot(&mut v, &cx, 120, 30);
    assert!(s.contains("Loading IPOs"), "{s}");
    v.apply_loaded(IpoData::default());
    let s = shot(&mut v, &cx, 120, 30);
    assert!(s.contains("No all IPOs") || s.contains("No IPO"), "{s}");
    assert!(s.contains("No IPO applications"), "{s}");
    // A signed-out error from a job shows the prompt even when an account exists.
    let mut v = IpoView::new();
    v.fail(&Error::Session { expired: true, profile: "default".into() }, &mut cx);
    let s = shot(&mut v, &cx, 120, 30);
    assert!(s.contains("Sign in to see IPOs"), "{s}");
}

#[test]
fn applications_error_keeps_the_list() {
    let (mut v, cx) = loaded();
    v.data.as_mut().expect("data").apps_err = Some("boom".into());
    let s = shot(&mut v, &cx, 120, 30);
    assert!(s.contains("CONCEPTIA") && s.contains("Could not read applications: boom"), "{s}");
}

#[test]
fn click_selects_and_switches_section() {
    let (mut v, mut cx) = loaded();
    let _ = shot(&mut v, &cx, 160, 45);
    let chip = v.chips.iter().find(|c| c.1 == Section::Listed).map(|c| c.0).expect("chip");
    let ev = |col, row| MouseEvent { kind: MouseEventKind::Down(MouseButton::Left), column: col, row, modifiers: KeyModifiers::NONE };
    assert!(v.on_mouse(ev(chip.x + 1, chip.y), Rect::ZERO, &mut cx));
    assert_eq!(v.section, Section::Listed);
    let _ = shot(&mut v, &cx, 160, 45);
    let b = v.list_body;
    assert!(v.on_mouse(ev(b.x + 2, b.y + 1), Rect::ZERO, &mut cx));
    assert_eq!(v.sel, 1);
    assert!(cx.req_modal.is_none(), "first click only selects");
    assert!(v.on_mouse(ev(b.x + 2, b.y + 1), Rect::ZERO, &mut cx));
    assert!(cx.req_modal.is_some(), "second click opens the detail");
    // Clicking the lower pane focuses it.
    let a = v.app_body;
    assert!(v.on_mouse(ev(a.x + 2, a.y), Rect::ZERO, &mut cx));
    assert_eq!(v.pane(), Pane::Apps);
}

#[test]
fn reload_keeps_the_selected_issue() {
    let (mut v, cx) = loaded();
    let _ = shot(&mut v, &cx, 160, 45);
    v.sel = 3;
    let sym = v.current_ipo().map(|i| i.symbol.clone());
    let d = v.data.clone().expect("data");
    v.apply_loaded(d);
    assert_eq!(v.current_ipo().map(|i| i.symbol.clone()), sym);
}

#[test]
fn columns_drop_by_priority() {
    assert!(render::fit::<u8>(vec![], 10).is_empty());
    let names = |w: u16| render_cols(w);
    assert!(names(160).len() > names(80).len());
    assert!(names(40).iter().all(|t| *t == "INSTRUMENT" || *t == "STATUS" || *t == "NAME" || *t == "DATES" || *t == "PRICE" || *t == "MIN AMT"));
    assert!(names(30).contains(&"INSTRUMENT") && names(30).contains(&"STATUS"));
}

fn render_cols(w: u16) -> Vec<&'static str> {
    render::list_titles(w)
}
