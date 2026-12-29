//! The contract every screen and modal plugs into: the `View` and `Modal` traits, the shared context `Cx`,
//! background jobs, the live feed hub, toasts and the generic confirm dialog.
//!
//! Threading model
//! - The UI thread owns all view state and draws.
//! - `Jobs` runs blocking API calls on a small worker pool. Each worker owns its own `App` (App is !Send).
//!   A job's result comes back to the view or modal whose `id()` equals the job's `owner`, via `on_job`.
//! - The feed hub thread owns the websocket. Ticks are merged into `cx.ticks` (latest value per field) and every
//!   view gets `on_tick`; order / trade / position pushes go to every view's `on_user`.

use crate::app::App;
use crate::cli::GlobalArgs;
use crate::error::{Error, Result};
use crate::feed::{Feed, FeedMode, Frame as FeedFrame, Tick};
use crate::instruments::Instrument;
use crate::tui::theme::Theme;
use ratatui::Frame;
use ratatui::crossterm::event::{KeyEvent, MouseEvent};
use ratatui::layout::Rect;
use serde_json::Value;
use std::any::Any;
use std::collections::HashMap;
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/* ------------------------------------------------------------------ workspaces */

#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub enum Ws {
    Overview,
    Market,
    Chart,
    Chain,
    Portfolio,
    Orders,
    Ipo,
}
impl Ws {
    /// Tab order. Keys 1..=N follow it. To add a workspace: add a variant, list it here, give it labels, and push its
    /// view in `tui::make_views` at the same position.
    pub const ALL: [Ws; 7] = [Ws::Overview, Ws::Market, Ws::Chart, Ws::Chain, Ws::Portfolio, Ws::Orders, Ws::Ipo];
    pub fn label(self) -> &'static str {
        match self {
            Ws::Overview => "Overview",
            Ws::Market => "Market",
            Ws::Chart => "Chart",
            Ws::Chain => "Option chain",
            Ws::Portfolio => "Portfolio",
            Ws::Orders => "Orders",
            Ws::Ipo => "IPO",
        }
    }
    /// Label for narrow headers.
    pub fn short_label(self) -> &'static str {
        match self {
            Ws::Chain => "Chain",
            w => w.label(),
        }
    }
    pub fn index(self) -> usize {
        Ws::ALL.iter().position(|w| *w == self).unwrap_or(0)
    }
    /// The workspace on key `1`..: `n` is the 1-based number.
    pub fn from_number(n: usize) -> Option<Ws> {
        n.checked_sub(1).and_then(|i| Ws::ALL.get(i)).copied()
    }
}

/* ------------------------------------------------------------------ events */

/// What a background job hands back. Downcast with `done.take::<T>()`.
pub struct JobDone {
    pub owner: &'static str,
    pub tag: String,
    pub result: std::result::Result<Box<dyn Any + Send>, Error>,
}
impl JobDone {
    /// Ok(value) when the job succeeded and returned a `T`.
    pub fn take<T: 'static>(self) -> std::result::Result<T, Error> {
        match self.result {
            Ok(b) => b.downcast::<T>().map(|b| *b).map_err(|_| Error::other("Internal", format!("job {} returned an unexpected type", self.tag))),
            Err(e) => Err(e),
        }
    }
}

pub enum Bus {
    Job(JobDone),
    Tick(Box<Tick>),
    /// "order" | "trade" | "position" push from the feed.
    User(&'static str, Value),
    FeedState(FeedState),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FeedState {
    Off,
    Connecting,
    Live,
    Down,
}

/* ------------------------------------------------------------------ jobs */

type JobFn = Box<dyn FnOnce(&mut App) -> std::result::Result<Box<dyn Any + Send>, Error> + Send>;
struct Job {
    owner: &'static str,
    tag: String,
    f: JobFn,
}

/// Worker pool for blocking API calls.
#[derive(Clone)]
pub struct Jobs {
    tx: Sender<Job>,
    pub inflight: Arc<Mutex<usize>>,
    /// Bumped when the session may have changed (sign-in / sign-out): workers rebuild their `App`.
    epoch: Arc<std::sync::atomic::AtomicU64>,
}

impl Jobs {
    pub fn start(g: &GlobalArgs, workers: usize, bus: Sender<Bus>) -> Jobs {
        // Create (and save) the profile's device id once, before any worker loads the config: otherwise each
        // worker would invent its own, and multi-step sign-in fails across workers ("Invalid session").
        if let Ok(mut a) = App::new(quiet(g)) {
            let _ = a.api();
        }
        let (tx, rx) = mpsc::channel::<Job>();
        let rx = Arc::new(Mutex::new(rx));
        let inflight = Arc::new(Mutex::new(0usize));
        let epoch = Arc::new(std::sync::atomic::AtomicU64::new(0));
        for _ in 0..workers.max(1) {
            let epoch = epoch.clone();
            let rx = rx.clone();
            let bus = bus.clone();
            let inflight = inflight.clone();
            let g = quiet(g);
            std::thread::spawn(move || {
                let mut seen = epoch.load(std::sync::atomic::Ordering::SeqCst);
                let mut app = match App::new(g.clone()) {
                    Ok(a) => a,
                    Err(_) => return,
                };
                loop {
                    let job = match rx.lock().ok().and_then(|r| r.recv().ok()) {
                        Some(j) => j,
                        None => return,
                    };
                    let now = epoch.load(std::sync::atomic::Ordering::SeqCst);
                    if now != seen {
                        seen = now;
                        if let Ok(a) = App::new(g.clone()) {
                            app = a;
                        }
                    }
                    let result = (job.f)(&mut app);
                    app.finish();
                    if let Ok(mut n) = inflight.lock() {
                        *n = n.saturating_sub(1);
                    }
                    if bus.send(Bus::Job(JobDone { owner: job.owner, tag: job.tag, result })).is_err() {
                        return;
                    }
                }
            });
        }
        Jobs { tx, inflight, epoch }
    }

    /// Make every worker reload config and session before its next job.
    pub fn reset_sessions(&self) {
        self.epoch.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }

    /// Run `f` on a worker. The result reaches the view / modal whose `id()` is `owner`, through `on_job`.
    pub fn spawn<T, F>(&self, owner: &'static str, tag: impl Into<String>, f: F)
    where
        T: Send + 'static,
        F: FnOnce(&mut App) -> Result<T> + Send + 'static,
    {
        if let Ok(mut n) = self.inflight.lock() {
            *n += 1;
        }
        let f: JobFn = Box::new(move |app| f(app).map(|v| Box::new(v) as Box<dyn Any + Send>));
        let _ = self.tx.send(Job { owner, tag: tag.into(), f });
    }

    /// A pool with no workers: jobs are dropped (tests).
    #[cfg(test)]
    pub fn null() -> Jobs {
        let (tx, _rx) = mpsc::channel::<Job>();
        Jobs { tx, inflight: Arc::new(Mutex::new(0)), epoch: Default::default() }
    }

    pub fn busy(&self) -> bool {
        self.inflight.lock().map(|n| *n > 0).unwrap_or(false)
    }
}

/// Workers never print: the TUI owns the screen.
fn quiet(g: &GlobalArgs) -> GlobalArgs {
    let mut g = g.clone();
    g.quiet = true;
    g.json = false;
    g.yes = false;
    g.dry_run = false;
    g.debug = false;
    g
}

/* ------------------------------------------------------------------ feed hub */

enum FeedCmd {
    Sub(u8, u32, FeedMode),
    User,
}

#[derive(Clone)]
pub struct FeedCtl {
    tx: Option<Sender<FeedCmd>>,
}

impl FeedCtl {
    pub fn off() -> FeedCtl {
        FeedCtl { tx: None }
    }
    /// Start the websocket thread for a signed-in session.
    pub fn start(host: &str, client_id: &str, token: &str, bus: Sender<Bus>) -> FeedCtl {
        let (tx, rx) = mpsc::channel::<FeedCmd>();
        let mut feed = Feed::new(host, client_id, token, false);
        std::thread::spawn(move || {
            let _ = bus.send(Bus::FeedState(FeedState::Connecting));
            let mut live = false;
            let mut reconnects = 0;
            loop {
                loop {
                    match rx.try_recv() {
                        Ok(FeedCmd::Sub(ex, tok, mode)) => {
                            let _ = feed.subscribe(ex, tok, mode);
                        }
                        Ok(FeedCmd::User) => {
                            let _ = feed.subscribe_user();
                        }
                        Err(mpsc::TryRecvError::Empty) => break,
                        Err(mpsc::TryRecvError::Disconnected) => {
                            feed.close();
                            return;
                        }
                    }
                }
                let frame = feed.next(Duration::from_millis(100));
                if feed.reconnects != reconnects || (!live && frame.is_some()) {
                    reconnects = feed.reconnects;
                    live = true;
                    let _ = bus.send(Bus::FeedState(FeedState::Live));
                } else if live && !feed.is_connected() {
                    live = false;
                    let _ = bus.send(Bus::FeedState(FeedState::Down));
                }
                let sent = match frame {
                    Some(FeedFrame::Tick(t)) => bus.send(Bus::Tick(Box::new(t))),
                    Some(FeedFrame::User(kind, v)) => bus.send(Bus::User(kind, v)),
                    None => Ok(()),
                };
                if sent.is_err() {
                    feed.close();
                    return;
                }
            }
        });
        let ctl = FeedCtl { tx: Some(tx) };
        ctl.user();
        ctl
    }
    pub fn is_on(&self) -> bool {
        self.tx.is_some()
    }
    /// Subscribe (idempotent). Use `FeedMode::SnapQuote` for depth, `Greek` for option greeks, else `MarketData`.
    pub fn sub(&self, exchange: u8, token: u64, mode: FeedMode) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(FeedCmd::Sub(exchange, token as u32, mode));
        }
    }
    pub fn sub_inst(&self, i: &Instrument, mode: FeedMode) {
        self.sub(i.exchange, i.token, mode);
    }
    fn user(&self) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(FeedCmd::User);
        }
    }
}

/// Merge a partial tick into the latest-known one (each feed mode carries a subset of fields).
pub fn merge_tick(into: &mut Tick, t: &Tick) {
    macro_rules! m {
        ($($f:ident),*) => { $( if t.$f.is_some() { into.$f = t.$f; } )* };
    }
    m!(
        ltp,
        change,
        prev_close,
        open,
        high,
        low,
        volume,
        last_qty,
        avg_price,
        bid,
        ask,
        total_buy_qty,
        total_sell_qty,
        oi,
        oi_change,
        high52,
        low52,
        lower_circuit,
        upper_circuit,
        delta,
        gamma,
        theta,
        vega,
        iv
    );
    if !t.bids.is_empty() {
        into.bids = t.bids.clone();
    }
    if !t.asks.is_empty() {
        into.asks = t.asks.clone();
    }
    into.time = into.time.max(t.time);
}

/* ------------------------------------------------------------------ toasts */

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Level {
    Info,
    Success,
    Warn,
    Error,
}

pub struct Toast {
    pub level: Level,
    pub text: String,
    pub at: Instant,
}

/* ------------------------------------------------------------------ account */

#[derive(Clone, Debug, Default)]
pub struct Account {
    pub client_id: String,
    pub name: String,
    pub profile: String,
    pub read_only: bool,
}

/* ------------------------------------------------------------------ context */

/// Shared state handed to every view and modal.
pub struct Cx {
    pub theme: Theme,
    pub jobs: Jobs,
    pub feed: FeedCtl,
    pub feed_state: FeedState,
    /// Latest merged tick per (exchange, token).
    pub ticks: HashMap<(u8, u32), Tick>,
    /// When the last tick arrived (or the feed went live). Drives the header's "idle" hint.
    pub last_tick: Option<std::time::Instant>,
    /// Signed-in account (None until the session check finishes, or when signed out).
    pub account: Option<Account>,
    /// Profile is read-only: every write UI must refuse up front and say so.
    pub read_only: bool,
    pub g: GlobalArgs,
    pub toasts: Vec<Toast>,
    /// Frame counter (for spinners / blinking).
    pub frame: u64,
    // Requests the shell acts on after the current callback returns.
    pub(crate) req_modal: Option<Box<dyn Modal>>,
    pub(crate) req_close_modal: bool,
    pub(crate) req_goto: Option<(Ws, Option<Instrument>)>,
    pub(crate) req_quit: bool,
    pub(crate) req_session: bool,
    pub(crate) req_theme: Option<String>,
}

impl Cx {
    pub fn tick(&self, exchange: u8, token: u64) -> Option<&Tick> {
        self.ticks.get(&(exchange, token as u32))
    }
    pub fn tick_of(&self, i: &Instrument) -> Option<&Tick> {
        self.tick(i.exchange, i.token)
    }
    /// Live LTP for an instrument when the feed has one.
    pub fn ltp(&self, i: &Instrument) -> Option<f64> {
        self.tick_of(i).and_then(|t| t.ltp)
    }
    pub fn toast(&mut self, level: Level, text: impl Into<String>) {
        self.toasts.push(Toast { level, text: text.into(), at: Instant::now() });
        if self.toasts.len() > 4 {
            self.toasts.remove(0);
        }
    }
    pub fn info(&mut self, t: impl Into<String>) {
        self.toast(Level::Info, t)
    }
    pub fn success(&mut self, t: impl Into<String>) {
        self.toast(Level::Success, t)
    }
    pub fn warn(&mut self, t: impl Into<String>) {
        self.toast(Level::Warn, t)
    }
    /// Toast an error with its hint.
    pub fn err(&mut self, e: &Error) {
        let mut s = e.to_string();
        if let Some(h) = e.hint() {
            s.push_str(" · ");
            s.push_str(&h);
        }
        self.toast(Level::Error, s);
    }
    /// Open a modal on top of everything (replaces any open modal).
    pub fn open(&mut self, m: Box<dyn Modal>) {
        self.req_modal = Some(m);
    }
    /// Close the current modal (call from inside a modal).
    pub fn close_modal(&mut self) {
        self.req_close_modal = true;
    }
    /// Switch workspace, optionally focusing an instrument there (chart / chain of X).
    pub fn goto(&mut self, ws: Ws, inst: Option<Instrument>) {
        self.req_goto = Some((ws, inst));
    }
    pub fn quit(&mut self) {
        self.req_quit = true;
    }
    /// Re-check the session (after login / logout) and restart the feed.
    pub fn reload_session(&mut self) {
        self.req_session = true;
    }
    pub fn set_theme(&mut self, name: &str) {
        self.req_theme = Some(name.to_string());
    }
    /// Open the order ticket for an instrument. side 1 = buy, -1 = sell.
    pub fn ticket(&mut self, inst: Instrument, side: i8) {
        if self.read_only {
            let profile = self.account.as_ref().map(|a| a.profile.clone()).unwrap_or_else(|| "default".into());
            self.warn(format!("Profile '{profile}' is read-only: orders are disabled (pf profile set {profile} --read-only false)"));
            return;
        }
        self.open(Box::new(crate::tui::ticket::Ticket::new(inst, side, self)));
    }
    /// Ask before running a write. `on_yes` runs on the UI thread (spawn the job from there).
    pub fn confirm(&mut self, title: impl Into<String>, lines: Vec<String>, danger: bool, on_yes: impl FnOnce(&mut Cx) + 'static) {
        if self.read_only {
            self.warn("Profile is read-only: nothing was sent");
            return;
        }
        self.open(Box::new(Confirm { title: title.into(), lines, danger, on_yes: Some(Box::new(on_yes)), yes_focused: false }));
    }
}

/* ------------------------------------------------------------------ traits */

/// One workspace screen.
pub trait View {
    /// Stable id; job results with `owner == id()` come back to this view.
    fn id(&self) -> &'static str;
    /// Called every time the workspace becomes active (first time: load data).
    fn on_show(&mut self, _cx: &mut Cx) {}
    /// Focus an instrument (from `cx.goto(ws, Some(inst))`, the palette, or another screen).
    fn focus(&mut self, _inst: Instrument, _cx: &mut Cx) {}
    /// Session became available (or changed). Load or reload account data here.
    fn on_session(&mut self, _cx: &mut Cx) {}
    /// Return true when the key was used. Unused keys fall through to global shortcuts.
    fn on_key(&mut self, _key: KeyEvent, _cx: &mut Cx) -> bool {
        false
    }
    /// True while a text field has focus: the view then gets every key before global shortcuts (except Ctrl-C).
    fn captures_input(&self) -> bool {
        false
    }
    fn on_mouse(&mut self, _m: MouseEvent, _area: Rect, _cx: &mut Cx) -> bool {
        false
    }
    fn on_job(&mut self, _done: JobDone, _cx: &mut Cx) {}
    /// A merged tick arrived (already in `cx.ticks`). Called on every view, active or not.
    fn on_tick(&mut self, _exchange: u8, _token: u32, _cx: &mut Cx) {}
    /// Order / trade / position push. Called on every view, active or not.
    fn on_user(&mut self, _kind: &str, _payload: &Value, _cx: &mut Cx) {}
    /// Periodic (~1 s) hook for polling refreshes.
    fn on_second(&mut self, _cx: &mut Cx) {}
    fn render(&mut self, f: &mut Frame, area: Rect, cx: &Cx);
    /// Instrument under the cursor (b / s / c / o act on it from anywhere).
    fn selected(&self) -> Option<Instrument> {
        None
    }
    /// Key hints for the status bar: (key, action).
    fn hints(&self) -> Vec<(&'static str, &'static str)> {
        vec![]
    }
}

/// A dialog drawn over the workspace. It gets every key while open.
pub trait Modal {
    fn id(&self) -> &'static str;
    /// Return false to let the shell close the modal on Esc. Call `cx.close_modal()` to close it yourself.
    fn on_key(&mut self, key: KeyEvent, cx: &mut Cx);
    fn on_mouse(&mut self, _m: MouseEvent, _cx: &mut Cx) {}
    fn on_job(&mut self, _done: JobDone, _cx: &mut Cx) {}
    fn on_tick(&mut self, _exchange: u8, _token: u32, _cx: &mut Cx) {}
    fn on_user(&mut self, _kind: &str, _payload: &Value, _cx: &mut Cx) {}
    /// `area` is the whole screen; draw your own centered box (see `widgets::centered`) and `Clear` under it.
    fn render(&mut self, f: &mut Frame, area: Rect, cx: &Cx);
}

/* ------------------------------------------------------------------ confirm dialog */

type OnYes = Box<dyn FnOnce(&mut Cx)>;

pub struct Confirm {
    title: String,
    lines: Vec<String>,
    danger: bool,
    on_yes: Option<OnYes>,
    yes_focused: bool,
}

impl Modal for Confirm {
    fn id(&self) -> &'static str {
        "confirm"
    }
    fn on_key(&mut self, key: KeyEvent, cx: &mut Cx) {
        use ratatui::crossterm::event::KeyCode::*;
        match key.code {
            Char('y') | Char('Y') => self.accept(cx),
            Enter if self.yes_focused => self.accept(cx),
            Left | Right | Tab | BackTab | Char('h') | Char('l') => self.yes_focused = !self.yes_focused,
            Enter | Esc | Char('n') | Char('N') | Char('q') => cx.close_modal(),
            _ => {}
        }
    }
    fn render(&mut self, f: &mut Frame, area: Rect, cx: &Cx) {
        crate::tui::widgets::confirm_box(f, area, cx, &self.title, &self.lines, self.danger, self.yes_focused);
    }
}

impl Confirm {
    fn accept(&mut self, cx: &mut Cx) {
        cx.close_modal();
        if let Some(f) = self.on_yes.take() {
            f(cx);
        }
    }
}
