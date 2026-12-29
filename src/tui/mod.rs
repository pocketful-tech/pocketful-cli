//! `pf tui` (and bare `pf` on a terminal): the full-screen trading terminal.
//!
//! Layout: header (brand, workspace tabs, feed state, account, IST clock) / workspace / footer (key hints, toasts).
//! The shell routes input: modal first; then a view that captures text input; then global keys; then the view;
//! then fallbacks that act on the view's selected instrument (b buy, s sell, c chart, o option chain).

pub mod chain;
pub mod chart;
pub mod core;
pub mod login;
pub mod market;
pub mod orders;
pub mod palette;
pub mod portfolio;
pub mod theme;
pub mod ticket;
pub mod widgets;

use crate::cli::GlobalArgs;
use crate::error::Result;
use crate::feed::FeedMode;
use crate::util;
use core::{Account, Bus, Cx, FeedCtl, FeedState, Jobs, Level, Modal, View, Ws};
use ratatui::crossterm::event::{self, DisableMouseCapture, EnableMouseCapture, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseEvent};
use ratatui::crossterm::execute;
use ratatui::layout::{Alignment, Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Clear, Paragraph};
use ratatui::{DefaultTerminal, Frame};
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};
use theme::Theme;

const SHELL: &str = "shell";

/// Global shortcuts shown in help and the footer.
pub const GLOBAL_KEYS: &[(&str, &str)] =
    &[("1-5", "workspaces"), ("Ctrl-K /", "search"), ("b / s", "buy / sell"), ("c / o", "chart / chain"), ("t", "theme"), ("?", "help"), ("q", "quit")];

struct SessionInfo {
    account: Account,
    token: String,
    client_id: String,
    feed_host: String,
}

struct Shell {
    views: Vec<Box<dyn View>>,
    shown: Vec<bool>,
    active: Ws,
    modal: Option<Box<dyn Modal>>,
    cx: Cx,
    bus_tx: Sender<Bus>,
    bus_rx: Receiver<Bus>,
    body: Rect,
    last_second: Instant,
    session_checked: bool,
}

pub fn run(g: GlobalArgs) -> Result<()> {
    // POCKETFUL_THEME wins, then --no-color / NO_COLOR (accessibility beats a saved preference), then the saved theme.
    let no_color = g.no_color || std::env::var_os("NO_COLOR").is_some_and(|v| !v.is_empty());
    let theme = std::env::var("POCKETFUL_THEME")
        .ok()
        .and_then(|n| Theme::by_name(&n))
        .unwrap_or_else(|| if no_color { Theme::mono() } else { palette::saved_theme().unwrap_or_default() });
    let (bus_tx, bus_rx) = mpsc::channel::<Bus>();
    let jobs = Jobs::start(&g, 4, bus_tx.clone());
    let cx = Cx {
        theme,
        jobs,
        feed: FeedCtl::off(),
        feed_state: FeedState::Off,
        ticks: Default::default(),
        last_tick: None,
        account: None,
        read_only: false,
        g,
        toasts: vec![],
        frame: 0,
        req_modal: None,
        req_close_modal: false,
        req_goto: None,
        req_quit: false,
        req_session: false,
        req_theme: None,
    };
    let views: Vec<Box<dyn View>> = vec![
        Box::new(market::MarketView::new()),
        Box::new(chart::ChartView::new()),
        Box::new(chain::ChainView::new()),
        Box::new(portfolio::PortfolioView::new()),
        Box::new(orders::OrdersView::new()),
    ];
    let n = views.len();
    let mut shell = Shell {
        views,
        shown: vec![false; n],
        active: Ws::Market,
        modal: None,
        cx,
        bus_tx,
        bus_rx,
        body: Rect::default(),
        last_second: Instant::now(),
        session_checked: false,
    };

    let mut term = ratatui::init();
    let _ = execute!(std::io::stdout(), EnableMouseCapture);
    let r = shell.main_loop(&mut term);
    let _ = execute!(std::io::stdout(), DisableMouseCapture);
    ratatui::restore();
    r
}

impl Shell {
    fn main_loop(&mut self, term: &mut DefaultTerminal) -> Result<()> {
        self.check_session();
        let mut dirty = true;
        let mut last_draw = Instant::now();
        loop {
            // Drain the bus (bounded so a tick flood can't starve input).
            for _ in 0..2000 {
                match self.bus_rx.try_recv() {
                    Ok(m) => {
                        self.on_bus(m);
                        dirty = true;
                    }
                    Err(_) => break,
                }
            }
            if self.last_second.elapsed() >= Duration::from_secs(1) {
                self.last_second = Instant::now();
                for v in self.views.iter_mut() {
                    v.on_second(&mut self.cx);
                }
                self.apply();
                self.expire_toasts();
                dirty = true;
            }
            if dirty || last_draw.elapsed() >= Duration::from_millis(120) {
                self.cx.frame = self.cx.frame.wrapping_add(1);
                term.draw(|f| self.draw(f)).map_err(|e| crate::error::Error::other("Terminal", e.to_string()))?;
                last_draw = Instant::now();
                dirty = false;
            }
            if self.cx.req_quit {
                return Ok(());
            }
            if event::poll(Duration::from_millis(30)).unwrap_or(false) {
                match event::read() {
                    Ok(Event::Key(k)) if k.kind != KeyEventKind::Release => self.on_key(k),
                    Ok(Event::Mouse(m)) => self.on_mouse(m),
                    Ok(Event::Resize(..)) => {}
                    _ => continue,
                }
                self.apply();
                dirty = true;
            }
        }
    }

    fn view(&mut self) -> &mut Box<dyn View> {
        let i = self.active.index();
        &mut self.views[i]
    }

    /* ------------------------------------------------------------ session */

    fn check_session(&mut self) {
        self.session_checked = false;
        self.cx.jobs.reset_sessions();
        self.cx.jobs.spawn(SHELL, "session", |app| {
            let client_id = app.session()?;
            let token = app.token().unwrap_or_default();
            let p = app.cfg.profiles.get(&app.profile).cloned().unwrap_or_default();
            Ok(SessionInfo {
                account: Account { client_id: client_id.clone(), name: p.name.unwrap_or_default(), profile: app.profile.clone(), read_only: app.read_only() },
                token,
                client_id,
                feed_host: app.feed_host(),
            })
        });
    }

    fn on_bus(&mut self, m: Bus) {
        match m {
            Bus::Job(done) if done.owner == SHELL => {
                if done.tag == "session" {
                    self.session_checked = true;
                    match done.take::<SessionInfo>() {
                        Ok(s) => {
                            self.cx.read_only = s.account.read_only;
                            self.cx.account = Some(s.account);
                            self.cx.feed = FeedCtl::start(&s.feed_host, &s.client_id, &s.token, self.bus_tx.clone());
                            for v in self.views.iter_mut() {
                                v.on_session(&mut self.cx);
                            }
                            let i = self.active.index();
                            if !self.shown[i] {
                                self.shown[i] = true;
                                self.views[i].on_show(&mut self.cx);
                            }
                        }
                        Err(_) => {
                            self.cx.account = None;
                            self.cx.feed = FeedCtl::off();
                            self.cx.feed_state = FeedState::Off;
                            login::open_login(&mut self.cx);
                        }
                    }
                }
            }
            Bus::Job(done) => {
                if self.modal.as_ref().map(|m| m.id() == done.owner).unwrap_or(false) {
                    if let Some(m) = self.modal.as_mut() {
                        m.on_job(done, &mut self.cx);
                    }
                } else if let Some(v) = self.views.iter_mut().find(|v| v.id() == done.owner) {
                    v.on_job(done, &mut self.cx);
                }
            }
            Bus::Tick(t) => {
                let key = (t.exchange, t.token);
                self.cx.last_tick = Some(std::time::Instant::now());
                core::merge_tick(self.cx.ticks.entry(key).or_insert_with(|| (*t).clone()), &t);
                for v in self.views.iter_mut() {
                    v.on_tick(key.0, key.1, &mut self.cx);
                }
                if let Some(m) = self.modal.as_mut() {
                    m.on_tick(key.0, key.1, &mut self.cx);
                }
            }
            Bus::User(kind, payload) => {
                for v in self.views.iter_mut() {
                    v.on_user(kind, &payload, &mut self.cx);
                }
                if let Some(m) = self.modal.as_mut() {
                    m.on_user(kind, &payload, &mut self.cx);
                }
            }
            Bus::FeedState(s) => {
                if s == FeedState::Live && self.cx.feed_state != FeedState::Live {
                    // Count idle time from the moment the feed connects.
                    self.cx.last_tick = Some(std::time::Instant::now());
                }
                self.cx.feed_state = s;
            }
        }
        self.apply();
    }

    /* ------------------------------------------------------------ input */

    fn on_key(&mut self, k: KeyEvent) {
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        if ctrl && matches!(k.code, KeyCode::Char('c')) {
            self.cx.quit();
            return;
        }
        if let Some(m) = self.modal.as_mut() {
            m.on_key(k, &mut self.cx);
            return;
        }
        if self.view().captures_input() {
            let mut used = false;
            let i = self.active.index();
            if self.views[i].on_key(k, &mut self.cx) {
                used = true;
            }
            if used || !matches!(k.code, KeyCode::Esc) {
                return;
            }
        }
        // Global keys.
        match k.code {
            KeyCode::Char(c @ '1'..='5') if !ctrl => {
                self.switch(Ws::ALL[(c as u8 - b'1') as usize]);
                return;
            }
            KeyCode::Char('k') if ctrl => {
                palette::open_palette(&mut self.cx);
                return;
            }
            KeyCode::Char('/') => {
                palette::open_palette(&mut self.cx);
                return;
            }
            KeyCode::Char('?') => {
                let hints = self.view().hints();
                palette::open_help(&mut self.cx, hints);
                return;
            }
            KeyCode::Char('t' | 'T') if !ctrl => {
                palette::open_themes(&mut self.cx);
                return;
            }
            KeyCode::Char('q') => {
                self.cx.quit();
                return;
            }
            _ => {}
        }
        let i = self.active.index();
        if self.views[i].on_key(k, &mut self.cx) {
            return;
        }
        // Fallbacks on the selected instrument.
        let sel = self.views[i].selected();
        match (k.code, sel) {
            (KeyCode::Char('b'), Some(inst)) => self.cx.ticket(inst, 1),
            (KeyCode::Char('s'), Some(inst)) => self.cx.ticket(inst, -1),
            (KeyCode::Char('c'), Some(inst)) => self.cx.goto(Ws::Chart, Some(inst)),
            (KeyCode::Char('o'), Some(inst)) => self.cx.goto(Ws::Chain, Some(inst)),
            (KeyCode::Tab, _) => self.switch(Ws::ALL[(self.active.index() + 1) % Ws::ALL.len()]),
            (KeyCode::BackTab, _) => self.switch(Ws::ALL[(self.active.index() + Ws::ALL.len() - 1) % Ws::ALL.len()]),
            _ => {}
        }
    }

    fn on_mouse(&mut self, m: MouseEvent) {
        if let Some(md) = self.modal.as_mut() {
            md.on_mouse(m, &mut self.cx);
            return;
        }
        // Click on a header tab.
        if m.row == 0 && matches!(m.kind, event::MouseEventKind::Down(_)) {
            if let Some(ws) = self.tab_at(m.column) {
                self.switch(ws);
            }
            return;
        }
        let body = self.body;
        let i = self.active.index();
        self.views[i].on_mouse(m, body, &mut self.cx);
    }

    fn switch(&mut self, ws: Ws) {
        self.active = ws;
        let i = ws.index();
        self.shown[i] = true;
        self.views[i].on_show(&mut self.cx);
    }

    /// Act on requests views / modals made through `Cx`.
    fn apply(&mut self) {
        for _ in 0..8 {
            let mut acted = false;
            if self.cx.req_close_modal {
                self.cx.req_close_modal = false;
                self.modal = None;
                acted = true;
            }
            if let Some(m) = self.cx.req_modal.take() {
                self.modal = Some(m);
                acted = true;
            }
            if let Some((ws, inst)) = self.cx.req_goto.take() {
                self.modal = None;
                self.switch(ws);
                if let Some(inst) = inst {
                    self.cx.feed.sub_inst(&inst, FeedMode::MarketData);
                    let i = ws.index();
                    self.views[i].focus(inst, &mut self.cx);
                }
                acted = true;
            }
            if let Some(name) = self.cx.req_theme.take() {
                if let Some(t) = Theme::by_name(&name) {
                    self.cx.theme = t;
                }
                acted = true;
            }
            if self.cx.req_session {
                self.cx.req_session = false;
                self.check_session();
                acted = true;
            }
            if !acted {
                break;
            }
        }
    }

    fn expire_toasts(&mut self) {
        self.cx.toasts.retain(|t| t.at.elapsed() < if t.level == Level::Error { Duration::from_secs(9) } else { Duration::from_secs(5) });
    }

    /* ------------------------------------------------------------ drawing */

    fn tab_spans(&self) -> Vec<(Ws, String)> {
        Ws::ALL.iter().enumerate().map(|(i, w)| (*w, format!(" {} {} ", i + 1, w.label()))).collect()
    }

    fn tab_at(&self, col: u16) -> Option<Ws> {
        let mut x = 6u16; // after the brand
        for (w, label) in self.tab_spans() {
            let len = label.chars().count() as u16;
            if col >= x && col < x + len {
                return Some(w);
            }
            x += len + 1;
        }
        None
    }

    fn draw(&mut self, f: &mut Frame) {
        let t = self.cx.theme.clone();
        let area = f.area();
        f.render_widget(Block::new().style(t.base()), area);
        let [head, body, foot] = Layout::vertical([Constraint::Length(1), Constraint::Min(1), Constraint::Length(1)]).areas(area);
        self.body = body;
        self.draw_header(f, head, &t);
        if !self.session_checked {
            widgets::loading(f, body, &self.cx, "Checking session");
        } else {
            let i = self.active.index();
            self.views[i].render(f, body, &self.cx);
        }
        self.draw_footer(f, foot, &t);
        if let Some(m) = self.modal.as_mut() {
            m.render(f, area, &self.cx);
        }
        self.draw_toasts(f, area, &t);
    }

    fn draw_header(&self, f: &mut Frame, r: Rect, t: &Theme) {
        f.render_widget(Block::new().style(Style::new().bg(t.surface)), r);
        let mut spans = vec![Span::styled(" pf ", Style::new().fg(t.on_accent).bg(t.accent).add_modifier(Modifier::BOLD)), Span::raw("  ")];
        for (w, label) in self.tab_spans() {
            let st =
                if w == self.active { Style::new().fg(t.accent).bg(t.selection).add_modifier(Modifier::BOLD) } else { Style::new().fg(t.muted).bg(t.surface) };
            spans.push(Span::styled(label, st));
            spans.push(Span::styled(" ", Style::new().bg(t.surface)));
        }
        f.render_widget(Paragraph::new(Line::from(spans)), r);

        let (dot, dot_style, feed) = match self.cx.feed_state {
            FeedState::Live => ("●", t.up(), "live"),
            FeedState::Connecting => ("●", Style::new().fg(t.warn), "connecting"),
            FeedState::Down => ("●", t.down(), "offline"),
            FeedState::Off => ("○", t.faint(), "no feed"),
        };
        let mut right = vec![];
        if self.cx.jobs.busy() {
            right.push(Span::styled(format!("{} ", widgets::spinner(self.cx.frame)), t.accent()));
        }
        right.push(Span::styled(format!("{dot} "), dot_style));
        right.push(Span::styled(feed, t.muted()));
        // Connected but quiet (market closed, or nothing subscribed is trading): say so, so the screen does not look frozen.
        if self.cx.feed_state == FeedState::Live
            && let Some(idle) = self.cx.last_tick.map(|i| i.elapsed().as_secs()).filter(|s| *s >= IDLE_AFTER_SECS)
        {
            right.push(Span::styled(format!(" · idle {}", idle_label(idle)), t.faint()));
        }
        right.push(Span::raw("  "));
        match &self.cx.account {
            Some(a) => {
                let who = if a.name.is_empty() { a.client_id.clone() } else { format!("{} · {}", a.name, a.client_id) };
                right.push(Span::styled(who, Style::new().fg(t.fg)));
                if a.read_only {
                    right.push(Span::styled(" read-only ", Style::new().fg(t.bg).bg(t.warn).add_modifier(Modifier::BOLD)));
                }
            }
            None => right.push(Span::styled("signed out", t.muted())),
        }
        right.push(Span::styled(format!("  {} IST ", util::ist_time(util::now_ms())), t.muted()));
        f.render_widget(Paragraph::new(Line::from(right)).alignment(Alignment::Right), r);
    }

    fn draw_footer(&self, f: &mut Frame, r: Rect, t: &Theme) {
        f.render_widget(Block::new().style(Style::new().bg(t.surface)), r);
        let mut hints = self.views[self.active.index()].hints();
        hints.extend_from_slice(&[("/", "search"), ("t", "theme"), ("?", "help"), ("q", "quit")]);
        f.render_widget(Paragraph::new(widgets::hint_line(t, &hints)), r);
    }

    fn draw_toasts(&self, f: &mut Frame, area: Rect, t: &Theme) {
        let mut y = area.height.saturating_sub(2);
        for toast in self.cx.toasts.iter().rev() {
            let (icon, color) = match toast.level {
                Level::Info => ("ℹ", t.info),
                Level::Success => ("✓", t.up),
                Level::Warn => ("!", t.warn),
                Level::Error => ("✗", t.down),
            };
            let text: String = toast.text.chars().take(90).collect();
            let w = (text.chars().count() as u16 + 6).min(area.width);
            if y == 0 {
                break;
            }
            let r = Rect { x: area.width.saturating_sub(w + 1), y, width: w, height: 1 };
            f.render_widget(Clear, r);
            let line = Line::from(vec![
                Span::styled(format!(" {icon} "), Style::new().fg(t.bg).bg(color).add_modifier(Modifier::BOLD)),
                Span::styled(format!(" {text} "), Style::new().fg(t.fg).bg(t.surface2)),
            ]);
            f.render_widget(Paragraph::new(line), r);
            y = y.saturating_sub(1);
        }
    }
}

/// Seconds without a tick before the header says the live feed is idle.
const IDLE_AFTER_SECS: u64 = 10;

/// "12s", "4m", "2h".
fn idle_label(secs: u64) -> String {
    match secs {
        0..60 => format!("{secs}s"),
        60..3600 => format!("{}m", secs / 60),
        _ => format!("{}h", secs / 3600),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn idle_label_units() {
        assert_eq!(super::idle_label(12), "12s");
        assert_eq!(super::idle_label(125), "2m");
        assert_eq!(super::idle_label(7300), "2h");
    }

    use super::*;

    /// The whole frame (header, every workspace, footer) for a fake signed-in session, as text.
    pub fn frame_text(ws: Ws, w: u16, h: u16) -> String {
        let (bus_tx, bus_rx) = mpsc::channel::<Bus>();
        let mut cx = widgets::test_cx();
        cx.account = Some(Account { client_id: "AB1234".into(), name: "TEST USER".into(), profile: "default".into(), read_only: true });
        cx.read_only = true;
        let views: Vec<Box<dyn View>> = vec![
            Box::new(market::MarketView::new()),
            Box::new(chart::ChartView::new()),
            Box::new(chain::ChainView::new()),
            Box::new(portfolio::PortfolioView::new()),
            Box::new(orders::OrdersView::new()),
        ];
        let mut shell = Shell {
            shown: vec![true; views.len()],
            views,
            active: ws,
            modal: None,
            cx,
            bus_tx,
            bus_rx,
            body: Rect::default(),
            last_second: Instant::now(),
            session_checked: true,
        };
        widgets::snapshot(w, h, |f| shell.draw(f))
    }

    #[test]
    fn shell_frame_renders() {
        for ws in Ws::ALL {
            let s = frame_text(ws, 140, 30);
            assert!(s.contains(" pf "), "{s}");
            assert!(s.contains("AB1234"), "{s}");
            if std::env::var_os("PF_SNAPSHOT").is_some() {
                println!("{s}");
            }
        }
    }

    /// Live screenshots against a real read-only session: PF_SHOTS=<dir> cargo test live_shots -- --ignored
    #[test]
    #[ignore]
    fn live_shots() {
        use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        let Some(dir) = std::env::var_os("PF_SHOTS") else { return };
        let dir = std::path::PathBuf::from(dir);
        std::fs::create_dir_all(&dir).unwrap();
        crate::http::tls_provider_init();
        let g = GlobalArgs { json: false, profile: None, yes: false, dry_run: false, debug: false, quiet: true, no_color: false, timeout: 20 };
        let theme = std::env::var("POCKETFUL_THEME").ok().and_then(|n| Theme::by_name(&n)).unwrap_or_default();
        let (bus_tx, bus_rx) = mpsc::channel::<Bus>();
        let mut cx = widgets::test_cx();
        cx.theme = theme;
        cx.jobs = Jobs::start(&g, 4, bus_tx.clone());
        let views: Vec<Box<dyn View>> = vec![
            Box::new(market::MarketView::new()),
            Box::new(chart::ChartView::new()),
            Box::new(chain::ChainView::new()),
            Box::new(portfolio::PortfolioView::new()),
            Box::new(orders::OrdersView::new()),
        ];
        let mut shell = Shell {
            shown: vec![false; views.len()],
            views,
            active: Ws::Market,
            modal: None,
            cx,
            bus_tx,
            bus_rx,
            body: Rect::new(0, 1, 160, 43),
            last_second: Instant::now(),
            session_checked: false,
        };
        let (w, h) = (160u16, 45u16);
        let pump = |shell: &mut Shell, secs: u64| {
            let end = Instant::now() + Duration::from_secs(secs);
            while Instant::now() < end {
                while let Ok(m) = shell.bus_rx.try_recv() {
                    shell.on_bus(m);
                }
                if shell.last_second.elapsed() >= Duration::from_secs(1) {
                    shell.last_second = Instant::now();
                    for v in shell.views.iter_mut() {
                        v.on_second(&mut shell.cx);
                    }
                    shell.apply();
                }
                shell.cx.frame += 1;
                let _ = widgets::snapshot(160, 45, |f| shell.draw(f));
                std::thread::sleep(Duration::from_millis(40));
            }
        };
        let shot = |shell: &mut Shell, name: &str| {
            let (bg, fg) = (shell.cx.theme.bg, shell.cx.theme.fg);
            let html = widgets::snapshot_html(w, h, bg, fg, |f| shell.draw(f));
            std::fs::write(dir.join(format!("{name}.html")), html).unwrap();
            let txt = widgets::snapshot(w, h, |f| shell.draw(f));
            std::fs::write(dir.join(format!("{name}.txt")), txt).unwrap();
        };
        let key = |shell: &mut Shell, c: KeyCode, m: KeyModifiers| {
            shell.on_key(KeyEvent::new(c, m));
            shell.apply();
        };
        shell.check_session();
        pump(&mut shell, 5);
        assert!(shell.cx.account.is_some(), "not signed in");
        pump(&mut shell, 8);
        shot(&mut shell, "1-market");
        key(&mut shell, KeyCode::Char('j'), KeyModifiers::NONE);
        for (ws, name, secs) in [(Ws::Chart, "2-chart", 8), (Ws::Chain, "3-chain", 10), (Ws::Portfolio, "4-portfolio", 6), (Ws::Orders, "5-orders", 6)] {
            shell.switch(ws);
            pump(&mut shell, secs);
            shot(&mut shell, name);
            if ws == Ws::Chart {
                // Scroll back to the oldest bar: older history should load.
                key(&mut shell, KeyCode::Home, KeyModifiers::NONE);
                pump(&mut shell, 8);
                key(&mut shell, KeyCode::Home, KeyModifiers::NONE);
                pump(&mut shell, 8);
                shot(&mut shell, "2b-chart-older");
            }
        }
        // Order ticket for RELIANCE (preview only: read-only profile, nothing is sent).
        let mut app = crate::app::App::new(g.clone()).unwrap();
        let inst = app.resolve("RELIANCE").unwrap();
        shell.switch(Ws::Market);
        shell.cx.feed.sub_inst(&inst, crate::feed::FeedMode::SnapQuote);
        let t = ticket::Ticket::new(inst.clone(), 1, &shell.cx);
        shell.cx.open(Box::new(t));
        shell.apply();
        pump(&mut shell, 6);
        shot(&mut shell, "6-ticket");
        key(&mut shell, KeyCode::Esc, KeyModifiers::NONE);
        // Search palette.
        key(&mut shell, KeyCode::Char('k'), KeyModifiers::CONTROL);
        for c in "bank".chars() {
            key(&mut shell, KeyCode::Char(c), KeyModifiers::NONE);
        }
        pump(&mut shell, 4);
        shot(&mut shell, "7-search");
        key(&mut shell, KeyCode::Esc, KeyModifiers::NONE);
        key(&mut shell, KeyCode::Char('?'), KeyModifiers::NONE);
        pump(&mut shell, 1);
        shot(&mut shell, "8-help");
        key(&mut shell, KeyCode::Esc, KeyModifiers::NONE);
        key(&mut shell, KeyCode::Char('T'), KeyModifiers::NONE);
        key(&mut shell, KeyCode::Down, KeyModifiers::NONE);
        pump(&mut shell, 1);
        shot(&mut shell, "9-themes");
    }

    /// Live sign-in through the terminal's own screen (password + MPIN). Credentials come from
    /// POCKETFUL_ID / POCKETFUL_PASSWORD / POCKETFUL_MPIN and are never printed. Use a scratch POCKETFUL_CONFIG_DIR.
    #[test]
    #[ignore]
    fn live_login() {
        use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        let (Ok(id), Ok(pw), Ok(pin)) = (std::env::var("POCKETFUL_ID"), std::env::var("POCKETFUL_PASSWORD"), std::env::var("POCKETFUL_MPIN")) else { return };
        let dir = std::env::var_os("PF_SHOTS").map(std::path::PathBuf::from);
        crate::http::tls_provider_init();
        let g = GlobalArgs { json: false, profile: None, yes: false, dry_run: false, debug: false, quiet: true, no_color: false, timeout: 20 };
        let (bus_tx, bus_rx) = mpsc::channel::<Bus>();
        let mut cx = widgets::test_cx();
        cx.jobs = Jobs::start(&g, 2, bus_tx.clone());
        let views: Vec<Box<dyn View>> = vec![Box::new(market::MarketView::new())];
        let mut shell = Shell {
            shown: vec![false; 5],
            views,
            active: Ws::Market,
            modal: None,
            cx,
            bus_tx,
            bus_rx,
            body: Rect::new(0, 1, 120, 30),
            last_second: Instant::now(),
            session_checked: false,
        };
        let pump = |shell: &mut Shell, secs: u64| {
            let end = Instant::now() + Duration::from_secs(secs);
            while Instant::now() < end {
                while let Ok(m) = shell.bus_rx.try_recv() {
                    shell.on_bus(m);
                }
                shell.apply();
                std::thread::sleep(Duration::from_millis(40));
            }
        };
        let typ = |shell: &mut Shell, s: &str| {
            for c in s.chars() {
                shell.on_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
            }
            shell.apply();
        };
        let enter = |shell: &mut Shell| {
            shell.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
            shell.apply();
        };
        let shot = |shell: &mut Shell, name: &str| {
            let txt = widgets::snapshot(120, 32, |f| shell.draw(f));
            assert!(!txt.contains(&pw) && !txt.contains(&pin), "secret visible on screen");
            if let Some(d) = &dir {
                let (bg, fg) = (shell.cx.theme.bg, shell.cx.theme.fg);
                std::fs::write(d.join(format!("{name}.html")), widgets::snapshot_html(120, 32, bg, fg, |f| shell.draw(f))).unwrap();
            }
        };
        shell.check_session();
        pump(&mut shell, 3);
        assert!(shell.cx.account.is_none() && shell.modal.as_ref().map(|m| m.id()) == Some("login"), "expected the sign-in screen");
        shot(&mut shell, "login-menu");
        typ(&mut shell, "2");
        typ(&mut shell, &id);
        enter(&mut shell);
        typ(&mut shell, &pw);
        shot(&mut shell, "login-password");
        enter(&mut shell);
        pump(&mut shell, 8);
        typ(&mut shell, &pin);
        shot(&mut shell, "login-mpin");
        enter(&mut shell);
        pump(&mut shell, 10);
        shot(&mut shell, "login-after");
        for t in &shell.cx.toasts {
            println!("toast: {}", t.text);
        }
        println!("modal: {:?}", shell.modal.as_ref().map(|m| m.id()));
        assert!(shell.cx.account.is_some(), "sign-in did not complete");
        assert!(shell.modal.is_none(), "sign-in screen still open");
        println!("signed in through the terminal screen");
        // Sign out from the palette.
        shell.on_key(KeyEvent::new(KeyCode::Char('k'), KeyModifiers::CONTROL));
        shell.apply();
        typ(&mut shell, "sign out");
        pump(&mut shell, 1);
        enter(&mut shell);
        typ(&mut shell, "y");
        pump(&mut shell, 8);
        for t in &shell.cx.toasts {
            println!("toast: {}", t.text);
        }
        assert!(shell.cx.account.is_none(), "still signed in after sign-out");
        assert_eq!(shell.modal.as_ref().map(|m| m.id()), Some("login"));
        println!("signed out through the palette");
    }

    /// PF_PROBE=MCX:CRUDEOIL: follow one instrument's ticks through the shell (feed -> bus -> cx.ticks -> screen).
    #[test]
    #[ignore]
    fn live_tick_trace() {
        let Ok(sym) = std::env::var("PF_PROBE") else { return };
        crate::http::tls_provider_init();
        let g = GlobalArgs { json: false, profile: None, yes: false, dry_run: false, debug: false, quiet: true, no_color: false, timeout: 20 };
        let (bus_tx, bus_rx) = mpsc::channel::<Bus>();
        let mut cx = widgets::test_cx();
        cx.jobs = Jobs::start(&g, 4, bus_tx.clone());
        let views: Vec<Box<dyn View>> = vec![
            Box::new(market::MarketView::new()),
            Box::new(chart::ChartView::new()),
            Box::new(chain::ChainView::new()),
            Box::new(portfolio::PortfolioView::new()),
            Box::new(orders::OrdersView::new()),
        ];
        let mut shell = Shell {
            shown: vec![false; views.len()],
            views,
            active: Ws::Market,
            modal: None,
            cx,
            bus_tx,
            bus_rx,
            body: Rect::new(0, 1, 160, 43),
            last_second: Instant::now(),
            session_checked: false,
        };
        let inst = crate::app::App::new(g.clone()).unwrap().resolve(&sym).unwrap();
        let key = (inst.exchange, inst.token as u32);
        shell.check_session();
        let start = Instant::now();
        let mut focused = false;
        let mut n_bus_ticks = 0;
        let mut last_print = Instant::now();
        while start.elapsed() < Duration::from_secs(30) {
            while let Ok(m) = shell.bus_rx.try_recv() {
                if let Bus::Tick(t) = &m
                    && (t.exchange, t.token) == key
                {
                    n_bus_ticks += 1;
                }
                shell.on_bus(m);
            }
            if !focused && shell.cx.account.is_some() {
                shell.cx.goto(Ws::Market, Some(inst.clone()));
                shell.apply();
                focused = true;
            }
            if shell.last_second.elapsed() >= Duration::from_secs(1) {
                shell.last_second = Instant::now();
                for v in shell.views.iter_mut() {
                    v.on_second(&mut shell.cx);
                }
                shell.apply();
            }
            let txt = widgets::snapshot(160, 45, |f| shell.draw(f));
            if last_print.elapsed() >= Duration::from_secs(3) {
                last_print = Instant::now();
                let ltp = shell.cx.ticks.get(&key).and_then(|t| t.ltp);
                let row =
                    txt.lines().find(|l| l.contains(&inst.symbol) && l.contains(',')).unwrap_or("").split_whitespace().take(5).collect::<Vec<_>>().join(" ");
                println!("t={:>2}s feed={:?} bus_ticks={n_bus_ticks} cx.ltp={ltp:?} screen: {row}", start.elapsed().as_secs(), shell.cx.feed_state);
            }
            std::thread::sleep(Duration::from_millis(40));
        }
    }
}
