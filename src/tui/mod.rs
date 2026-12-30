//! `pf tui` (and bare `pf` on a terminal): the full-screen trading terminal.
//!
//! Layout: header (brand, workspace tabs; feed, market status, clock, funds, uptime and account on the right) / workspace /
//! footer (the active view's key hints, then global hints).
//! The shell routes input: modal first; then a view that captures text input; then global keys; then the view;
//! then fallbacks that act on the view's selected instrument (b buy, s sell, c chart, o option chain).

pub mod chain;
pub mod chart;
pub mod core;
pub mod ipo;
pub mod login;
pub mod market;
pub mod orders;
pub mod overview;
pub mod palette;
pub mod panes;
pub mod portfolio;
pub mod theme;
pub mod ticket;
pub mod widgets;

use crate::cli::GlobalArgs;
use crate::error::Result;
use crate::feed::FeedMode;
use crate::util::{self, Row};
use crate::wire;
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

/// An error that means the saved session is no longer usable.
fn session_rejected(e: &crate::error::Error) -> bool {
    e.session_expired() || matches!(e, crate::error::Error::Session { .. })
}

/// Global shortcuts shown in help and the footer.
pub const GLOBAL_KEYS: &[(&str, &str)] = &[
    ("1-7", "workspaces"),
    ("Ctrl-K /", "search"),
    ("b / s", "buy / sell"),
    ("c / o", "chart / chain"),
    ("t", "theme"),
    ("L", "sign out"),
    ("?", "help"),
    ("q", "quit"),
];

struct SessionInfo {
    account: Account,
    token: String,
    client_id: String,
    feed_host: String,
}

/// Header numbers refreshed this often.
const HEADER_POLL: Duration = Duration::from_secs(60);
/// After an order update the funds are re-read, but not more often than this.
const FUNDS_MIN_GAP: Duration = Duration::from_secs(3);

struct FundsNow(f64);
struct SessionRows(Vec<Row>);

/// Views in `Ws::ALL` order: the one at `Ws::X.index()` is workspace X.
fn make_views() -> Vec<Box<dyn View>> {
    let views: Vec<Box<dyn View>> = vec![
        Box::new(overview::OverviewView::new()),
        Box::new(market::MarketView::new()),
        Box::new(chart::ChartView::new()),
        Box::new(chain::ChainView::new()),
        Box::new(portfolio::PortfolioView::new()),
        Box::new(orders::OrdersView::new()),
        Box::new(ipo::IpoView::new()),
    ];
    debug_assert_eq!(views.len(), Ws::ALL.len(), "one view per workspace, in Ws::ALL order");
    views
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
    /// Terminal width at the last draw (for tab hit-testing).
    width: u16,
    started: Instant,
    /// Exchange session rows (market status is computed from them at draw time).
    market: Option<Vec<Row>>,
    market_at: Option<Instant>,
    market_busy: bool,
    /// Available funds for the header.
    funds: Option<f64>,
    funds_at: Option<Instant>,
    funds_busy: bool,
    funds_dirty: bool,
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
    let mut shell = Shell::new(make_views(), cx, bus_tx, bus_rx);

    let mut term = ratatui::init();
    let _ = execute!(std::io::stdout(), EnableMouseCapture);
    let r = shell.main_loop(&mut term);
    let _ = execute!(std::io::stdout(), DisableMouseCapture);
    ratatui::restore();
    r
}

impl Shell {
    fn new(views: Vec<Box<dyn View>>, cx: Cx, bus_tx: Sender<Bus>, bus_rx: Receiver<Bus>) -> Shell {
        Shell {
            shown: vec![false; views.len()],
            views,
            active: Ws::ALL[0],
            modal: None,
            cx,
            bus_tx,
            bus_rx,
            body: Rect::default(),
            last_second: Instant::now(),
            session_checked: false,
            width: 0,
            started: Instant::now(),
            market: None,
            market_at: None,
            market_busy: false,
            funds: None,
            funds_at: None,
            funds_busy: false,
            funds_dirty: false,
        }
    }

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
                self.refresh_header();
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

    /// Signed out by the server: drop the account, stop the feed and open the sign-in screen.
    fn session_lost(&mut self) {
        self.cx.account = None;
        self.funds = None;
        self.funds_at = None;
        self.cx.feed = FeedCtl::off();
        self.cx.feed_state = FeedState::Off;
        self.cx.jobs.reset_sessions();
        self.cx.toast(Level::Error, "Your session has ended. Sign in again.");
        if self.modal.as_ref().map(|m| m.id() != login::ID).unwrap_or(true) {
            login::open_login(&mut self.cx);
        }
    }

    fn on_bus(&mut self, m: Bus) {
        // The server rejected the saved token (401 / INVALID TOKEN): go back to sign-in instead of leaving
        // every pane on an error. The worker has already marked the profile expired.
        if let Bus::Job(done) = &m
            && done.owner != login::ID
            && done.tag != "session"
            && self.cx.account.is_some()
            && matches!(&done.result, Err(e) if session_rejected(e))
        {
            self.session_lost();
        }
        match m {
            Bus::Job(done) if done.owner == SHELL => {
                if done.tag == "market" {
                    self.market_busy = false;
                    self.market_at = Some(Instant::now());
                    if let Ok(SessionRows(rows)) = done.take::<SessionRows>() {
                        self.market = Some(rows);
                    }
                } else if done.tag == "funds" {
                    self.funds_busy = false;
                    self.funds_at = Some(Instant::now());
                    if let Ok(FundsNow(v)) = done.take::<FundsNow>() {
                        self.funds = Some(v);
                    }
                } else if done.tag == "session" {
                    self.session_checked = true;
                    match done.take::<SessionInfo>() {
                        Ok(s) => {
                            self.cx.read_only = s.account.read_only;
                            self.cx.account = Some(s.account);
                            self.cx.feed = FeedCtl::start(&s.feed_host, &s.client_id, &s.token, self.bus_tx.clone());
                            // New session: the header numbers may belong to another account.
                            self.funds = None;
                            self.funds_at = None;
                            self.market_at = None;
                            self.refresh_header();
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
                            self.funds = None;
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
                if matches!(kind, "order" | "trade" | "position") {
                    self.funds_dirty = true;
                }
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
            KeyCode::Char(c @ '1'..='9') if !ctrl && Ws::from_number((c as u8 - b'0') as usize).is_some() => {
                if let Some(ws) = Ws::from_number((c as u8 - b'0') as usize) {
                    self.switch(ws);
                }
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
            // Shift-L: sign out (asks first). Signed out already: open the sign-in screen.
            KeyCode::Char('L') if !ctrl => {
                if self.cx.account.is_some() {
                    palette::sign_out(&mut self.cx);
                } else {
                    login::open_login(&mut self.cx);
                }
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

    /// Keep the header's market status and funds fresh (called about once a second).
    fn refresh_header(&mut self) {
        if self.cx.account.is_none() || !self.session_checked {
            return;
        }
        let due = |at: Option<Instant>, every: Duration| at.is_none_or(|t| t.elapsed() >= every);
        if !self.market_busy && due(self.market_at, HEADER_POLL) {
            self.market_busy = true;
            self.cx.jobs.spawn(SHELL, "market", |app| Ok(SessionRows(app.session_rows()?)));
        }
        let funds_due = due(self.funds_at, HEADER_POLL) || (self.funds_dirty && due(self.funds_at, FUNDS_MIN_GAP));
        if !self.funds_busy && funds_due {
            self.funds_busy = true;
            self.funds_dirty = false;
            self.cx.jobs.spawn(SHELL, "funds", |app| Ok(FundsNow(wire::available_margin(&app.funds()?))));
        }
    }

    /// NSE open / closed / pre-open for the header.
    fn nse_state(&self) -> Option<market::status::State> {
        let rows = self.market.as_ref()?;
        market::status::compute(rows, util::now_ms()).into_iter().find(|e| e.ex == "NSE").map(|e| e.state)
    }

    fn tab_at(&self, col: u16) -> Option<Ws> {
        tab_layout(self.width).0.into_iter().find(|(_, x, len)| col >= *x && col < x + len).map(|(w, _, _)| w)
    }

    fn draw(&mut self, f: &mut Frame) {
        let t = self.cx.theme.clone();
        let area = f.area();
        self.width = area.width;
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

    /// Right side of the header, highest priority first (lower number = kept longer when narrow).
    fn header_items(&self, t: &Theme) -> Vec<HeaderItem> {
        let mut items = vec![];
        let (dot, dot_style, feed) = match self.cx.feed_state {
            FeedState::Live => ("●", t.up(), "live"),
            FeedState::Connecting => ("●", Style::new().fg(t.warn), "connecting"),
            FeedState::Down => ("●", t.down(), "offline"),
            FeedState::Off => ("○", t.faint(), "no feed"),
        };
        let mut spans = vec![];
        if self.cx.jobs.busy() {
            spans.push(Span::styled(format!("{} ", widgets::spinner(self.cx.frame)), t.accent()));
        }
        spans.push(Span::styled(format!("{dot} "), dot_style));
        spans.push(Span::styled(feed, t.muted()));
        // Connected but quiet (market closed, or nothing subscribed is trading): say so, so the screen does not look frozen.
        if self.cx.feed_state == FeedState::Live
            && let Some(idle) = self.cx.last_tick.map(|i| i.elapsed().as_secs()).filter(|s| *s >= IDLE_AFTER_SECS)
        {
            spans.push(Span::styled(format!(" · idle {}", idle_label(idle)), t.faint()));
        }
        items.push(HeaderItem { prio: 0, order: 0, glue: false, spans });

        if let Some(state) = self.nse_state() {
            let (text, st) = match state {
                market::status::State::Open => ("open", t.up()),
                market::status::State::PreOpen => ("pre-open", Style::new().fg(t.warn)),
                market::status::State::Closed => ("closed", t.muted()),
                market::status::State::Holiday => ("holiday", t.down()),
                market::status::State::Unknown => ("", t.muted()),
            };
            if !text.is_empty() {
                items.push(HeaderItem { prio: 3, order: 1, glue: false, spans: vec![Span::styled("NSE ", t.muted()), Span::styled(text, st)] });
            }
        }
        items.push(HeaderItem { prio: 2, order: 2, glue: false, spans: vec![Span::styled(format!("{} IST", util::ist_time(util::now_ms())), t.muted())] });
        if self.cx.account.is_some()
            && let Some(v) = self.funds
        {
            items.push(HeaderItem {
                prio: 5,
                order: 3,
                glue: false,
                spans: vec![Span::styled(format!("₹{} avail", widgets::money(v)), Style::new().fg(t.fg))],
            });
        }
        if self.session_checked {
            items.push(HeaderItem {
                prio: 6,
                order: 4,
                glue: false,
                spans: vec![Span::styled(format!("up {}", uptime_label(self.started.elapsed().as_secs())), t.faint())],
            });
        }
        match &self.cx.account {
            Some(a) => {
                let who = if a.name.is_empty() { a.client_id.clone() } else { format!("{} · {}", a.name, a.client_id) };
                items.push(HeaderItem { prio: 4, order: 5, glue: false, spans: vec![Span::styled(who, Style::new().fg(t.fg))] });
                if a.read_only {
                    // Safety first: the badge outranks the clock, and shrinks before it goes.
                    let text = if self.width < 120 { " RO " } else { " read-only " };
                    items.push(HeaderItem {
                        prio: 1,
                        order: 6,
                        glue: true,
                        spans: vec![Span::styled(text, Style::new().fg(t.bg).bg(t.warn).add_modifier(Modifier::BOLD))],
                    });
                }
            }
            None => items.push(HeaderItem { prio: 4, order: 5, glue: false, spans: vec![Span::styled("signed out", t.muted())] }),
        }
        items
    }

    fn draw_header(&self, f: &mut Frame, r: Rect, t: &Theme) {
        f.render_widget(Block::new().style(Style::new().bg(t.surface)), r);
        let (tabs, left_w, compact) = tab_layout(r.width);
        let mut spans = vec![Span::styled(" pf ", Style::new().fg(t.on_accent).bg(t.accent).add_modifier(Modifier::BOLD)), Span::raw("  ")];
        for (w, _, len) in &tabs {
            let st =
                if *w == self.active { Style::new().fg(t.accent).bg(t.selection).add_modifier(Modifier::BOLD) } else { Style::new().fg(t.muted).bg(t.surface) };
            let n = w.index() + 1;
            let label = if compact { w.short_label() } else { w.label() };
            let text = format!(" {n} {label} ");
            debug_assert_eq!(text.chars().count() as u16, *len);
            spans.push(Span::styled(text, st));
            if !compact {
                spans.push(Span::styled(" ", Style::new().bg(t.surface)));
            }
        }
        // The tabs and the right side never share cells: each gets its own rect.
        let left = Rect { width: left_w.min(r.width), ..r };
        f.render_widget(Paragraph::new(Line::from(spans)), left);
        let right = Rect { x: r.x + left.width, width: r.width - left.width, ..r };
        let avail = right.width.saturating_sub(1) as usize;
        let line = fit_header(self.header_items(t), avail, t);
        if !line.spans.is_empty() {
            f.render_widget(Paragraph::new(line).alignment(Alignment::Right), Rect { width: right.width.saturating_sub(1), ..right });
        }
    }

    fn draw_footer(&self, f: &mut Frame, r: Rect, t: &Theme) {
        f.render_widget(Block::new().style(Style::new().bg(t.surface)), r);
        let view = self.views[self.active.index()].hints();
        // "L sign out" only means something while signed in.
        let optional: Vec<_> = FOOTER_OPTIONAL.iter().copied().filter(|(k, _)| *k != "L" || self.cx.account.is_some()).collect();
        let hints = fit_hints(&view, &optional, FOOTER_MUST, r.width as usize);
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

/* ------------------------------------------------------------------ header and footer layout */

/// " pf " plus two spaces.
const BRAND_W: u16 = 6;
/// The full tab bar is used only when this much room is left for the right side of the header.
const FULL_TABS_MIN_RIGHT: u16 = 100;

/// Tab positions for a terminal `width` wide: (workspace, x, width), the width of the whole left block and whether the
/// compact form (short labels, no gaps between tabs) is in use.
fn tab_layout(width: u16) -> (Vec<(Ws, u16, u16)>, u16, bool) {
    let build = |compact: bool| {
        let mut x = BRAND_W;
        let mut tabs = vec![];
        for w in Ws::ALL {
            let label = if compact { w.short_label() } else { w.label() };
            let len = format!(" {} {label} ", w.index() + 1).chars().count() as u16;
            tabs.push((w, x, len));
            x += len + u16::from(!compact);
        }
        (tabs, x)
    };
    let (full, full_w) = build(false);
    if width == 0 || width >= full_w + FULL_TABS_MIN_RIGHT {
        return (full, full_w, false);
    }
    let (tabs, w) = build(true);
    (tabs, w, true)
}

/// One item on the right of the header.
struct HeaderItem {
    /// Lower is kept longer when the terminal is narrow.
    prio: u8,
    /// Display position, left to right.
    order: u8,
    /// Sits right against the previous item (when that is the item just before it) instead of after a separator.
    glue: bool,
    spans: Vec<Span<'static>>,
}

/// Keep the highest-priority items that fit in `avail` cells and join them with a faint `│`, in display order.
fn fit_header(mut items: Vec<HeaderItem>, avail: usize, t: &Theme) -> Line<'static> {
    let width = |chosen: &[&HeaderItem]| -> usize {
        let mut sorted: Vec<&&HeaderItem> = chosen.iter().collect();
        sorted.sort_by_key(|i| i.order);
        let mut total = 0;
        let mut prev: Option<u8> = None;
        for i in sorted {
            if let Some(p) = prev
                && !(i.glue && p + 1 == i.order)
            {
                total += 3;
            }
            total += i.spans.iter().map(Span::width).sum::<usize>();
            prev = Some(i.order);
        }
        total
    };
    let mut by_prio: Vec<&HeaderItem> = items.iter().collect();
    by_prio.sort_by_key(|i| i.prio);
    let mut chosen: Vec<&HeaderItem> = vec![];
    for i in by_prio {
        chosen.push(i);
        if width(&chosen) > avail {
            // Strictly by priority: a smaller, lower-priority item never takes the place of one that did not fit.
            chosen.pop();
            break;
        }
    }
    let keep: Vec<u8> = chosen.iter().map(|i| i.order).collect();
    items.retain(|i| keep.contains(&i.order));
    items.sort_by_key(|i| i.order);
    let mut spans: Vec<Span<'static>> = vec![];
    let mut prev: Option<u8> = None;
    for i in items {
        if let Some(p) = prev {
            spans.push(if i.glue && p + 1 == i.order { Span::raw("") } else { Span::styled(" │ ", t.faint()) });
        }
        prev = Some(i.order);
        spans.extend(i.spans);
    }
    Line::from(spans)
}

/// Hints that are always shown last, then the ones that go when the line is short.
const FOOTER_OPTIONAL: &[(&str, &str)] = &[("/", "search"), ("t", "theme"), ("1-7", "workspaces"), ("L", "sign out")];
const FOOTER_MUST: &[(&str, &str)] = &[("?", "help"), ("q", "quit")];

/// The footer: the view's hints, then optional global hints, then the must-haves, cut so the whole line fits `width`
/// (whole hints only; the must-haves are kept as long as they fit at all).
fn fit_hints(
    view: &[(&'static str, &'static str)],
    optional: &[(&'static str, &'static str)],
    must: &[(&'static str, &'static str)],
    width: usize,
) -> Vec<(&'static str, &'static str)> {
    let w = |list: &[(&str, &str)]| list.iter().map(|(k, a)| k.chars().count() + a.chars().count() + 3).sum::<usize>() + 2 * list.len().saturating_sub(1);
    let mut take = 0;
    let candidates: Vec<_> = view.iter().chain(optional.iter()).copied().collect();
    for n in 1..=candidates.len() {
        let all: Vec<_> = candidates[..n].iter().chain(must.iter()).copied().collect();
        if w(&all) > width {
            break;
        }
        take = n;
    }
    candidates[..take].iter().chain(must.iter()).copied().collect()
}

/// "12s", "4m", "2h 5m".
fn uptime_label(secs: u64) -> String {
    match secs {
        0..60 => format!("{secs}s"),
        60..3600 => format!("{}m", secs / 60),
        _ if secs % 3600 / 60 == 0 => format!("{}h", secs / 3600),
        _ => format!("{}h {}m", secs / 3600, secs % 3600 / 60),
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

    /// A shell with a fake signed-in session (no workers, no feed).
    fn test_shell(ws: Ws) -> Shell {
        let (bus_tx, bus_rx) = mpsc::channel::<Bus>();
        let mut cx = widgets::test_cx();
        cx.account = Some(Account { client_id: "AB1234".into(), name: "TEST USER".into(), profile: "default".into(), read_only: true });
        cx.read_only = true;
        let mut shell = Shell::new(make_views(), cx, bus_tx, bus_rx);
        shell.active = ws;
        shell.shown = vec![true; Ws::ALL.len()];
        shell.session_checked = true;
        shell
    }

    /// The whole frame (header, every workspace, footer) for a fake signed-in session, as text.
    pub fn frame_text(ws: Ws, w: u16, h: u16) -> String {
        let mut shell = test_shell(ws);
        widgets::snapshot(w, h, |f| shell.draw(f))
    }

    fn header_of(shell: &mut Shell, w: u16) -> String {
        widgets::snapshot(w, 3, |f| shell.draw(f)).lines().next().unwrap_or_default().to_string()
    }

    fn press(shell: &mut Shell, c: KeyCode) {
        shell.on_key(KeyEvent::new(c, KeyModifiers::NONE));
        shell.apply();
    }

    #[test]
    fn shift_l_signs_out() {
        let mut shell = test_shell(Ws::Market);
        press(&mut shell, KeyCode::Char('L'));
        // Read-only test profile: our own sign-out dialog, asking first.
        assert!(shell.modal.is_some());
        let s = widgets::snapshot(120, 30, |f| shell.draw(f));
        assert!(s.contains("Sign out"), "{s}");
        // Signed out: L opens the sign-in screen instead.
        let mut shell = test_shell(Ws::Market);
        shell.cx.account = None;
        press(&mut shell, KeyCode::Char('L'));
        assert_eq!(shell.modal.as_ref().map(|m| m.id()), Some(login::ID));
    }

    #[test]
    fn rejected_token_opens_sign_in() {
        use crate::error::Error;
        let mut shell = test_shell(Ws::Overview);
        // An ordinary failure keeps the session.
        let other = Error::Api { status: 500, code: None, message: "Server busy".into(), body: None, transport: None };
        shell.on_bus(Bus::Job(core::JobDone { owner: SHELL, tag: "funds".into(), result: Err(other) }));
        assert!(shell.cx.account.is_some() && shell.modal.is_none());
        // INVALID TOKEN from any job: signed out, sign-in screen open.
        let bad = Error::Api { status: 401, code: None, message: "INVALID TOKEN".into(), body: None, transport: None };
        shell.on_bus(Bus::Job(core::JobDone { owner: SHELL, tag: "funds".into(), result: Err(bad) }));
        assert!(shell.cx.account.is_none());
        assert_eq!(shell.modal.as_ref().map(|m| m.id()), Some(login::ID));
        assert!(shell.cx.toasts.iter().any(|t| t.text.contains("Sign in again")));
    }

    #[test]
    fn workspaces_are_numbered_in_order() {
        assert_eq!(Ws::ALL.map(|w| w.label()), ["Overview", "Market", "Chart", "Option chain", "Portfolio", "Orders", "IPO"]);
        assert_eq!(Ws::from_number(1), Some(Ws::Overview));
        assert_eq!(Ws::from_number(6), Some(Ws::Orders));
        assert_eq!(Ws::from_number(7), Some(Ws::Ipo));
        assert_eq!((Ws::from_number(0), Ws::from_number(8)), (None, None));
        assert_eq!(make_views().len(), Ws::ALL.len());
        let cmds = palette::all_commands();
        let go: Vec<_> = cmds.iter().filter(|c| c.label.starts_with("Go to ")).map(|c| (c.label.clone(), c.hint.clone())).collect();
        assert_eq!(go.first(), Some(&("Go to Overview".to_string(), "1".to_string())));
        assert_eq!(go.last(), Some(&("Go to IPO".to_string(), "7".to_string())));
        assert_eq!(go.len(), 7);
        assert!(GLOBAL_KEYS.iter().any(|k| k.0 == "1-7"));
    }

    #[test]
    fn overview_opens_first() {
        let (bus_tx, bus_rx) = mpsc::channel::<Bus>();
        let shell = Shell::new(make_views(), widgets::test_cx(), bus_tx, bus_rx);
        assert_eq!(shell.active, Ws::Overview);
    }

    #[test]
    fn number_keys_switch_workspaces() {
        let mut shell = test_shell(Ws::Overview);
        for (i, ws) in Ws::ALL.iter().enumerate() {
            press(&mut shell, KeyCode::Char(char::from(b'1' + i as u8)));
            assert_eq!(shell.active, *ws, "key {}", i + 1);
        }
        press(&mut shell, KeyCode::Char('8'));
        press(&mut shell, KeyCode::Char('0'));
        assert_eq!(shell.active, Ws::Ipo, "there is no workspace 8 yet");
        // Ctrl-1 is not a workspace key.
        shell.on_key(KeyEvent::new(KeyCode::Char('1'), KeyModifiers::CONTROL));
        assert_eq!(shell.active, Ws::Ipo);
    }

    #[test]
    fn clicking_a_tab_switches() {
        for w in [200u16, 160, 100] {
            let mut shell = test_shell(Ws::Overview);
            let _ = header_of(&mut shell, w);
            for ws in Ws::ALL {
                // The tab's own column range, taken from the same layout the header drew.
                let (tabs, _, _) = tab_layout(w);
                let (_, x, len) = tabs.iter().copied().find(|t| t.0 == ws).expect("tab");
                shell.on_mouse(MouseEvent {
                    kind: event::MouseEventKind::Down(event::MouseButton::Left),
                    column: x + len / 2,
                    row: 0,
                    modifiers: KeyModifiers::NONE,
                });
                assert_eq!(shell.active, ws, "width {w}: click at {}", x + len / 2);
            }
            // The brand and the gap before the tabs do nothing.
            shell.on_mouse(MouseEvent { kind: event::MouseEventKind::Down(event::MouseButton::Left), column: 1, row: 0, modifiers: KeyModifiers::NONE });
            assert_eq!(shell.active, Ws::Ipo);
        }
    }

    #[test]
    fn tab_text_matches_the_hit_layout() {
        for w in [200u16, 160, 130, 100, 90] {
            let mut shell = test_shell(Ws::Market);
            let head: Vec<char> = header_of(&mut shell, w).chars().collect();
            for (ws, x, len) in tab_layout(w).0 {
                let drawn: String = head.iter().skip(x as usize).take(len as usize).collect();
                let label = if tab_layout(w).2 { ws.short_label() } else { ws.label() };
                assert_eq!(drawn, format!(" {} {label} ", ws.index() + 1), "width {w}");
            }
        }
    }

    #[test]
    fn header_shows_everything_when_wide() {
        let mut shell = test_shell(Ws::Overview);
        shell.cx.feed_state = FeedState::Live;
        shell.cx.last_tick = Some(Instant::now());
        shell.funds = Some(125000.5);
        let head = header_of(&mut shell, 200);
        for want in
            [" pf ", " 1 Overview ", " 4 Option chain ", " 6 Orders ", "live", "IST", "₹1,25,000.50 avail", "up ", "TEST USER · AB1234", "read-only", "│"]
        {
            assert!(head.contains(want), "missing {want:?} in {head:?}");
        }
        assert!(head.find("live") < head.find("IST") && head.find("IST") < head.find("avail") && head.find("avail") < head.find("up "));
        assert!(head.find("up ") < head.find("TEST USER"));
        // Signed out: no funds, no name.
        shell.cx.account = None;
        let head = header_of(&mut shell, 200);
        assert!(head.contains("signed out") && !head.contains("avail") && !head.contains("read-only"), "{head}");
    }

    #[test]
    fn header_drops_low_priority_items_when_narrow() {
        let mut shell = test_shell(Ws::Overview);
        shell.cx.feed_state = FeedState::Live;
        shell.cx.last_tick = Some(Instant::now());
        shell.funds = Some(125000.5);
        let mut seen_gone: Vec<&str> = vec![];
        let order = ["up ", "avail", "TEST USER", "IST", "live"];
        // (RO / read-only is checked separately: it outranks the clock.)
        for w in [220u16, 200, 160, 140, 120, 110, 100, 90, 80, 70, 60, 40, 20, 10, 1] {
            let head = header_of(&mut shell, w);
            assert!(head.chars().count() <= w as usize);
            let (tabs, left_w, _) = tab_layout(w);
            // The tabs are never overwritten: the left block is exactly what the layout says (up to the terminal width).
            for (ws, x, len) in &tabs {
                if x + len <= w {
                    let drawn: String = head.chars().skip(*x as usize).take(*len as usize).collect();
                    assert!(drawn.contains(&format!(" {} ", ws.index() + 1)), "width {w}: tab {ws:?} damaged: {head:?}");
                }
            }
            // Right side: items only ever disappear (in priority order) as the width shrinks.
            let gone: Vec<&str> = order.iter().copied().filter(|k| !head.contains(k)).collect();
            for g in &seen_gone {
                assert!(gone.contains(g), "width {w}: {g:?} came back: {head:?}");
            }
            for (i, k) in order.iter().enumerate() {
                assert!(!gone.contains(k) || order[..i].iter().all(|j| gone.contains(j)), "width {w}: {k:?} dropped before a lower-priority item: {head:?}");
            }
            seen_gone = gone;
            // Nothing from the right side lands inside the left block.
            if w > left_w {
                let right: String = head.chars().skip(left_w as usize).collect();
                assert!(!right.contains(" pf "));
            }
        }
        // At 100 columns the essentials remain.
        let head = header_of(&mut shell, 100);
        assert!(head.contains("live") && head.contains(" 7 IPO ") && head.contains(" RO"), "{head:?}");
        assert!(!head.contains("avail") && !head.contains("up "), "{head:?}");
    }

    #[test]
    fn fit_header_orders_and_glues() {
        let t = Theme::default();
        let item = |prio: u8, order: u8, glue: bool, text: &'static str| HeaderItem { prio, order, glue, spans: vec![Span::raw(text)] };
        let text = |l: Line| l.spans.iter().map(|s| s.content.to_string()).collect::<String>();
        let all = || vec![item(0, 0, false, "aaa"), item(2, 1, false, "bbb"), item(1, 2, false, "ccc"), item(3, 3, false, "ddd"), item(4, 4, true, "[e]")];
        assert_eq!(text(fit_header(all(), 100, &t)), "aaa │ bbb │ ccc │ ddd[e]", "glued item sits against the one before it");
        assert_eq!(text(fit_header(all(), 15, &t)), "aaa │ bbb │ ccc");
        assert_eq!(text(fit_header(all(), 8, &t)), "aaa");
        assert_eq!(text(fit_header(all(), 2, &t)), "");
        // A glued item whose parent was dropped gets a normal separator.
        let v = vec![item(0, 0, false, "aaa"), item(1, 3, false, "ddd"), item(2, 4, true, "[e]")];
        assert_eq!(text(fit_header(v, 100, &t)), "aaa │ ddd[e]");
        let v = vec![item(0, 0, false, "aaa"), item(1, 4, true, "[e]")];
        assert_eq!(text(fit_header(v, 100, &t)), "aaa │ [e]");
    }

    #[test]
    fn footer_hints_fit_and_keep_help_and_quit() {
        let view = [("Tab", "pane"), ("j/k", "move"), ("Enter", "chart"), ("r", "refresh"), ("z", "zoom"), ("=", "resize")];
        let wide = fit_hints(&view, FOOTER_OPTIONAL, FOOTER_MUST, 200);
        assert_eq!(wide.len(), view.len() + FOOTER_OPTIONAL.len() + FOOTER_MUST.len());
        assert_eq!(&wide[..2], &view[..2], "the view's hints come first");
        assert_eq!(&wide[wide.len() - 2..], FOOTER_MUST, "help and quit come last");
        let width_of = |l: &[(&str, &str)]| l.iter().map(|(k, a)| k.chars().count() + a.chars().count() + 3).sum::<usize>() + 2 * l.len().saturating_sub(1);
        for w in [120usize, 80, 60, 40, 30, 20, 12] {
            let h = fit_hints(&view, FOOTER_OPTIONAL, FOOTER_MUST, w);
            assert!(h.ends_with(FOOTER_MUST), "width {w}");
            if w >= width_of(FOOTER_MUST) {
                assert!(width_of(&h) <= w, "width {w}: {h:?}");
            }
            // Cut at a whole hint, from the end: what is kept is a prefix of the wanted list.
            let kept = &h[..h.len() - 2];
            let want: Vec<_> = view.iter().chain(FOOTER_OPTIONAL.iter()).copied().collect();
            assert_eq!(kept, &want[..kept.len()]);
        }
        let narrow = fit_hints(&view, FOOTER_OPTIONAL, FOOTER_MUST, 30);
        assert!(narrow.len() < 8 && narrow.len() >= 2);
    }

    #[test]
    fn footer_depends_on_the_focused_pane() {
        let mut shell = test_shell(Ws::Overview);
        // Draw once so the Overview knows it is signed in, then compare the footer by pane.
        let foot = |shell: &mut Shell, w: u16| -> String { widgets::snapshot(w, 30, |f| shell.draw(f)).lines().nth(29).unwrap_or_default().to_string() };
        let a = foot(&mut shell, 160);
        assert!(
            a.contains("Tab  pane")
                && a.contains("Enter  chart")
                && a.contains("z  zoom")
                && a.contains("search")
                && a.contains("q  quit")
                && !a.contains("gainers"),
            "{a}"
        );
        for _ in 0..3 {
            press(&mut shell, KeyCode::Tab);
        }
        let b = foot(&mut shell, 160);
        assert!(b.contains("gainers / losers"), "{b}");
        let c = foot(&mut shell, 40);
        assert!(c.contains("?  help") && c.contains("q  quit") && c.chars().count() <= 40, "{c}");
    }

    #[test]
    fn uptime_labels() {
        assert_eq!(uptime_label(5), "5s");
        assert_eq!(uptime_label(185), "3m");
        assert_eq!(uptime_label(3600), "1h");
        assert_eq!(uptime_label(3600 + 25 * 60), "1h 25m");
    }

    #[test]
    fn header_numbers_load_through_the_shell() {
        let mut shell = test_shell(Ws::Overview);
        // First second after sign-in: both jobs are requested once, and not again while they are out.
        shell.refresh_header();
        assert!(shell.market_busy && shell.funds_busy);
        shell.refresh_header();
        assert_eq!(*shell.cx.jobs.inflight.lock().unwrap(), 2);
        // Results come back through the bus.
        let done = |tag: &str, r: Box<dyn std::any::Any + Send>| Bus::Job(core::JobDone { owner: SHELL, tag: tag.into(), result: Ok(r) });
        shell.on_bus(done("funds", Box::new(FundsNow(4321.0))));
        shell.on_bus(done("market", Box::new(SessionRows(vec![]))));
        assert_eq!((shell.funds, shell.funds_busy, shell.market_busy), (Some(4321.0), false, false));
        // Fresh data is not re-requested, an order update brings the funds forward (after a short gap).
        shell.refresh_header();
        assert!(!shell.funds_busy);
        shell.funds_at = Instant::now().checked_sub(FUNDS_MIN_GAP + Duration::from_secs(1));
        shell.on_bus(Bus::User("order", serde_json::json!({})));
        shell.refresh_header();
        assert!(shell.funds_busy && !shell.market_busy);
        // Signed out: nothing is requested and the funds are hidden.
        let mut out = test_shell(Ws::Overview);
        out.cx.account = None;
        out.funds = Some(1.0);
        out.refresh_header();
        assert!(!out.market_busy && !out.funds_busy);
        assert!(!header_of(&mut out, 160).contains("avail"));
    }

    #[test]
    fn market_status_in_header() {
        let mut shell = test_shell(Ws::Overview);
        assert!(shell.nse_state().is_none());
        assert!(!header_of(&mut shell, 160).contains("NSE"), "no status yet: no item");
        let row = serde_json::json!({"exchange": "NSE", "sessionName": "amo", "bufferStartTime": "00:00", "bufferEndTime": "09:15", "amoStartTime": "15:45",
            "amoEndTime": "08:59", "marketCloseTime": "15:30", "isHoliday": "YES"});
        shell.market = Some(vec![row.as_object().cloned().unwrap_or_default()]);
        assert_eq!(shell.nse_state(), Some(market::status::State::Holiday));
        assert!(header_of(&mut shell, 160).contains("NSE holiday"));
    }

    #[test]
    fn shell_frame_at_160x45_and_100x30() {
        for ws in Ws::ALL {
            for (w, h) in [(160u16, 45u16), (100, 30), (80, 24)] {
                let s = frame_text(ws, w, h);
                let mut lines = s.lines();
                let head = lines.next().unwrap_or_default();
                assert!(head.starts_with(" pf    1 "), "{ws:?} {w}x{h}: {head:?}");
                assert!(s.contains("AB1234") || w < 140, "{ws:?} {w}x{h}\n{s}");
                assert!(s.lines().last().is_some_and(|l| l.contains("q  quit")), "{ws:?} {w}x{h}: footer\n{s}");
                assert!(s.lines().all(|l| l.chars().count() <= w as usize));
            }
        }
    }

    /// Live Overview: PF_SHOTS=<dir> cargo test live_overview -- --ignored --nocapture
    #[test]
    #[ignore]
    fn live_overview() {
        let Some(dir) = std::env::var_os("PF_SHOTS") else { return };
        let dir = std::path::PathBuf::from(dir);
        std::fs::create_dir_all(&dir).unwrap();
        crate::http::tls_provider_init();
        let g = GlobalArgs { json: false, profile: None, yes: false, dry_run: false, debug: false, quiet: true, no_color: false, timeout: 20 };
        let (bus_tx, bus_rx) = mpsc::channel::<Bus>();
        let mut cx = widgets::test_cx();
        cx.jobs = Jobs::start(&g, 4, bus_tx.clone());
        let mut shell = Shell::new(make_views(), cx, bus_tx, bus_rx);
        shell.body = Rect::new(0, 1, 160, 43);
        shell.check_session();
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(14) {
            while let Ok(m) = shell.bus_rx.try_recv() {
                shell.on_bus(m);
            }
            if shell.last_second.elapsed() >= Duration::from_secs(1) {
                shell.last_second = Instant::now();
                for v in shell.views.iter_mut() {
                    v.on_second(&mut shell.cx);
                }
                shell.refresh_header();
                shell.apply();
            }
            shell.cx.frame += 1;
            let _ = widgets::snapshot(160, 45, |f| shell.draw(f));
            std::thread::sleep(Duration::from_millis(40));
        }
        assert!(shell.cx.account.is_some(), "not signed in");
        for (w, h) in [(160u16, 45u16), (100, 30)] {
            let (bg, fg) = (shell.cx.theme.bg, shell.cx.theme.fg);
            std::fs::write(dir.join(format!("overview-{w}x{h}.html")), widgets::snapshot_html(w, h, bg, fg, |f| shell.draw(f))).unwrap();
            let txt = widgets::snapshot(w, h, |f| shell.draw(f));
            println!("{txt}");
            std::fs::write(dir.join(format!("overview-{w}x{h}.txt")), txt).unwrap();
        }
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
        let mut shell = Shell::new(make_views(), cx, bus_tx, bus_rx);
        shell.active = Ws::Market;
        shell.body = Rect::new(0, 1, 160, 43);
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
        for (ws, name, secs) in [
            (Ws::Overview, "0-overview", 10),
            (Ws::Chart, "2-chart", 8),
            (Ws::Chain, "3-chain", 10),
            (Ws::Portfolio, "4-portfolio", 6),
            (Ws::Orders, "5-orders", 6),
            (Ws::Ipo, "6-ipo", 6),
        ] {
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

    /// Screenshots for the README: live market data, but no personal data. The account shown is a demo one, funds are
    /// hidden, and only market screens are captured (no Overview, Portfolio, Orders, IPO applications or order ticket).
    /// Run with PF_DEMO_SHOTS=<dir> against a signed-in scratch POCKETFUL_CONFIG_DIR.
    #[test]
    #[ignore]
    fn demo_shots() {
        use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        let Some(dir) = std::env::var_os("PF_DEMO_SHOTS") else { return };
        let dir = std::path::PathBuf::from(dir);
        std::fs::create_dir_all(&dir).unwrap();
        crate::http::tls_provider_init();
        let g = GlobalArgs { json: false, profile: None, yes: false, dry_run: false, debug: false, quiet: true, no_color: false, timeout: 20 };
        let (bus_tx, bus_rx) = mpsc::channel::<Bus>();
        let mut cx = widgets::test_cx();
        cx.theme = Theme::default();
        cx.jobs = Jobs::start(&g, 4, bus_tx.clone());
        let mut shell = Shell::new(make_views(), cx, bus_tx, bus_rx);
        shell.body = Rect::new(0, 1, 160, 43);
        let demo = |shell: &mut Shell| {
            shell.cx.account = Some(Account { client_id: "AB1234".into(), name: "DEMO USER".into(), profile: "default".into(), read_only: true });
            shell.funds = None;
            shell.funds_at = Some(Instant::now());
            shell.funds_dirty = false;
        };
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
            demo(shell);
            let (bg, fg) = (shell.cx.theme.bg, shell.cx.theme.fg);
            let html = widgets::snapshot_html(160, 45, bg, fg, |f| shell.draw(f));
            let txt = widgets::snapshot(160, 45, |f| shell.draw(f));
            assert!(!txt.contains(&std::env::var("POCKETFUL_ID").unwrap_or_else(|_| "\u{0}".into())), "client id leaked in {name}");
            std::fs::write(dir.join(format!("{name}.html")), html).unwrap();
            std::fs::write(dir.join(format!("{name}.txt")), txt).unwrap();
        };
        let key = |shell: &mut Shell, c: KeyCode, m: KeyModifiers| {
            shell.on_key(KeyEvent::new(c, m));
            shell.apply();
        };
        shell.check_session();
        pump(&mut shell, 5);
        assert!(shell.cx.account.is_some(), "not signed in");
        demo(&mut shell);
        shell.switch(Ws::Market);
        pump(&mut shell, 10);
        shot(&mut shell, "1-market");
        for (ws, name, secs) in [(Ws::Chart, "2-chart", 8), (Ws::Chain, "3-chain", 12)] {
            shell.switch(ws);
            pump(&mut shell, secs);
            shot(&mut shell, name);
        }
        shell.switch(Ws::Market);
        key(&mut shell, KeyCode::Char('k'), KeyModifiers::CONTROL);
        for c in "bank".chars() {
            key(&mut shell, KeyCode::Char(c), KeyModifiers::NONE);
        }
        pump(&mut shell, 4);
        shot(&mut shell, "4-search");
        key(&mut shell, KeyCode::Esc, KeyModifiers::NONE);
        key(&mut shell, KeyCode::Char('?'), KeyModifiers::NONE);
        pump(&mut shell, 1);
        shot(&mut shell, "5-help");
        key(&mut shell, KeyCode::Esc, KeyModifiers::NONE);
        key(&mut shell, KeyCode::Char('t'), KeyModifiers::NONE);
        key(&mut shell, KeyCode::Down, KeyModifiers::NONE);
        pump(&mut shell, 1);
        shot(&mut shell, "6-themes");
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
        let mut shell = Shell::new(make_views(), cx, bus_tx, bus_rx);
        shell.active = Ws::Market;
        shell.body = Rect::new(0, 1, 120, 30);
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
        let mut shell = Shell::new(make_views(), cx, bus_tx, bus_rx);
        shell.active = Ws::Market;
        shell.body = Rect::new(0, 1, 160, 43);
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
