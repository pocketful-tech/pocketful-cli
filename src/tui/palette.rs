//! Command palette (instrument search + commands), help overlay and theme picker.
//!
//! The palette is one input: type to search instruments (debounced, in a job) and to filter commands.
//! Enter focuses an instrument in Market; Ctrl-G / Alt-c chart, Ctrl-O option chain, Ctrl-B / Ctrl-S buy / sell.

mod help;
pub(crate) mod input;
mod themes;

use crate::app::App;
use crate::error::Result;
use crate::instruments::{Instrument, index_alias};
use crate::tui::core::{Cx, JobDone, Modal, Ws};
use crate::tui::theme::Theme;
use crate::tui::widgets::{centered, hint_line, modal_frame, spinner};
use input::Input;
use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseEvent, MouseEventKind};
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use std::sync::Mutex;
use std::time::{Duration, Instant};

pub use help::open_help;
pub use themes::{open_themes, saved_theme};

const ID: &str = "palette";
const DEBOUNCE: Duration = Duration::from_millis(250);
const SCOPE: &str = "NSE,BSE,NFO,BFO,MCX";
const MAX_RESULTS: usize = 40;

/// Searches the user acted on, newest first (kept for the session).
static RECENT: Mutex<Vec<String>> = Mutex::new(Vec::new());

fn recents() -> Vec<String> {
    RECENT.lock().map(|r| r.clone()).unwrap_or_default()
}
fn push_recent(q: &str) {
    let q = q.trim();
    if q.is_empty() {
        return;
    }
    if let Ok(mut r) = RECENT.lock() {
        r.retain(|x| !x.eq_ignore_ascii_case(q));
        r.insert(0, q.to_string());
        r.truncate(8);
    }
}

pub fn open_palette(cx: &mut Cx) {
    cx.open(Box::new(Palette::new()));
}

/* ------------------------------------------------------------------ commands */

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Cmd {
    Go(Ws),
    Theme(&'static str),
    ThemePicker,
    Reload,
    SignIn,
    SignOut,
    Quit,
}

#[derive(Clone, Debug)]
pub(crate) struct Command {
    pub label: String,
    pub hint: String,
    pub cmd: Cmd,
}

pub(crate) fn all_commands() -> Vec<Command> {
    let mut v = vec![];
    for (i, ws) in Ws::ALL.iter().enumerate() {
        v.push(Command { label: format!("Go to {}", ws.label()), hint: format!("{}", i + 1), cmd: Cmd::Go(*ws) });
    }
    for t in Theme::all() {
        v.push(Command { label: format!("Theme: {}", t.name), hint: String::new(), cmd: Cmd::Theme(t.name) });
    }
    v.push(Command { label: "Choose theme...".into(), hint: "t".into(), cmd: Cmd::ThemePicker });
    v.push(Command { label: "Reload session".into(), hint: String::new(), cmd: Cmd::Reload });
    v.push(Command { label: "Sign in".into(), hint: String::new(), cmd: Cmd::SignIn });
    v.push(Command { label: "Sign out".into(), hint: "L".into(), cmd: Cmd::SignOut });
    v.push(Command { label: "Quit".into(), hint: "q".into(), cmd: Cmd::Quit });
    v
}

/// Match score of `query` against `text` (case-insensitive, every whitespace-separated word must match).
/// Substrings score 160+ (more at word starts); loose subsequences (3+ letters, tight span) score below 100.
pub(crate) fn fuzzy(query: &str, text: &str) -> Option<i32> {
    let text: Vec<char> = text.to_lowercase().chars().collect();
    let mut total = 0;
    let mut any = false;
    for word in query.to_lowercase().split_whitespace() {
        any = true;
        let w: Vec<char> = word.chars().collect();
        total += fuzzy_word(&w, &text)?;
    }
    any.then_some(total)
}

fn fuzzy_word(w: &[char], text: &[char]) -> Option<i32> {
    if w.is_empty() || w.len() > text.len() {
        return None;
    }
    // Substring.
    let mut best: Option<i32> = None;
    for s in 0..=(text.len() - w.len()) {
        if text[s..s + w.len()] == *w {
            let word_start = s == 0 || !text[s - 1].is_alphanumeric();
            let score = 200 + if word_start { 40 } else { 0 } + if s == 0 { 20 } else { 0 } - s as i32;
            best = Some(best.map_or(score, |b| b.max(score)));
        }
    }
    if best.is_some() {
        return best;
    }
    if w.len() < 3 {
        return None;
    }
    // Subsequence with a tight span.
    let mut ti = 0;
    let mut first = None;
    let mut last = 0;
    for c in w {
        while ti < text.len() && text[ti] != *c {
            ti += 1;
        }
        if ti == text.len() {
            return None;
        }
        first.get_or_insert(ti);
        last = ti;
        ti += 1;
    }
    let span = (last - first.unwrap_or(0) + 1) as i32;
    (span <= 3 * w.len() as i32).then_some(60 - span)
}

/// Commands matching `query`, best first, split into (strong substring matches, weak subsequence matches).
pub(crate) fn match_commands(query: &str) -> (Vec<Command>, Vec<Command>) {
    let mut scored: Vec<(i32, usize, Command)> =
        all_commands().into_iter().enumerate().filter_map(|(i, c)| fuzzy(query, &c.label).map(|s| (s, i, c))).collect();
    scored.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    let (strong, weak): (Vec<_>, Vec<_>) = scored.into_iter().partition(|(s, _, _)| *s >= 100);
    (strong.into_iter().map(|x| x.2).collect(), weak.into_iter().map(|x| x.2).collect())
}

/* ------------------------------------------------------------------ instruments */

/// INDEX | EQ | FUT | CE | PE | ETF | MCX
pub(crate) fn badge(i: &Instrument) -> &'static str {
    if i.is_index {
        return "INDEX";
    }
    match i.option_type.as_deref().map(str::to_ascii_uppercase).as_deref() {
        Some("CE") => return "CE",
        Some("PE") => return "PE",
        _ => {}
    }
    if i.exchange_name.to_ascii_uppercase().starts_with("MCX") {
        return "MCX";
    }
    if i.kind() == "future" {
        return "FUT";
    }
    let name = i.name.to_ascii_uppercase();
    if i.instrument_type.to_ascii_uppercase().contains("ETF") || name.contains(" ETF") || name.ends_with("BEES") {
        return "ETF";
    }
    "EQ"
}

fn badge_style(t: &Theme, b: &str) -> Style {
    let c = match b {
        "INDEX" => t.accent,
        "CE" => t.up,
        "PE" => t.down,
        "FUT" => t.info,
        "MCX" | "ETF" => t.warn,
        _ => t.muted,
    };
    Style::new().fg(c).add_modifier(Modifier::BOLD)
}

/// The job: indices first (aliases like BANKNIFTY map to the index name), then the rest, deduped.
fn search_job(app: &mut App, text: &str) -> Result<Vec<Instrument>> {
    let mut list = app.search(text, SCOPE)?;
    let idx_text = index_alias(text).and_then(|a| a.first().copied()).unwrap_or(text);
    if let Ok(idx) = app.search_class(idx_text, "NSE,BSE", Some("INDEX")) {
        let mut idx: Vec<Instrument> = idx.into_iter().filter(|i| i.is_index).take(5).collect();
        idx.append(&mut list);
        list = idx;
    }
    Ok(dedupe(list))
}

pub(crate) fn dedupe(mut list: Vec<Instrument>) -> Vec<Instrument> {
    let mut seen = std::collections::HashSet::new();
    list.retain(|i| seen.insert((i.exchange, i.token)));
    list.truncate(MAX_RESULTS);
    list
}

/* ------------------------------------------------------------------ the modal */

#[derive(Clone)]
enum Row {
    Cmd(Command),
    Inst(Box<Instrument>),
    Recent(String),
}

pub struct Palette {
    input: Input,
    results: Vec<Instrument>,
    rows: Vec<Row>,
    sel: usize,
    top: usize,
    moved: bool,
    seq: u64,
    /// When the text last changed and a search is still due.
    due: Option<Instant>,
    loading: bool,
    error: Option<String>,
    /// Text the current `results` were searched for.
    searched: String,
    list_h: usize,
}

impl Palette {
    pub fn new() -> Palette {
        let mut p = Palette {
            input: Input::new(),
            results: vec![],
            rows: vec![],
            sel: 0,
            top: 0,
            moved: false,
            seq: 0,
            due: None,
            loading: false,
            error: None,
            searched: String::new(),
            list_h: 10,
        };
        p.rebuild();
        p
    }

    #[cfg(test)]
    fn with_results(text: &str, results: Vec<Instrument>) -> Palette {
        let mut p = Palette::new();
        p.input.set(text);
        p.results = results;
        p.searched = text.to_string();
        p.rebuild();
        p
    }

    fn text(&self) -> String {
        self.input.value().trim().to_string()
    }

    fn rebuild(&mut self) {
        let text = self.text();
        let mut rows = vec![];
        if text.is_empty() {
            rows.extend(recents().into_iter().map(Row::Recent));
            rows.extend(all_commands().into_iter().map(Row::Cmd));
        } else {
            let (strong, weak) = match_commands(&text);
            rows.extend(strong.into_iter().map(Row::Cmd));
            rows.extend(self.results.iter().cloned().map(|i| Row::Inst(Box::new(i))));
            rows.extend(weak.into_iter().map(Row::Cmd));
        }
        self.rows = rows;
        self.sel = if self.moved { self.sel.min(self.rows.len().saturating_sub(1)) } else { 0 };
        self.top = self.top.min(self.sel);
    }

    fn edited(&mut self) {
        self.moved = false;
        self.error = None;
        let text = self.text();
        if text.is_empty() {
            self.seq += 1;
            self.results.clear();
            self.searched.clear();
            self.loading = false;
            self.due = None;
        } else if text != self.searched {
            self.due = Some(Instant::now());
        }
        self.rebuild();
    }

    fn fire(&mut self, cx: &Cx) {
        self.due = None;
        let text = self.text();
        if text.is_empty() || text == self.searched {
            return;
        }
        self.seq += 1;
        self.loading = true;
        self.searched = text.clone();
        cx.jobs.spawn(ID, format!("s{}", self.seq), move |app| search_job(app, &text));
    }

    fn selected_inst(&self) -> Option<Instrument> {
        match self.rows.get(self.sel) {
            Some(Row::Inst(i)) => Some((**i).clone()),
            _ => None,
        }
    }

    fn step(&mut self, delta: isize) {
        let n = self.rows.len();
        if n == 0 {
            return;
        }
        self.moved = true;
        self.sel = (self.sel as isize + delta).rem_euclid(n as isize) as usize;
    }

    fn activate(&mut self, cx: &mut Cx) {
        match self.rows.get(self.sel).cloned() {
            Some(Row::Inst(i)) => {
                push_recent(&self.text());
                cx.goto(Ws::Market, Some(*i));
            }
            Some(Row::Recent(q)) => {
                self.input.set(&q);
                self.edited();
            }
            Some(Row::Cmd(c)) => run_command(c.cmd, cx),
            None => {}
        }
    }

    fn with_inst(&mut self, cx: &mut Cx, f: impl FnOnce(&mut Cx, Instrument)) {
        if let Some(i) = self.selected_inst() {
            push_recent(&self.text());
            f(cx, i);
        }
    }
}

impl Default for Palette {
    fn default() -> Self {
        Palette::new()
    }
}

fn run_command(cmd: Cmd, cx: &mut Cx) {
    match cmd {
        Cmd::Go(ws) => cx.goto(ws, None),
        Cmd::Theme(name) => {
            cx.set_theme(name);
            if let Err(e) = themes::save_theme(name) {
                cx.warn(format!("Theme set but not saved: {e}"));
            }
            cx.close_modal();
        }
        Cmd::ThemePicker => open_themes(cx),
        Cmd::Reload => {
            cx.reload_session();
            cx.close_modal();
        }
        Cmd::SignIn => crate::tui::login::open_login(cx),
        Cmd::SignOut => sign_out(cx),
        Cmd::Quit => cx.quit(),
    }
}

impl Modal for Palette {
    fn id(&self) -> &'static str {
        ID
    }

    fn on_key(&mut self, key: KeyEvent, cx: &mut Cx) {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        match key.code {
            KeyCode::Esc => cx.close_modal(),
            KeyCode::Enter => self.activate(cx),
            KeyCode::Down | KeyCode::Tab => self.step(1),
            KeyCode::Up | KeyCode::BackTab => self.step(-1),
            KeyCode::Char('n') if ctrl => self.step(1),
            KeyCode::Char('p') if ctrl => self.step(-1),
            KeyCode::PageDown => self.step(self.list_h.max(1) as isize),
            KeyCode::PageUp => self.step(-(self.list_h.max(1) as isize)),
            KeyCode::Char('g') if ctrl => self.with_inst(cx, |cx, i| cx.goto(Ws::Chart, Some(i))),
            KeyCode::Char('c') if alt => self.with_inst(cx, |cx, i| cx.goto(Ws::Chart, Some(i))),
            KeyCode::Char('o') if ctrl => self.with_inst(cx, |cx, i| cx.goto(Ws::Chain, Some(i))),
            KeyCode::Char('b') if ctrl => self.with_inst(cx, |cx, i| cx.ticket(i, 1)),
            KeyCode::Char('s') if ctrl => self.with_inst(cx, |cx, i| cx.ticket(i, -1)),
            _ => {
                if self.input.handle(key) {
                    self.edited();
                }
            }
        }
    }

    fn on_mouse(&mut self, m: MouseEvent, _cx: &mut Cx) {
        match m.kind {
            MouseEventKind::ScrollDown => self.step(1),
            MouseEventKind::ScrollUp => self.step(-1),
            _ => {}
        }
    }

    fn on_job(&mut self, done: JobDone, _cx: &mut Cx) {
        let seq: u64 = done.tag.strip_prefix('s').and_then(|n| n.parse().ok()).unwrap_or(0);
        if seq != self.seq {
            return;
        }
        self.loading = false;
        match done.take::<Vec<Instrument>>() {
            Ok(list) => {
                self.results = list;
                self.error = None;
            }
            Err(e) => {
                self.results.clear();
                self.error = Some(match e.hint() {
                    Some(h) => format!("{e} ({h})"),
                    None => e.to_string(),
                });
                // Allow the same text to be searched again after an error.
                self.searched.clear();
            }
        }
        self.rebuild();
    }

    fn render(&mut self, f: &mut Frame, area: Rect, cx: &Cx) {
        if self.due.is_some_and(|d| d.elapsed() >= DEBOUNCE) {
            self.fire(cx);
        }
        let t = &cx.theme;
        let w = area.width.saturating_sub(4).clamp(10, 104);
        let want = self.rows.len() + usize::from(self.error.is_some()) + usize::from(self.rows.is_empty()) + 5;
        let h = (want as u16).max(10).min(area.height.saturating_sub(2).clamp(6, 28));
        let r = centered(area, w, h);
        let inner = modal_frame(f, r, t, "Search and commands");
        if inner.height < 4 {
            return;
        }
        let [input_r, rule_r, list_r, hint_r] =
            Layout::vertical([Constraint::Length(1), Constraint::Length(1), Constraint::Min(1), Constraint::Length(1)]).areas(inner);

        // Input line.
        let status = if self.loading || self.due.is_some() { spinner(cx.frame).to_string() } else { String::new() };
        let prefix = "> ";
        let field_w = (input_r.width as usize).saturating_sub(prefix.len() + 2);
        let mut spans = vec![Span::styled(prefix, Style::new().fg(t.accent).add_modifier(Modifier::BOLD))];
        spans.extend(self.input.spans(field_w, t, true, "Search symbols or type a command"));
        spans.push(Span::styled(format!(" {status}"), t.accent()));
        f.render_widget(Paragraph::new(Line::from(spans)), input_r);
        f.render_widget(Paragraph::new(Span::styled("─".repeat(rule_r.width as usize), t.faint())), rule_r);

        // List.
        let lh = list_r.height as usize;
        self.list_h = lh;
        let mut lines: Vec<Line> = vec![];
        if let Some(e) = &self.error {
            lines.push(Line::from(Span::styled(truncate(&format!("Search failed: {e}"), list_r.width as usize), Style::new().fg(t.down))));
        }
        if self.rows.is_empty() && !self.loading && self.due.is_none() {
            lines.push(Line::from(Span::styled(format!("No matches for '{}'", self.text()), t.muted())));
        }
        let room = lh.saturating_sub(lines.len()).max(1);
        if self.sel < self.top {
            self.top = self.sel;
        }
        if self.sel >= self.top + room {
            self.top = self.sel + 1 - room;
        }
        let width = list_r.width as usize;
        for (i, row) in self.rows.iter().enumerate().skip(self.top).take(room) {
            lines.push(row_line(row, t, width, i == self.sel));
        }
        f.render_widget(Paragraph::new(lines), list_r);

        // Hints.
        let hints: Vec<(&str, &str)> = match self.rows.get(self.sel) {
            Some(Row::Inst(_)) => vec![("Enter", "market"), ("^G", "chart"), ("^O", "chain"), ("^B", "buy"), ("^S", "sell"), ("Esc", "close")],
            Some(Row::Recent(_)) => vec![("Enter", "search again"), ("Esc", "close")],
            _ => vec![("Enter", "run"), ("Up/Down", "move"), ("Esc", "close")],
        };
        f.render_widget(Paragraph::new(hint_line(t, &hints)), hint_r);
    }
}

fn truncate(s: &str, w: usize) -> String {
    if s.chars().count() <= w {
        return s.to_string();
    }
    let mut o: String = s.chars().take(w.saturating_sub(1)).collect();
    o.push('…');
    o
}

fn pad(s: &str, w: usize) -> String {
    let t = truncate(s, w);
    let n = t.chars().count();
    format!("{t}{}", " ".repeat(w.saturating_sub(n)))
}

fn row_line(row: &Row, t: &Theme, width: usize, selected: bool) -> Line<'static> {
    let sel_bg = Style::new().bg(t.selection);
    let on = |s: Style| if selected { s.patch(sel_bg) } else { s };
    let base = on(Style::new().fg(t.fg));
    let muted = on(Style::new().fg(t.muted));
    let mut spans = vec![Span::styled(if selected { "▌" } else { " " }, on(Style::new().fg(t.accent)))];
    match row {
        Row::Inst(i) => {
            let b = badge(i);
            let exch = i.exchange_name.replace("_INDICES", "");
            let expiry = i.expiry.clone().unwrap_or_default();
            let lot = if i.lot_size > 1 { i.lot_size.to_string() } else { String::new() };
            // Columns: mark 1, badge 6, exchange 6, name (flex), expiry 11, lot 7.
            let flex = width.saturating_sub(1 + 6 + 6 + 11 + 7).max(8);
            let label = i.label();
            let has_name = (i.kind() == "stock" || i.is_index)
                && !i.name.is_empty()
                && !i.name.eq_ignore_ascii_case(&label)
                && !i.name.chars().all(|c| c.is_ascii_digit());
            let label_t = truncate(&label, flex);
            let name_room = flex.saturating_sub(label_t.chars().count() + 2);
            let name_t = if has_name && name_room >= 4 { format!("  {}", truncate(&i.name, name_room)) } else { String::new() };
            let used = label_t.chars().count() + name_t.chars().count();
            spans.push(Span::styled(pad(b, 6), on(badge_style(t, b))));
            spans.push(Span::styled(pad(&exch, 6), muted));
            spans.push(Span::styled(label_t, base.add_modifier(Modifier::BOLD)));
            spans.push(Span::styled(name_t, muted));
            spans.push(Span::styled(" ".repeat(flex.saturating_sub(used)), base));
            spans.push(Span::styled(pad(&expiry, 11), muted));
            spans.push(Span::styled(format!("{lot:>6} "), muted));
        }
        Row::Cmd(c) => {
            spans.push(Span::styled(pad("CMD", 6), on(t.faint())));
            let hint_w = 8;
            let flex = width.saturating_sub(1 + 6 + hint_w);
            spans.push(Span::styled(pad(&c.label, flex), base));
            spans.push(Span::styled(format!("{:>w$}", c.hint, w = hint_w), muted));
        }
        Row::Recent(q) => {
            spans.push(Span::styled(pad("LAST", 6), muted));
            spans.push(Span::styled(pad(q, width.saturating_sub(7)), base));
        }
    }
    Line::from(spans).style(if selected { sel_bg } else { Style::new() })
}

/* ------------------------------------------------------------------ sign out */

/// Ask, then clear the saved token the way `pf logout` does and re-check the session.
pub(crate) fn sign_out(cx: &mut Cx) {
    if cx.read_only {
        // `cx.confirm` refuses on read-only profiles; signing out is always allowed, so ask in our own dialog.
        cx.open(Box::new(SignOut::new(false, cx)));
        return;
    }
    cx.confirm("Sign out", vec!["Sign out of this profile and forget the saved session?".into(), "You will need to sign in again.".into()], false, |cx| {
        let m = SignOut::new(true, cx);
        cx.open(Box::new(m));
    });
}

struct SignOut {
    asking: bool,
    error: Option<String>,
}

impl SignOut {
    fn new(go: bool, cx: &Cx) -> SignOut {
        if go {
            Self::start(cx);
        }
        SignOut { asking: !go, error: None }
    }
    fn start(cx: &Cx) {
        cx.jobs.spawn("signout", "out", |app| {
            if app.session().is_ok() {
                // Same as `pf logout`: a server-side failure does not stop the local sign-out.
                let _ = app.api().delete_with("v2/user/logout", Some(&serde_json::json!({})), crate::http::Opts::default());
            }
            let name = app.profile.clone();
            if let Some(p) = app.cfg.profiles.get_mut(&name) {
                crate::config::clear_token(&name, p);
                p.expired = false;
            }
            app.cfg.save()?;
            Ok(())
        });
    }
}

impl Modal for SignOut {
    fn id(&self) -> &'static str {
        "signout"
    }
    fn on_key(&mut self, key: KeyEvent, cx: &mut Cx) {
        if self.asking {
            match key.code {
                KeyCode::Char('y') | KeyCode::Char('Y') => {
                    self.asking = false;
                    Self::start(cx);
                }
                KeyCode::Esc | KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Enter => cx.close_modal(),
                _ => {}
            }
        } else if self.error.is_some() && matches!(key.code, KeyCode::Esc | KeyCode::Enter) {
            cx.close_modal();
        }
    }
    fn on_job(&mut self, done: JobDone, cx: &mut Cx) {
        match done.take::<()>() {
            Ok(()) => {
                cx.close_modal();
                cx.reload_session();
            }
            Err(e) => self.error = Some(e.to_string()),
        }
    }
    fn render(&mut self, f: &mut Frame, area: Rect, cx: &Cx) {
        let t = &cx.theme;
        let r = centered(area, 52, 6);
        let inner = modal_frame(f, r, t, "Sign out");
        let text = if let Some(e) = &self.error {
            vec![Line::from(Span::styled(format!("Could not sign out: {e}"), Style::new().fg(t.down))), Line::from(""), hint_line(t, &[("Esc", "close")])]
        } else if self.asking {
            vec![Line::from("Sign out and forget the saved session?"), Line::from(""), hint_line(t, &[("y", "sign out"), ("Esc", "cancel")])]
        } else {
            vec![Line::from(Span::styled(format!("{} Signing out...", spinner(cx.frame)), t.muted()))]
        };
        f.render_widget(Paragraph::new(text), inner);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::widgets::{snapshot, test_cx};
    use serde_json::json;

    fn inst(v: serde_json::Value) -> Instrument {
        crate::instruments::normalize(v.as_object().unwrap(), None, false).expect("instrument")
    }

    fn fixtures() -> Vec<Instrument> {
        let mut nifty =
            inst(json!({"exchange": "NSE", "token": 26000, "tradingSymbol": "Nifty 50", "symbol": "NIFTY", "company": "Nifty 50", "segment": "indices"}));
        nifty.is_index = true;
        nifty.exchange_name = "NSE_INDICES".into();
        let rel = inst(
            json!({"exchange": "NSE", "token": 2885, "tradingSymbol": "RELIANCE-EQ", "symbol": "RELIANCE", "company": "Reliance Industries Ltd", "boardLotQuantity": 1, "tickSize": 0.05}),
        );
        let fut = inst(
            json!({"exchange": "NFO", "token": 51714, "tradingSymbol": "NIFTY26DECFUT", "symbol": "NIFTY", "boardLotQuantity": 75, "tickSize": 0.05, "expiry": "30DEC26"}),
        );
        let ce = inst(
            json!({"exchange": "NFO", "token": 45678, "tradingSymbol": "NIFTY26D0124850CE", "symbol": "NIFTY", "strike": 2485000, "boardLotQuantity": 75, "tickSize": 0.05, "expiry": "01DEC26"}),
        );
        let mut pe = ce.clone();
        pe.token = 45679;
        pe.trading_symbol = "NIFTY26D0124850PE".into();
        pe.option_type = Some("PE".into());
        let mut mcx = inst(
            json!({"exchange": "MCX", "token": 99, "tradingSymbol": "CRUDEOIL26DECFUT", "symbol": "CRUDEOIL", "boardLotQuantity": 100, "tickSize": 1.0, "expiry": "18DEC26"}),
        );
        mcx.exchange_name = "MCX".into();
        let mut etf = rel.clone();
        etf.token = 7;
        etf.trading_symbol = "NIFTYBEES-EQ".into();
        etf.symbol = "NIFTYBEES".into();
        etf.name = "Nippon India ETF Nifty BeES".into();
        vec![nifty, rel, fut, ce, pe, mcx, etf]
    }

    #[test]
    fn fuzzy_ranking() {
        let (strong, _) = match_commands("quit");
        assert_eq!(strong.first().map(|c| c.cmd.clone()), Some(Cmd::Quit));
        let (strong, _) = match_commands("go mar");
        assert_eq!(strong.first().map(|c| c.cmd.clone()), Some(Cmd::Go(Ws::Market)));
        let (strong, _) = match_commands("chain");
        assert_eq!(strong.first().map(|c| c.cmd.clone()), Some(Cmd::Go(Ws::Chain)));
        let (strong, _) = match_commands("theme mid");
        assert_eq!(strong.first().map(|c| c.cmd.clone()), Some(Cmd::Theme("midnight")));
        // Loose subsequence is weak, not strong.
        let (strong, weak) = match_commands("optchn");
        assert!(strong.is_empty() && weak.iter().any(|c| c.cmd == Cmd::Go(Ws::Chain)));
        // Two letters never match loosely; noise stays out.
        let (s, w) = match_commands("re");
        assert!(s.iter().any(|c| c.cmd == Cmd::Reload));
        assert!(w.is_empty());
        let (s, w) = match_commands("nifty");
        assert!(s.is_empty() && w.is_empty());
        assert!(fuzzy("zzz", "Go to Market").is_none());
        assert!(fuzzy("pf", "Portfolio").is_none());
    }

    #[test]
    fn badges() {
        let b: Vec<&str> = fixtures().iter().map(badge).collect();
        assert_eq!(b, ["INDEX", "EQ", "FUT", "CE", "PE", "MCX", "ETF"]);
    }

    #[test]
    fn dedupes_by_exchange_and_token() {
        let mut v = fixtures();
        v.extend(fixtures());
        assert_eq!(dedupe(v).len(), 7);
    }

    #[test]
    fn recents_are_remembered() {
        push_recent("  reliance ");
        push_recent("tcs");
        push_recent("RELIANCE");
        let r = recents();
        assert_eq!(r[0], "RELIANCE");
        assert_eq!(r.iter().filter(|x| x.eq_ignore_ascii_case("reliance")).count(), 1);
    }

    #[test]
    fn keys_act_on_selected_instrument() {
        let mut cx = test_cx();
        let mut p = Palette::with_results("nifty", fixtures());
        while !matches!(p.rows.get(p.sel), Some(Row::Inst(_))) {
            p.step(1);
        }
        p.on_key(KeyEvent::new(KeyCode::Char('g'), KeyModifiers::CONTROL), &mut cx);
        assert_eq!(cx.req_goto.take().map(|g| g.0), Some(Ws::Chart));
        p.on_key(KeyEvent::new(KeyCode::Char('o'), KeyModifiers::CONTROL), &mut cx);
        assert_eq!(cx.req_goto.take().map(|g| g.0), Some(Ws::Chain));
        p.on_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::ALT), &mut cx);
        assert_eq!(cx.req_goto.take().map(|g| g.0), Some(Ws::Chart));
        p.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), &mut cx);
        assert_eq!(cx.req_goto.take().map(|g| g.0), Some(Ws::Market));
        cx.read_only = true;
        p.on_key(KeyEvent::new(KeyCode::Char('b'), KeyModifiers::CONTROL), &mut cx);
        assert!(cx.req_modal.is_none() && !cx.toasts.is_empty());
    }

    #[test]
    fn typing_edits_and_escape_closes() {
        let mut cx = test_cx();
        let mut p = Palette::new();
        for c in "tcs".chars() {
            p.on_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE), &mut cx);
        }
        assert_eq!(p.input.value(), "tcs");
        assert!(p.due.is_some());
        p.on_key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL), &mut cx);
        assert!(p.input.is_empty() && p.due.is_none());
        p.on_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE), &mut cx);
        assert!(cx.req_close_modal);
    }

    #[test]
    fn snapshots() {
        let show = std::env::var_os("PF_SNAPSHOT").is_some();
        for (w, h) in [(120u16, 32u16), (80, 24)] {
            let mut cx = test_cx();
            cx.frame = 3;
            let mut p = Palette::with_results("nifty", fixtures());
            let s = snapshot(w, h, |f| p.render(f, f.area(), &cx));
            if show {
                println!("--- palette {w}x{h}\n{s}");
            }
            assert!(s.contains("INDEX") && s.contains("Nifty 50") && s.contains("^G"));
            let mut p = Palette::new();
            let s = snapshot(w, h, |f| p.render(f, f.area(), &cx));
            if show {
                println!("--- palette empty {w}x{h}\n{s}");
            }
            assert!(s.contains("Go to Market"));
        }
        for (w, h) in [(20u16, 6u16), (250, 70), (1, 1), (80, 3)] {
            let cx = test_cx();
            let mut p = Palette::with_results("nifty", fixtures());
            let _ = snapshot(w, h, |f| p.render(f, f.area(), &cx));
        }
    }
}
