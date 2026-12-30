//! Sign-in screen shown when there is no valid session.
//!
//! One screen, two columns: a QR code on the left that loads and refreshes by itself, and a form on the right
//! (password or email code, then MPIN). Whichever finishes first signs in and the terminal opens. All of them follow
//! the request sequences of `pf login`:
//! - QR code: the websocket exchange of `qr::login`, split into short jobs (open, then poll) so the UI thread never
//!   blocks; the code is drawn with half-block characters on a white background so a phone can scan it.
//! - Client id (or email) + password + MPIN, including the "set a new MPIN" step.
//! - Email one-time code, then MPIN.
//!
//! Secrets live only in masked `Input`s (zeroed on drop and when taken), are moved into the job that sends them and are
//! wiped right after the request. Only the session token is stored, by `store_session` (same fields as `pf login`).

use crate::app::App;
use crate::config;
use crate::error::{Error, Result};
use crate::feed::{Msg, Ws};
use crate::http::Opts;
use crate::tui::core::{Cx, JobDone, Modal};
use crate::tui::palette::input::{Input, wipe};
use crate::tui::widgets::{centered, hint_line, modal_frame, spinner};
use crate::util::s;
use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Paragraph, Wrap};
use serde_json::{Value, json};
use std::time::{Duration, Instant};

pub(crate) const ID: &str = "login";
const PIN_QUESTION_ID: &str = "22";
const QR_TIMEOUT: Duration = Duration::from_secs(300);
const QR_REFRESH: Duration = Duration::from_secs(60);

pub fn open_login(cx: &mut Cx) {
    cx.open(Box::new(Login::new(cx)));
}

/* ------------------------------------------------------------------ protocol (runs in jobs) */

/// What comes after a successful credential step (password or OTP).
#[derive(Clone)]
struct Challenge {
    login_id: String,
    name: String,
    email: Option<String>,
    kind: ChallengeKind,
}

#[derive(Clone)]
enum ChallengeKind {
    Mpin { twofa_token: String, twofa_type: String },
    SetMpin { auth_token: String, twofa_type: String },
}

/// Mirrors `cmd_auth::after_credential`.
fn after_credential(data: &Value, fallback_id: &str, email: Option<String>) -> Result<Challenge> {
    if data.get("resetPassword").and_then(Value::as_bool) == Some(true) {
        return Err(Error::hinted("PasswordExpired", "Password expired", "quit and run `pf login --forgot-password`"));
    }
    let tf = data.get("twofa").cloned().unwrap_or(Value::Null);
    let mut login_id = s(data.get("loginId"));
    if login_id.is_empty() {
        login_id = fallback_id.to_string();
    }
    let login_id = login_id.to_ascii_uppercase();
    let name = s(data.get("name"));
    let mut twofa_type = s(tf.get("type"));
    if twofa_type.is_empty() {
        twofa_type = "PIN".into();
    }
    let kind = if data.get("resetTwoFa").and_then(Value::as_bool) == Some(true) {
        let t = s(data.get("authToken"));
        let t = t.strip_prefix("Bearer ").unwrap_or(&t).trim().to_string();
        ChallengeKind::SetMpin { auth_token: t, twofa_type }
    } else {
        let twofa_token = s(tf.get("twoFaToken"));
        if twofa_token.is_empty() {
            return Err(Error::other("ApiError", "Login did not return a 2FA challenge"));
        }
        ChallengeKind::Mpin { twofa_token, twofa_type }
    };
    Ok(Challenge { login_id, name, email, kind })
}

fn is_email(id: &str) -> bool {
    id.contains('@')
}

fn pending_id(id: &str) -> String {
    if is_email(id) { id.to_string() } else { id.to_ascii_uppercase() }
}

/// `getClientStatus` check shared by the password and OTP flows.
fn identify(app: &mut App, id: &str) -> Result<()> {
    let pending = pending_id(id);
    app.api().set_session(None, Some(pending.clone()));
    let mut q = Opts::default().q("_t", crate::util::now_ms());
    q = if is_email(id) { q.q("emailId", id) } else { q.q("clientId", &pending) };
    let status = app.api().get("v1/userDetails/getClientStatus", q)?;
    if crate::util::num(status.get("userStatus")) as i64 != 1 {
        return Err(Error::hinted("NotRegistered", format!("No active Pocketful account for {id}"), "check the id, or sign up in the Pocketful app"));
    }
    Ok(())
}

fn password_job(app: &mut App, id: String, mut password: String) -> Result<Challenge> {
    let r = (|| {
        identify(app, &id)?;
        let d = app.api().post_with("v2/authapis/login", &json!({"id": id, "secret": password}), Opts::login())?;
        after_credential(&d, &id, is_email(&id).then(|| id.clone()))
    })();
    wipe(&mut password);
    r
}

fn otp_send_job(app: &mut App, email: String) -> Result<Out> {
    identify(app, &email)?;
    let d = app.api().post_with("v3/authapis/loginByEmailOtp", &json!({"email": email}), Opts::login())?;
    let reference = s(d.get("referenceToken"));
    if reference.is_empty() {
        let alert = s(d.get("alert"));
        return Err(Error::other("ApiError", if alert.is_empty() { "Could not send the code".into() } else { alert }));
    }
    Ok(Out::OtpSent { reference, email })
}

fn otp_verify_job(app: &mut App, email: String, reference: String, mut otp: String) -> Result<Challenge> {
    let r = app
        .api()
        .post_with("v2/authapis/validateLoginOtp", &json!({"otp": otp, "referenceToken": reference}), Opts::login())
        .and_then(|d| after_credential(&d, &email, Some(email.clone())));
    wipe(&mut otp);
    r
}

fn mpin_job(app: &mut App, ch: Challenge, mut pin: String) -> Result<Out> {
    let ChallengeKind::Mpin { twofa_token, twofa_type } = &ch.kind else {
        wipe(&mut pin);
        return Err(Error::other("Internal", "no MPIN challenge"));
    };
    app.api().set_session(None, Some(ch.login_id.clone()));
    let body = json!({"loginId": ch.login_id, "twofa": [{"answer": pin, "questionId": PIN_QUESTION_ID}], "twofaToken": twofa_token, "deviceType": "mobile", "type": twofa_type});
    let d = app.api().post_with("v2/authapis/validateTwofa", &body, Opts::login());
    wipe(&mut pin);
    let d = d?;
    let t = s(d.get("authToken"));
    let t = t.strip_prefix("Bearer ").unwrap_or(&t).trim().to_string();
    if t.is_empty() {
        return Err(Error::other("ApiError", "Login failed (no token returned)"));
    }
    store_session(app, &t, &ch.login_id, &ch.name, ch.email.clone(), false)
}

fn set_mpin_job(app: &mut App, ch: Challenge, mut pin: String) -> Result<Out> {
    let ChallengeKind::SetMpin { auth_token, twofa_type } = &ch.kind else {
        wipe(&mut pin);
        return Err(Error::other("Internal", "no set-MPIN challenge"));
    };
    app.api().set_session(None, Some(ch.login_id.clone()));
    let opts = Opts { headers: vec![("Authorization".into(), format!("Bearer {auth_token}"))], ..Default::default() };
    let r = app.api().post_with("v1/authapis/setTwoFaPin", &json!({"loginId": ch.login_id, "pin": pin, "twoFaType": "PIN", "type": twofa_type}), opts);
    wipe(&mut pin);
    r?;
    store_session(app, auth_token, &ch.login_id, &ch.name, ch.email.clone(), false)
}

/// "Sign in read-only" chosen on the menu (`r`): the stored profile then refuses every order, like `pf login --read-only`.
static READ_ONLY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Same effect as `cmd_auth::finish_login`: profile fields, keyring / file token, config saved. No output.
fn store_session(app: &mut App, token: &str, client_id: &str, name: &str, email: Option<String>, validate: bool) -> Result<Out> {
    let no_device = if validate { crate::cmd_auth::check_qr_token(app, token, client_id)? } else { false };
    app.api().set_session(Some(token.to_string()), Some(client_id.to_string()));
    app.api().send_device.set(!no_device);
    let mut name = name.to_string();
    let mut email = email;
    if (name.is_empty() || email.is_none())
        && let Ok(p) = app.api().post("v1/user/profile/getProfile", &json!({"clientId": client_id}))
    {
        let p = p.get("profile").cloned().unwrap_or(p);
        if name.is_empty() {
            name = s(p.get("name"));
        }
        if email.is_none() {
            email = Some(s(p.get("emailId"))).filter(|e| !e.is_empty());
        }
    }
    let profile = app.profile.clone();
    let first_profile = app.cfg.profiles.values().all(|p| p.client_id.is_none());
    let p = app.cfg.profile_mut(&profile);
    p.client_id = Some(client_id.to_string());
    p.name = Some(name.clone()).filter(|n| !n.is_empty());
    p.email = email;
    p.logged_in_at = Some(crate::util::ist_datetime(crate::util::now_ms()));
    p.expired = false;
    p.no_device_id = no_device;
    if READ_ONLY.load(std::sync::atomic::Ordering::SeqCst) {
        p.read_only = true;
    }
    config::write_token(&profile, p, token);
    if first_profile {
        app.cfg.current = profile.clone();
    }
    app.cfg.save()?;
    Ok(Out::Signed { client_id: client_id.to_string(), name })
}

/* ------------------------------------------------------------------ QR protocol */

type Grid = Vec<Vec<bool>>;

struct Code {
    grid: Option<Grid>,
    png: Vec<u8>,
}

enum QrMsg {
    Approved { token: String, id: String },
    Connected,
    Code(Vec<u8>),
    Other,
}

/// Same decisions as `qr::login`: check for the approval token first, then CONNECTED, then a fresh code.
fn classify_qr(msg: &Value) -> QrMsg {
    let token = ["authToken", "token"].iter().map(|k| s(msg.get(*k))).find(|t| !t.is_empty());
    let id =
        ["clientId", "clientCode"].iter().map(|k| s(msg.get(*k))).find(|t| !t.is_empty()).or_else(|| token.as_deref().and_then(crate::qr::client_id_from_jwt));
    if let (Some(token), Some(id)) = (token, id) {
        crate::qr::note_approval(msg);
        let token = token.trim();
        let token = crate::qr::strip_bearer(token);
        return QrMsg::Approved { token, id: id.to_ascii_uppercase() };
    }
    if msg.get("connectionStatus").and_then(Value::as_str) == Some("CONNECTED") {
        return QrMsg::Connected;
    }
    let b64 = s(msg.get("qrCodeBase64"));
    if b64.is_empty() {
        return QrMsg::Other;
    }
    let b64 = b64.split_once("base64,").map(|(_, b)| b.to_string()).unwrap_or(b64);
    match crate::qr::b64_decode(&b64) {
        Some(bytes) => QrMsg::Code(bytes),
        None => QrMsg::Other,
    }
}

fn parse_frame(m: Msg) -> Option<Value> {
    let text = match m {
        Msg::Text(t) => t,
        Msg::Binary(b) => String::from_utf8_lossy(&b).into_owned(),
    };
    serde_json::from_str(&text).ok()
}

/// Grayscale threshold of a PNG: (width, height, dark pixels).
fn decode_png(bytes: &[u8]) -> Option<(usize, usize, Vec<bool>)> {
    let mut dec = png::Decoder::new(std::io::Cursor::new(bytes));
    dec.set_transformations(png::Transformations::normalize_to_color8());
    let mut reader = dec.read_info().ok()?;
    let mut buf = vec![0; reader.output_buffer_size()?];
    let info = reader.next_frame(&mut buf).ok()?;
    let (w, h) = (info.width as usize, info.height as usize);
    let ch = match info.color_type {
        png::ColorType::Grayscale => 1,
        png::ColorType::GrayscaleAlpha => 2,
        png::ColorType::Rgb => 3,
        png::ColorType::Rgba => 4,
        png::ColorType::Indexed => return None,
    };
    let stride = info.line_size;
    let mut dark = vec![false; w * h];
    for y in 0..h {
        for x in 0..w {
            let i = y * stride + x * ch;
            let p = buf.get(i..i + ch)?;
            let lum = if ch >= 3 { (u32::from(p[0]) * 3 + u32::from(p[1]) * 6 + u32::from(p[2])) / 10 } else { u32::from(p[0]) };
            let alpha = if ch == 2 {
                p[1]
            } else if ch == 4 {
                p[3]
            } else {
                255
            };
            dark[y * w + x] = alpha > 127 && lum < 128;
        }
    }
    Some((w, h, dark))
}

impl Code {
    fn from_png(png: Vec<u8>) -> Code {
        let grid = decode_png(&png).and_then(|(w, h, d)| crate::qr::modules(w, h, &d));
        Code { grid, png }
    }
}

enum Out {
    Challenge(Challenge),
    OtpSent { reference: String, email: String },
    Signed { client_id: String, name: String },
    QrOpen { ws: Ws, code: Code },
    QrPoll { ws: Ws, last_qr: Instant, code: Option<Code> },
}

/// Connect, wait for CONNECTED, ask for a code and return the first one.
fn qr_open_job(app: &mut App) -> Result<Out> {
    let url = app.qr_url();
    let mut ws = Ws::connect(&url, Duration::from_secs(15))?;
    let started = Instant::now();
    loop {
        if started.elapsed() > Duration::from_secs(25) {
            ws.close();
            return Err(Error::hinted("Timeout", "The QR service did not send a code", "press r to try again"));
        }
        let Some(msg) = ws.recv(Duration::from_millis(500))? else { continue };
        let Some(v) = parse_frame(msg) else { continue };
        match classify_qr(&v) {
            QrMsg::Connected => ws.send_text(r#"{"generateQR":true}"#)?,
            QrMsg::Code(png) => return Ok(Out::QrOpen { ws, code: Code::from_png(png) }),
            _ => {}
        }
    }
}

/// Wait up to ~2 s for the next frame: approval (stores the session), a fresh code, or nothing.
fn qr_poll_job(app: &mut App, mut ws: Ws, mut last_qr: Instant) -> Result<Out> {
    let started = Instant::now();
    while started.elapsed() < Duration::from_millis(2000) {
        // The server's code lifetime is not documented: ask for a new one every minute, like `pf login --qr`.
        if last_qr.elapsed() > QR_REFRESH {
            last_qr = Instant::now();
            ws.send_text(r#"{"generateQR":true}"#)?;
        }
        let Some(msg) = ws.recv(Duration::from_millis(500))? else { continue };
        let Some(v) = parse_frame(msg) else { continue };
        match classify_qr(&v) {
            QrMsg::Approved { token, id } => {
                ws.close();
                if id.contains('@') {
                    return Err(Error::other("GuestAccount", "This QR belongs to a guest account; trading login is not available for it."));
                }
                return store_session(app, &token, &id, "", None, true);
            }
            QrMsg::Connected => {
                ws.send_text(r#"{"generateQR":true}"#)?;
                last_qr = Instant::now();
            }
            QrMsg::Code(png) => return Ok(Out::QrPoll { ws, last_qr: Instant::now(), code: Some(Code::from_png(png)) }),
            QrMsg::Other => {}
        }
    }
    Ok(Out::QrPoll { ws, last_qr, code: None })
}

/* ------------------------------------------------------------------ the modal */

/// The right-hand side of the sign-in screen. The QR code on the left runs by itself the whole time, so whichever
/// way finishes first signs in.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Screen {
    Cred,
    Email,
    Otp,
    Mpin,
    SetMpin,
}

/// Module count assumed for layout until the first code arrives.
const QR_GUESS: usize = 33;
/// Width of the form column.
const FORM_W: u16 = 46;
/// Height of the form column (chips, intro, two fields, status, footnote).
const FORM_H: u16 = 19;

struct Login {
    screen: Screen,
    /// Right-side focus. On the first step 0 is the method switch (Password / Email code) and the fields follow.
    focus: usize,
    id: Input,
    password: Input,
    email: Input,
    otp: Input,
    mpin: Input,
    mpin2: Input,
    busy: Option<&'static str>,
    err: Option<(String, Option<String>)>,
    seq: u64,
    challenge: Option<Challenge>,
    otp_ref: Option<(String, String)>,
    // QR side: its own sequence, status and error, independent of the form.
    qseq: u64,
    qr_busy: bool,
    qr_err: Option<(String, Option<String>)>,
    ws: Option<Ws>,
    last_qr: Instant,
    qr_started: Instant,
    code: Option<Code>,
    saved_png: Option<std::path::PathBuf>,
    profile: String,
    // Hit areas from the last frame, for the mouse.
    chip_rects: [Rect; 2],
    field_rects: Vec<Rect>,
}

impl Drop for Login {
    fn drop(&mut self) {
        if let Some(mut ws) = self.ws.take() {
            ws.close();
        }
        if self.saved_png.is_some() {
            let _ = std::fs::remove_file(std::env::temp_dir().join("pocketful-login-qr.png"));
        }
    }
}

impl Login {
    /// Opens on the password form with the QR code already loading beside it.
    fn new(cx: &Cx) -> Login {
        let mut m = Login {
            screen: Screen::Cred,
            focus: 1,
            id: Input::new(),
            password: Input::masked(),
            email: Input::new(),
            otp: Input::masked(),
            mpin: Input::masked(),
            mpin2: Input::masked(),
            busy: None,
            err: None,
            seq: 0,
            challenge: None,
            otp_ref: None,
            qseq: 0,
            qr_busy: false,
            qr_err: None,
            ws: None,
            last_qr: Instant::now(),
            qr_started: Instant::now(),
            code: None,
            saved_png: None,
            profile: cx.g.profile.clone().unwrap_or_else(|| "default".into()),
            chip_rects: [Rect::ZERO; 2],
            field_rects: vec![],
        };
        m.start_qr(cx);
        m
    }

    /// Forget everything typed on the right and any pending form step; show `screen`. The QR side is untouched.
    fn reset_form(&mut self, screen: Screen) {
        self.seq += 1;
        self.busy = None;
        self.err = None;
        for i in [&mut self.id, &mut self.password, &mut self.email, &mut self.otp, &mut self.mpin, &mut self.mpin2] {
            i.clear();
        }
        self.challenge = None;
        self.otp_ref = None;
        self.screen = screen;
        self.focus = if self.has_chips() { 1 } else { 0 };
    }

    fn has_chips(&self) -> bool {
        matches!(self.screen, Screen::Cred | Screen::Email)
    }

    /// Switch between Password and Email code (first step only).
    fn set_method(&mut self, s: Screen) {
        if self.screen != s && self.has_chips() && self.busy.is_none() {
            self.reset_form(s);
        }
    }

    /// Esc: one step back on the right side.
    fn back(&mut self) {
        match self.screen {
            Screen::Otp => self.reset_form(Screen::Email),
            Screen::Mpin | Screen::SetMpin => self.reset_form(Screen::Cred),
            s if self.busy.is_some() => self.reset_form(s),
            _ => {}
        }
    }

    fn tag(&self, kind: &str) -> String {
        format!("{kind}:{}", self.seq)
    }

    fn fail(&mut self, e: &Error) {
        let hint = e.hint();
        self.err = Some((e.to_string(), hint));
    }

    /* ---- QR side */

    fn start_qr(&mut self, cx: &Cx) {
        self.qseq += 1;
        if let Some(mut ws) = self.ws.take() {
            ws.close();
        }
        self.code = None;
        self.qr_err = None;
        self.qr_busy = true;
        self.qr_started = Instant::now();
        cx.jobs.spawn(ID, format!("qro:{}", self.qseq), qr_open_job);
    }

    fn poll_qr(&mut self, cx: &Cx) {
        let Some(ws) = self.ws.take() else { return };
        let last = self.last_qr;
        self.qr_busy = true;
        cx.jobs.spawn(ID, format!("qrp:{}", self.qseq), move |app| qr_poll_job(app, ws, last));
    }

    /* ---- form side */

    fn submit_password(&mut self, cx: &Cx) {
        let id = self.id.value().trim().to_string();
        if id.is_empty() || self.password.is_empty() {
            self.err = Some(("Enter your client id (or email) and password".into(), None));
            return;
        }
        self.err = None;
        self.busy = Some("Signing in");
        let pw = self.password.take();
        cx.jobs.spawn(ID, self.tag("cred"), move |app| password_job(app, id, pw).map(Out::Challenge));
    }

    fn submit_email(&mut self, cx: &Cx) {
        let email = self.email.value().trim().to_string();
        if !is_email(&email) {
            self.err = Some(("Enter the email registered with Pocketful".into(), None));
            return;
        }
        self.err = None;
        self.busy = Some("Sending the code");
        cx.jobs.spawn(ID, self.tag("otps"), move |app| otp_send_job(app, email));
    }

    fn submit_otp(&mut self, cx: &Cx) {
        let Some((reference, email)) = self.otp_ref.clone() else { return };
        if self.otp.is_empty() {
            self.err = Some(("Enter the code from your email".into(), None));
            return;
        }
        self.err = None;
        self.busy = Some("Checking the code");
        let otp = self.otp.take();
        cx.jobs.spawn(ID, self.tag("otpv"), move |app| otp_verify_job(app, email, reference, otp).map(Out::Challenge));
    }

    fn submit_mpin(&mut self, cx: &Cx) {
        if self.mpin.is_empty() {
            self.err = Some(("Enter your MPIN".into(), None));
            return;
        }
        let Some(ch) = self.challenge.take() else { return };
        self.err = None;
        self.busy = Some("Checking your MPIN");
        let pin = self.mpin.take();
        // A rejected MPIN needs the challenge again, so keep a copy for the retry.
        self.challenge = Some(ch.clone());
        cx.jobs.spawn(ID, self.tag("mpin"), move |app| mpin_job(app, ch, pin));
    }

    fn submit_set_mpin(&mut self, cx: &Cx) {
        let a = self.mpin.value().to_string();
        let ok = a.len() == 4 && a.chars().all(|c| c.is_ascii_digit());
        if !ok {
            self.err = Some(("The MPIN must be 4 digits".into(), None));
            return;
        }
        if a != self.mpin2.value() {
            self.err = Some(("The MPINs do not match".into(), None));
            return;
        }
        let Some(ch) = self.challenge.take() else { return };
        self.err = None;
        self.busy = Some("Saving your new MPIN");
        let pin = self.mpin.take();
        self.mpin2.clear();
        cx.jobs.spawn(ID, self.tag("smpin"), move |app| set_mpin_job(app, ch, pin));
    }

    fn field_inputs(&mut self) -> Vec<&mut Input> {
        match self.screen {
            Screen::Cred => vec![&mut self.id, &mut self.password],
            Screen::Email => vec![&mut self.email],
            Screen::Otp => vec![&mut self.otp],
            Screen::Mpin => vec![&mut self.mpin],
            Screen::SetMpin => vec![&mut self.mpin, &mut self.mpin2],
        }
    }

    fn submit(&mut self, cx: &Cx) {
        match self.screen {
            Screen::Cred => self.submit_password(cx),
            Screen::Email => self.submit_email(cx),
            Screen::Otp => self.submit_otp(cx),
            Screen::Mpin => self.submit_mpin(cx),
            Screen::SetMpin => self.submit_set_mpin(cx),
        }
    }

    fn signed(&mut self, client_id: String, name: String, cx: &mut Cx) {
        let who = if name.is_empty() { client_id } else { format!("{name} ({client_id})") };
        cx.success(format!("Signed in as {who}"));
        cx.close_modal();
        cx.reload_session();
    }
}

impl Modal for Login {
    fn id(&self) -> &'static str {
        ID
    }

    fn on_key(&mut self, key: KeyEvent, cx: &mut Cx) {
        if key.modifiers.contains(KeyModifiers::CONTROL) {
            match key.code {
                KeyCode::Char('r') => {
                    READ_ONLY.fetch_xor(true, std::sync::atomic::Ordering::SeqCst);
                    return;
                }
                KeyCode::Char('n') => {
                    self.start_qr(cx);
                    return;
                }
                _ => {}
            }
        }
        if self.busy.is_some() {
            if key.code == KeyCode::Esc {
                self.back();
            }
            return;
        }
        let chips = usize::from(self.has_chips());
        let n = self.field_inputs().len() + chips;
        let on_chips = chips == 1 && self.focus == 0;
        match key.code {
            KeyCode::Esc => self.back(),
            KeyCode::Tab | KeyCode::Down => self.focus = (self.focus + 1) % n,
            KeyCode::BackTab | KeyCode::Up => self.focus = (self.focus + n - 1) % n,
            KeyCode::Left | KeyCode::Right | KeyCode::Char(' ') if on_chips => {
                let other = if self.screen == Screen::Cred { Screen::Email } else { Screen::Cred };
                self.set_method(other);
                self.focus = 0;
            }
            KeyCode::Enter if on_chips => self.focus = 1,
            KeyCode::Enter => {
                if self.focus + 1 < n {
                    self.focus += 1;
                } else {
                    self.submit(cx);
                }
            }
            _ if on_chips => {}
            _ => {
                let f = self.focus - chips;
                if let Some(i) = self.field_inputs().into_iter().nth(f)
                    && i.handle(key)
                {
                    self.err = None;
                }
            }
        }
    }

    fn on_mouse(&mut self, m: MouseEvent, _cx: &mut Cx) {
        if !matches!(m.kind, MouseEventKind::Down(MouseButton::Left)) || self.busy.is_some() {
            return;
        }
        let at = (m.column, m.row).into();
        if self.has_chips() {
            if self.chip_rects[0].contains(at) {
                self.set_method(Screen::Cred);
                return;
            }
            if self.chip_rects[1].contains(at) {
                self.set_method(Screen::Email);
                return;
            }
        }
        let chips = usize::from(self.has_chips());
        if let Some(i) = self.field_rects.iter().position(|r| r.contains(at)) {
            self.focus = i + chips;
        }
    }

    fn on_job(&mut self, done: JobDone, cx: &mut Cx) {
        let (kind, seq) = done.tag.split_once(':').map(|(k, n)| (k.to_string(), n.parse::<u64>().unwrap_or(u64::MAX))).unwrap_or_default();
        if kind == "qro" || kind == "qrp" {
            if seq != self.qseq {
                // Stale (a newer code was asked for): close any socket the job still holds.
                if let Ok(Out::QrOpen { mut ws, .. } | Out::QrPoll { mut ws, .. }) = done.take::<Out>() {
                    ws.close();
                }
                return;
            }
            self.qr_busy = false;
            match done.take::<Out>() {
                Err(e) => {
                    self.qr_err = Some((e.to_string(), Some("Ctrl-N for a new code".into())));
                }
                Ok(Out::QrOpen { ws, code }) => {
                    self.ws = Some(ws);
                    self.last_qr = Instant::now();
                    self.code = Some(code);
                    self.poll_qr(cx);
                }
                Ok(Out::QrPoll { mut ws, last_qr, code }) => {
                    self.last_qr = last_qr;
                    if let Some(c) = code {
                        self.code = Some(c);
                        self.saved_png = None;
                    }
                    if self.qr_started.elapsed() > QR_TIMEOUT {
                        ws.close();
                        self.qr_err = Some(("The QR code expired".into(), Some("Ctrl-N for a new one".into())));
                    } else {
                        self.ws = Some(ws);
                        self.poll_qr(cx);
                    }
                }
                Ok(Out::Signed { client_id, name }) => self.signed(client_id, name, cx),
                Ok(_) => {}
            }
            return;
        }
        if seq != self.seq {
            return;
        }
        self.busy = None;
        let out = match done.take::<Out>() {
            Ok(o) => o,
            Err(e) => {
                self.fail(&e);
                return;
            }
        };
        match out {
            Out::Challenge(ch) => {
                self.screen = if matches!(ch.kind, ChallengeKind::Mpin { .. }) { Screen::Mpin } else { Screen::SetMpin };
                self.challenge = Some(ch);
                self.focus = 0;
                self.err = None;
            }
            Out::OtpSent { reference, email } => {
                self.otp_ref = Some((reference, email));
                self.screen = Screen::Otp;
                self.focus = 0;
            }
            Out::Signed { client_id, name } => self.signed(client_id, name, cx),
            Out::QrOpen { mut ws, .. } | Out::QrPoll { mut ws, .. } => ws.close(),
        }
    }

    fn render(&mut self, f: &mut Frame, area: Rect, cx: &Cx) {
        let t = &cx.theme;
        let grid = match &self.code {
            Some(Code { grid: Some(g), .. }) => Some(g.clone()),
            _ => None,
        };
        let guess: Grid = vec![vec![false; QR_GUESS]; QR_GUESS];
        let sizing = grid.as_ref().unwrap_or(&guess);
        // Side by side when it fits: the largest quiet zone first.
        let mut side: Option<(usize, u16, u16)> = None;
        for quiet in [2usize, 1] {
            let (cols, rows) = qr_size(sizing, quiet);
            let w = 2 + 1 + cols + 3 + FORM_W + 1;
            let h = 2 + (rows + 4).max(FORM_H) + 3;
            if w <= area.width && h <= area.height {
                side = Some((quiet, w, h));
                break;
            }
        }
        let (w, h) = match side {
            Some((_, w, h)) => (w, h),
            None => ((FORM_W + 4).min(area.width), (FORM_H + 8).min(area.height)),
        };
        let r = centered(area, w, h);
        let title = if self.profile == "default" { "Sign in to Pocketful".to_string() } else { format!("Sign in to Pocketful · profile {}", self.profile) };
        let inner = modal_frame(f, r, t, &title);
        let [body, _, foot] = Layout::vertical([Constraint::Min(1), Constraint::Length(1), Constraint::Length(2)]).areas(inner);
        // Footer: read-only switch and keys.
        let ro = READ_ONLY.load(std::sync::atomic::Ordering::SeqCst);
        let foot_lines = vec![
            Line::from(vec![
                Span::styled(if ro { "[x] " } else { "[ ] " }, Style::new().fg(t.accent).add_modifier(Modifier::BOLD)),
                Span::styled("Read-only (Ctrl-R): view only, orders disabled", if ro { Style::new().fg(t.warn) } else { t.muted() }),
            ]),
            hint_line(t, &[("Tab", "next"), ("Enter", "continue"), ("Esc", "back"), ("Ctrl-N", "new QR"), ("Ctrl-C", "quit")]),
        ];
        f.render_widget(Paragraph::new(foot_lines), foot);
        match side {
            Some((quiet, _, _)) => {
                let (cols, _) = qr_size(sizing, quiet);
                let [left, _, mid, _, right] =
                    Layout::horizontal([Constraint::Length(cols), Constraint::Length(1), Constraint::Length(1), Constraint::Length(1), Constraint::Min(1)])
                        .areas(Rect { x: body.x + 1, width: body.width.saturating_sub(1), ..body });
                self.render_qr_side(f, left, grid.as_ref(), quiet, cx);
                let divider: Vec<Line> = (0..mid.height)
                    .map(|i| if i == mid.height / 2 { Line::from(Span::styled("or", t.faint())) } else { Line::from(Span::styled("│", t.faint())) })
                    .collect();
                f.render_widget(Paragraph::new(divider), Rect { x: mid.x.saturating_sub(0), width: 2.min(mid.width + 1), ..mid });
                self.render_form(f, right, cx);
            }
            None => {
                let [note, _, form] = Layout::vertical([Constraint::Length(3), Constraint::Length(1), Constraint::Min(1)]).areas(body);
                self.render_qr_note(f, note, grid.as_ref(), cx);
                self.render_form(f, form, cx);
            }
        }
    }
}

/* ------------------------------------------------------------------ drawing */

fn white() -> Color {
    Color::Rgb(255, 255, 255)
}
fn black() -> Color {
    Color::Rgb(0, 0, 0)
}

/// QR modules as half-block lines: black on white, `quiet` modules of white around it.
fn qr_lines(grid: &Grid, quiet: usize) -> Vec<Line<'static>> {
    let n = grid.iter().map(Vec::len).max().unwrap_or(0);
    let (sx, sy) = (n + 2 * quiet, grid.len() + 2 * quiet);
    let at = |r: usize, c: usize| -> bool { r >= quiet && c >= quiet && grid.get(r - quiet).and_then(|row| row.get(c - quiet)).copied().unwrap_or(false) };
    (0..sy)
        .step_by(2)
        .map(|r| {
            Line::from(
                (0..sx)
                    .map(|c| {
                        let (top, bot) = (at(r, c), at(r + 1, c));
                        Span::styled("▀", Style::new().fg(if top { black() } else { white() }).bg(if bot { black() } else { white() }))
                    })
                    .collect::<Vec<_>>(),
            )
        })
        .collect()
}

fn qr_size(grid: &Grid, quiet: usize) -> (u16, u16) {
    let n = grid.iter().map(Vec::len).max().unwrap_or(0);
    ((n + 2 * quiet) as u16, ((grid.len() + 2 * quiet).div_ceil(2)) as u16)
}

fn field(f: &mut Frame, area: Rect, label: &str, input: &Input, focused: bool, cx: &Cx) {
    let t = &cx.theme;
    if area.height < 2 {
        return;
    }
    let [l, v] = Layout::vertical([Constraint::Length(1), Constraint::Length(1)]).areas(area);
    f.render_widget(Paragraph::new(Span::styled(label.to_string(), if focused { t.accent() } else { t.muted() })), l);
    let mut spans = vec![Span::raw(" ")];
    spans.extend(input.spans((v.width as usize).saturating_sub(2), t, focused, ""));
    spans.push(Span::raw(" "));
    f.render_widget(Paragraph::new(Line::from(spans)).style(Style::new().bg(t.surface2).fg(t.fg)), v);
}

impl Login {
    fn status(&self, f: &mut Frame, area: Rect, cx: &Cx) {
        let t = &cx.theme;
        let mut lines = vec![];
        if let Some(b) = self.busy {
            lines.push(Line::from(Span::styled(format!("{} {b}...", spinner(cx.frame)), t.muted())));
        } else if let Some((e, h)) = &self.err {
            lines.push(Line::from(Span::styled(e.clone(), Style::new().fg(t.down))));
            if let Some(h) = h {
                lines.push(Line::from(Span::styled(h.clone(), t.muted())));
            }
        }
        f.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), area);
    }

    /// QR status lines (spinner, error, or waiting).
    fn qr_status_lines(&self, cx: &Cx) -> Vec<Line<'static>> {
        let t = &cx.theme;
        if let Some((e, h)) = &self.qr_err {
            let mut v = vec![Line::from(Span::styled(e.clone(), Style::new().fg(t.down)))];
            if let Some(h) = h {
                v.push(Line::from(Span::styled(h.clone(), t.muted())));
            }
            return v;
        }
        if self.code.is_none() {
            return vec![Line::from(Span::styled(format!("{} Getting a QR code...", spinner(cx.frame)), t.muted()))];
        }
        vec![
            Line::from(Span::styled(format!("{} Waiting for you to scan...", spinner(cx.frame)), t.muted())),
            Line::from(Span::styled("The code refreshes by itself.", t.faint())),
        ]
    }

    fn render_qr_side(&mut self, f: &mut Frame, area: Rect, grid: Option<&Grid>, quiet: usize, cx: &Cx) {
        let t = &cx.theme;
        let rows = grid.map(|g| qr_size(g, quiet).1).unwrap_or(0);
        let [title, qr, status] = Layout::vertical([Constraint::Length(2), Constraint::Length(rows.max(1)), Constraint::Min(1)]).areas(area);
        f.render_widget(
            Paragraph::new(vec![
                Line::from(Span::styled("Scan with the Pocketful app", t.bold())),
                Line::from(Span::styled("Fastest: no password needed", t.muted())),
            ]),
            title,
        );
        match grid {
            Some(g) if self.qr_err.is_none() => f.render_widget(Paragraph::new(qr_lines(g, quiet)), qr),
            _ => {}
        }
        let st = if grid.is_some() && self.qr_err.is_none() { status } else { qr.union(status) };
        f.render_widget(Paragraph::new(self.qr_status_lines(cx)).wrap(Wrap { trim: false }), st);
    }

    /// One-column layout: the window is too small for the code, so say how to get it.
    fn render_qr_note(&mut self, f: &mut Frame, area: Rect, grid: Option<&Grid>, cx: &Cx) {
        let t = &cx.theme;
        let mut lines = vec![];
        match (grid, &self.qr_err) {
            (Some(g), None) => {
                let (c, r) = qr_size(g, 1);
                lines.push(Line::from(Span::styled(
                    format!("Enlarge the window to {} x {} to scan a QR code here.", c + FORM_W + 10, (r + 9).max(FORM_H + 5)),
                    Style::new().fg(t.warn),
                )));
                if let Some(Code { png, .. }) = &self.code
                    && self.saved_png.is_none()
                {
                    let path = std::env::temp_dir().join("pocketful-login-qr.png");
                    if std::fs::write(&path, png).is_ok() {
                        self.saved_png = Some(path);
                    }
                }
                if let Some(p) = &self.saved_png {
                    lines.push(Line::from(vec![Span::styled("Or scan the image: ", t.muted()), Span::styled(p.display().to_string(), t.accent())]));
                }
            }
            _ => lines.extend(self.qr_status_lines(cx)),
        }
        f.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), area);
    }

    #[allow(clippy::type_complexity)]
    fn render_form(&mut self, f: &mut Frame, area: Rect, cx: &Cx) {
        let t = &cx.theme;
        let (intro, labels, footnote): (String, Vec<&str>, &str) = match self.screen {
            Screen::Cred => (
                "Use the id and password of your Pocketful account.".into(),
                vec!["Client id or email", "Password"],
                "Blocked? `pf login --unblock`. Forgot it? `pf login --forgot-password`.",
            ),
            Screen::Email => ("We will send a one-time code to your registered email.".into(), vec!["Registered email"], ""),
            Screen::Otp => (format!("Code sent to {}.", self.otp_ref.as_ref().map(|x| x.1.as_str()).unwrap_or("your email")), vec!["One-time code"], ""),
            Screen::Mpin => {
                let who = self
                    .challenge
                    .as_ref()
                    .map(|c| if c.name.is_empty() { c.login_id.clone() } else { format!("{} ({})", c.name, c.login_id) })
                    .unwrap_or_default();
                (format!("Signing in as {who}. Enter your MPIN."), vec!["MPIN"], "Forgot your MPIN? `pf login --forgot-mpin`.")
            }
            Screen::SetMpin => ("This account needs a new 4-digit MPIN before you can sign in.".into(), vec!["New MPIN", "Repeat MPIN"], ""),
        };
        let chips = self.has_chips();
        let mut cons = vec![Constraint::Length(if chips { 2 } else { 0 }), Constraint::Length(3)];
        cons.extend(labels.iter().map(|_| Constraint::Length(3)));
        cons.push(Constraint::Length(3));
        cons.push(Constraint::Min(0));
        let rects = Layout::vertical(cons).split(area);
        // Method switch.
        self.chip_rects = [Rect::ZERO; 2];
        if chips {
            let row = rects[0];
            let on_row = self.focus == 0;
            let mut x = row.x;
            let mut spans = vec![];
            for (i, (label, s)) in [(" Password ", Screen::Cred), (" Email code ", Screen::Email)].into_iter().enumerate() {
                let on = self.screen == s;
                let style = if on { Style::new().fg(t.on_accent).bg(t.accent).add_modifier(Modifier::BOLD) } else { t.muted() };
                let w = label.chars().count() as u16;
                self.chip_rects[i] = Rect { x, y: row.y, width: w.min(row.right().saturating_sub(x)), height: 1.min(row.height) };
                spans.push(Span::styled(label, style));
                spans.push(Span::raw("  "));
                x = x.saturating_add(w + 2);
            }
            if on_row {
                spans.push(Span::styled("← → to switch", t.faint()));
            }
            f.render_widget(Paragraph::new(Line::from(spans)), row);
        }
        f.render_widget(Paragraph::new(Span::styled(intro, t.muted())).wrap(Wrap { trim: false }), rects[1]);
        let off = usize::from(chips);
        let inputs: Vec<&Input> = match self.screen {
            Screen::Cred => vec![&self.id, &self.password],
            Screen::Email => vec![&self.email],
            Screen::Otp => vec![&self.otp],
            Screen::Mpin => vec![&self.mpin],
            Screen::SetMpin => vec![&self.mpin, &self.mpin2],
        };
        let mut field_rects = vec![];
        for (i, (label, input)) in labels.iter().zip(inputs).enumerate() {
            let r = rects[2 + i];
            field(f, r, label, input, i + off == self.focus, cx);
            field_rects.push(r);
        }
        self.field_rects = field_rects;
        let n = labels.len();
        self.status(f, rects[2 + n], cx);
        if !footnote.is_empty() {
            f.render_widget(Paragraph::new(Span::styled(footnote, t.faint())).wrap(Wrap { trim: false }), rects[3 + n]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::widgets::{snapshot, test_cx};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::crossterm::event::KeyModifiers;

    fn key(c: KeyCode) -> KeyEvent {
        KeyEvent::new(c, KeyModifiers::NONE)
    }
    fn type_str(m: &mut Login, cx: &mut Cx, s: &str) {
        for c in s.chars() {
            m.on_key(key(KeyCode::Char(c)), cx);
        }
    }
    fn done(tag: &str, out: Out) -> JobDone {
        JobDone { owner: ID, tag: tag.into(), result: Ok(Box::new(out)) }
    }

    /// Synthetic QR-like grid: three finder patterns plus a deterministic fill.
    #[allow(clippy::needless_range_loop)]
    fn fake_grid(n: usize) -> Grid {
        let mut g = vec![vec![false; n]; n];
        let mut seed = 12345u32;
        for r in 0..n {
            for c in 0..n {
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                g[r][c] = (seed >> 24) & 1 == 1;
            }
        }
        for (r0, c0) in [(0, 0), (0, n - 7), (n - 7, 0)] {
            for r in 0..7 {
                for c in 0..7 {
                    let ring = r == 0 || r == 6 || c == 0 || c == 6;
                    let core = (2..=4).contains(&r) && (2..=4).contains(&c);
                    g[r0 + r][c0 + c] = ring || core;
                }
            }
        }
        g
    }

    /// Text snapshot that understands the QR colours: black/black = '#', white/white = ' ', mixed = half blocks.
    fn qr_snapshot(w: u16, h: u16, draw: impl FnOnce(&mut Frame)) -> String {
        let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
        term.draw(draw).unwrap();
        let buf = term.backend().buffer().clone();
        let mut out = String::new();
        for y in 0..h {
            let mut line = String::new();
            for x in 0..w {
                let c = &buf[(x, y)];
                if c.symbol() == "▀" && matches!(c.fg, Color::Rgb(0 | 255, 0 | 255, 0 | 255)) && matches!(c.bg, Color::Rgb(0 | 255, 0 | 255, 0 | 255)) {
                    line.push(match (c.fg == black(), c.bg == black()) {
                        (true, true) => '█',
                        (true, false) => '▀',
                        (false, true) => '▄',
                        (false, false) => '·',
                    });
                } else {
                    line.push_str(c.symbol());
                }
            }
            out.push_str(line.trim_end());
            out.push('\n');
        }
        out
    }

    #[test]
    fn after_credential_cases() {
        let d = json!({"loginId": "ab123", "name": "Asha", "twofa": {"type": "PIN", "twoFaToken": "tok"}});
        let c = after_credential(&d, "x", None).unwrap();
        assert_eq!(c.login_id, "AB123");
        assert!(matches!(c.kind, ChallengeKind::Mpin { ref twofa_token, .. } if twofa_token == "tok"));
        let d = json!({"loginId": "AB123", "resetTwoFa": true, "authToken": "Bearer abc"});
        let c = after_credential(&d, "x", None).unwrap();
        assert!(matches!(c.kind, ChallengeKind::SetMpin { ref auth_token, .. } if auth_token == "abc"));
        let e = after_credential(&json!({"resetPassword": true}), "x", None).err().unwrap();
        assert!(e.to_string().contains("expired"));
        assert!(after_credential(&json!({"twofa": {}}), "x", None).is_err());
    }

    #[test]
    fn qr_messages() {
        assert!(matches!(classify_qr(&json!({"connectionStatus": "CONNECTED"})), QrMsg::Connected));
        assert!(matches!(classify_qr(&json!({"qrCodeBase64": "aGVsbG8="})), QrMsg::Code(b) if b == b"hello"));
        assert!(matches!(classify_qr(&json!({"qrCodeBase64": "data:image/png;base64,aGVsbG8="})), QrMsg::Code(_)));
        match classify_qr(&json!({"authToken": "Bearer tok", "clientId": "ab12", "qrCodeBase64": ""})) {
            QrMsg::Approved { token, id } => assert_eq!((token.as_str(), id.as_str()), ("tok", "AB12")),
            _ => panic!("expected approval"),
        }
        assert!(matches!(classify_qr(&json!({"hello": 1})), QrMsg::Other));
    }

    #[test]
    fn png_to_grid_round_trip() {
        let (n, m) = (29usize, 4usize);
        let g = fake_grid(n);
        let px = n * m;
        let mut data = vec![255u8; px * px];
        for r in 0..n {
            for c in 0..n {
                if g[r][c] {
                    for y in 0..m {
                        for x in 0..m {
                            data[(r * m + y) * px + c * m + x] = 0;
                        }
                    }
                }
            }
        }
        let mut bytes = vec![];
        {
            let mut enc = png::Encoder::new(&mut bytes, px as u32, px as u32);
            enc.set_color(png::ColorType::Grayscale);
            enc.set_depth(png::BitDepth::Eight);
            let mut w = enc.write_header().unwrap();
            w.write_image_data(&data).unwrap();
        }
        let code = Code::from_png(bytes);
        assert_eq!(code.grid.as_ref(), Some(&g));
    }

    #[test]
    fn form_flow_and_secret_handling() {
        let mut cx = test_cx();
        let mut m = Login::new(&cx);
        // Opens on the password form, on the id field, with the QR code already requested.
        assert_eq!((m.screen, m.focus, m.qseq, m.qr_busy), (Screen::Cred, 1, 1, true));
        type_str(&mut m, &mut cx, "ab123");
        m.on_key(key(KeyCode::Enter), &mut cx);
        assert_eq!(m.focus, 2);
        type_str(&mut m, &mut cx, "hunter2");
        // Empty id guard.
        m.id.clear();
        m.on_key(key(KeyCode::Enter), &mut cx);
        assert!(m.err.is_some() && m.busy.is_none());
        m.id.set("ab123");
        m.on_key(key(KeyCode::Enter), &mut cx);
        assert!(m.busy.is_some());
        assert!(m.password.is_empty(), "password was moved into the job");
        // Keys are ignored while busy except Esc, which cancels the form but leaves the QR code running.
        m.on_key(key(KeyCode::Esc), &mut cx);
        assert_eq!(m.screen, Screen::Cred);
        assert!(m.busy.is_none() && m.id.is_empty() && m.qr_busy);
        // Method switch: Shift-Tab to the chips, then an arrow.
        m.on_key(key(KeyCode::BackTab), &mut cx);
        assert_eq!(m.focus, 0);
        m.on_key(key(KeyCode::Right), &mut cx);
        assert_eq!(m.screen, Screen::Email);
        m.on_key(key(KeyCode::Enter), &mut cx);
        assert_eq!(m.focus, 1);
        // Ctrl-R toggles read-only; Ctrl-N asks for a new QR code.
        let ro = READ_ONLY.load(std::sync::atomic::Ordering::SeqCst);
        m.on_key(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::CONTROL), &mut cx);
        assert_ne!(ro, READ_ONLY.load(std::sync::atomic::Ordering::SeqCst));
        READ_ONLY.store(ro, std::sync::atomic::Ordering::SeqCst);
        m.on_key(KeyEvent::new(KeyCode::Char('n'), KeyModifiers::CONTROL), &mut cx);
        assert_eq!(m.qseq, 2);
        // A stale QR result is ignored; an error on the QR side leaves the form alone.
        m.on_job(JobDone { owner: ID, tag: "qro:1".into(), result: Err(Error::other("X", "old")) }, &mut cx);
        assert!(m.qr_err.is_none());
        m.on_job(JobDone { owner: ID, tag: "qro:2".into(), result: Err(Error::other("Timeout", "No code")) }, &mut cx);
        assert!(m.qr_err.is_some() && m.err.is_none() && m.screen == Screen::Email);
    }

    #[test]
    fn qr_approval_signs_in_from_the_form() {
        let mut cx = test_cx();
        let mut m = Login::new(&cx);
        m.screen = Screen::Mpin;
        m.on_job(done("qrp:1", Out::Signed { client_id: "AB123".into(), name: String::new() }), &mut cx);
        assert!(cx.req_close_modal && cx.req_session);
    }

    #[test]
    fn job_results_drive_screens() {
        let mut cx = test_cx();
        let mut m = Login::new(&cx);
        m.screen = Screen::Cred;
        m.seq = 3;
        m.busy = Some("Signing in");
        let ch = Challenge {
            login_id: "AB123".into(),
            name: "Asha".into(),
            email: None,
            kind: ChallengeKind::Mpin { twofa_token: "t".into(), twofa_type: "PIN".into() },
        };
        // Stale result is ignored.
        m.on_job(done("cred:2", Out::Challenge(ch)), &mut cx);
        assert_eq!(m.screen, Screen::Cred);
        let ch = Challenge {
            login_id: "AB123".into(),
            name: "Asha".into(),
            email: None,
            kind: ChallengeKind::Mpin { twofa_token: "t".into(), twofa_type: "PIN".into() },
        };
        m.on_job(done("cred:3", Out::Challenge(ch)), &mut cx);
        assert_eq!(m.screen, Screen::Mpin);
        // Error shows inline with its hint.
        m.busy = Some("x");
        m.on_job(
            JobDone {
                owner: ID,
                tag: "mpin:3".into(),
                result: Err(Error::Api { status: 400, code: Some("49001".into()), message: "Account blocked".into(), body: None, transport: None }),
            },
            &mut cx,
        );
        let (e, h) = m.err.clone().unwrap();
        assert_eq!(e, "Account blocked");
        assert!(h.unwrap().contains("--unblock"));
        // Success closes and reloads.
        m.on_job(done("mpin:3", Out::Signed { client_id: "AB123".into(), name: "Asha".into() }), &mut cx);
        assert!(cx.req_close_modal && cx.req_session);
    }

    #[test]
    fn set_mpin_validation() {
        let mut cx = test_cx();
        let mut m = Login::new(&cx);
        m.screen = Screen::SetMpin;
        m.focus = 0;
        m.challenge = Some(Challenge {
            login_id: "A".into(),
            name: String::new(),
            email: None,
            kind: ChallengeKind::SetMpin { auth_token: "x".into(), twofa_type: "PIN".into() },
        });
        type_str(&mut m, &mut cx, "12a4");
        m.on_key(key(KeyCode::Tab), &mut cx);
        type_str(&mut m, &mut cx, "12a4");
        m.on_key(key(KeyCode::Enter), &mut cx);
        assert_eq!(m.err.as_ref().map(|e| e.0.as_str()), Some("The MPIN must be 4 digits"));
        m.mpin.set("1234");
        m.mpin2.set("1235");
        m.on_key(key(KeyCode::Enter), &mut cx);
        assert_eq!(m.err.as_ref().map(|e| e.0.as_str()), Some("The MPINs do not match"));
        m.mpin2.set("1234");
        m.on_key(key(KeyCode::Enter), &mut cx);
        assert!(m.busy.is_some() && m.mpin.is_empty() && m.mpin2.is_empty());
    }

    #[test]
    fn snapshots() {
        let show = std::env::var_os("PF_SNAPSHOT").is_some();
        for (w, h) in [(120u16, 32u16), (80, 24)] {
            let mut cx = test_cx();
            cx.frame = 2;
            // First screen, QR code still loading.
            let mut m = Login::new(&cx);
            let s = snapshot(w, h, |f| m.render(f, f.area(), &cx));
            if show {
                println!("--- login start {w}x{h}\n{s}");
            }
            assert!(s.contains("Password") && s.contains("Email code") && s.contains("Getting a QR code"));
            // Password form with a typed secret: never shown.
            let mut m = Login::new(&cx);
            m.screen = Screen::Cred;
            m.id.set("AB1234");
            m.password.set("topsecret");
            m.focus = 1;
            m.err = Some(("Wrong password".into(), Some("account blocked: `pf login --unblock`".into())));
            let s = snapshot(w, h, |f| m.render(f, f.area(), &cx));
            if show {
                println!("--- login password {w}x{h}\n{s}");
            }
            assert!(s.contains("AB1234") && !s.contains("topsecret") && s.contains("Wrong password"));
            // MPIN.
            let mut m = Login::new(&cx);
            m.screen = Screen::Mpin;
            m.mpin.set("12");
            m.challenge = Some(Challenge {
                login_id: "AB1234".into(),
                name: "Asha Rao".into(),
                email: None,
                kind: ChallengeKind::Mpin { twofa_token: "t".into(), twofa_type: "PIN".into() },
            });
            let s = snapshot(w, h, |f| m.render(f, f.area(), &cx));
            if show {
                println!("--- login mpin {w}x{h}\n{s}");
            }
            assert!(s.contains("Asha Rao") && s.contains("••"));
        }
        // QR code beside the form when it fits (29 modules at 120x32).
        let cx = test_cx();
        let mut m = Login::new(&cx);
        m.code = Some(Code { grid: Some(fake_grid(29)), png: vec![] });
        let s = qr_snapshot(120, 32, |f| m.render(f, f.area(), &cx));
        if std::env::var_os("PF_SNAPSHOT").is_some() {
            println!("--- login qr 120x32\n{s}");
        }
        assert!(s.contains("Scan with the Pocketful app") && s.contains('█') && s.contains("Client id or email"));
        // Too small for the code: falls back to a message.
        let cx = test_cx();
        let mut m = Login::new(&cx);
        m.code = Some(Code { grid: Some(fake_grid(45)), png: vec![] });
        let s = snapshot(80, 24, |f| m.render(f, f.area(), &cx));
        if std::env::var_os("PF_SNAPSHOT").is_some() {
            println!("--- login qr too small\n{s}");
        }
        assert!(s.contains("Enlarge the window") && s.contains("Client id or email"));
        let _ = std::fs::remove_file(std::env::temp_dir().join("pocketful-login-qr.png"));
        // Tiny and huge never panic, on every screen.
        for screen in [Screen::Cred, Screen::Email, Screen::Otp, Screen::Mpin, Screen::SetMpin] {
            for (w, h) in [(10u16, 4u16), (250, 70), (1, 1), (80, 10)] {
                let cx = test_cx();
                let mut m = Login::new(&cx);
                m.screen = screen;
                m.code = Some(Code { grid: Some(fake_grid(29)), png: vec![] });
                let _ = snapshot(w, h, |f| m.render(f, f.area(), &cx));
            }
        }
    }
}
