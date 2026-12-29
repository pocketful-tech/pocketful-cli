//! IPO workspace (read-only): a resizable board of two panes. The issue list (open, upcoming, closed, listed;
//! `[` `]` switch section) above, and my applications below. Enter opens the detail of the selected row in a modal.
//!
//! Data comes from `crate::ipo::fetch` (two plain GETs/POSTs), loaded when the workspace is shown and repeated
//! every minute while it is on screen. Nothing here applies for, changes or cancels a bid.
//!
//! Keys: Tab / Shift-Tab (or a click) move the pane focus; `z` zooms the focused pane, `=` resizes dividers (drag
//! works too); `[` `]` change section; `r` refreshes. Each pane's keys show in the status bar.

mod detail;
mod render;
#[cfg(test)]
mod tests;

use crate::error::Error;
use crate::ipo::{Application, Ipo, IpoData, Status};
use crate::tui::core::{Cx, JobDone, View};
use crate::tui::panes::{Board, Dir, Split};
use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::Rect;
use std::time::{Duration, Instant};

const OWNER: &str = "ipo";
const POLL: Duration = Duration::from_secs(60);

/// Which issues the list shows.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Section {
    All,
    Open,
    Upcoming,
    Closed,
    Listed,
}

impl Section {
    pub(crate) const ALL: [Section; 5] = [Section::All, Section::Open, Section::Upcoming, Section::Closed, Section::Listed];
    pub(crate) fn label(self) -> &'static str {
        match self {
            Section::All => "All",
            Section::Open => "Open",
            Section::Upcoming => "Upcoming",
            Section::Closed => "Closed",
            Section::Listed => "Listed",
        }
    }
    fn matches(self, i: &Ipo) -> bool {
        match self {
            Section::All => true,
            Section::Open => i.status == Some(Status::Open),
            Section::Upcoming => i.status == Some(Status::Upcoming),
            Section::Closed => i.status == Some(Status::Closed),
            Section::Listed => i.status == Some(Status::Listed),
        }
    }
    fn step(self, d: isize) -> Section {
        let i = Section::ALL.iter().position(|s| *s == self).unwrap_or(0) as isize;
        Section::ALL[(i + d).rem_euclid(Section::ALL.len() as isize) as usize]
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Pane {
    List,
    Apps,
}

pub struct IpoView {
    data: Option<IpoData>,
    inflight: bool,
    seq: u64,
    last_load: Option<Instant>,
    last_ok: Option<Instant>,
    error: Option<String>,
    /// The error means "not signed in": show the sign-in prompt.
    signed_out: bool,
    section: Section,
    sel: usize,
    top: usize,
    asel: usize,
    atop: usize,
    board: Board,
    last_render: Option<Instant>,
    // Layout from the last render, for the mouse.
    pane_rects: [Rect; 2],
    list_body: Rect,
    app_body: Rect,
    chips: Vec<(Rect, Section)>,
    list_page: usize,
    app_page: usize,
}

impl Default for IpoView {
    fn default() -> Self {
        Self::new()
    }
}

impl IpoView {
    pub fn new() -> Self {
        IpoView {
            data: None,
            inflight: false,
            seq: 0,
            last_load: None,
            last_ok: None,
            error: None,
            signed_out: false,
            section: Section::All,
            sel: 0,
            top: 0,
            asel: 0,
            atop: 0,
            board: Board::new(2, vec![Split::new("ipo.main", Dir::V, 68)]),
            last_render: None,
            pane_rects: [Rect::ZERO; 2],
            list_body: Rect::ZERO,
            app_body: Rect::ZERO,
            chips: vec![],
            list_page: 10,
            app_page: 5,
        }
    }

    fn pane(&self) -> Pane {
        if self.board.focus == 0 { Pane::List } else { Pane::Apps }
    }

    fn shown(&self) -> bool {
        self.last_render.is_some_and(|t| t.elapsed() < Duration::from_secs(2))
    }

    fn load(&mut self, cx: &mut Cx) {
        if self.inflight || cx.account.is_none() {
            return;
        }
        self.seq += 1;
        self.inflight = true;
        self.last_load = Some(Instant::now());
        cx.jobs.spawn(OWNER, format!("load:{}", self.seq), crate::ipo::fetch);
    }

    /// Indices into `data.ipos` that the current section shows.
    fn visible(&self) -> Vec<usize> {
        match &self.data {
            Some(d) => d.ipos.iter().enumerate().filter(|(_, i)| self.section.matches(i)).map(|(n, _)| n).collect(),
            None => vec![],
        }
    }

    fn current_ipo(&self) -> Option<&Ipo> {
        let d = self.data.as_ref()?;
        d.ipos.get(*self.visible().get(self.sel)?)
    }

    fn current_app(&self) -> Option<&Application> {
        self.data.as_ref()?.apps.get(self.asel)
    }

    fn count(&self, s: Section) -> usize {
        self.data.as_ref().map_or(0, |d| d.ipos.iter().filter(|i| s.matches(i)).count())
    }

    fn set_section(&mut self, s: Section) {
        if s != self.section {
            self.section = s;
            self.sel = 0;
            self.top = 0;
        }
    }

    fn apply_loaded(&mut self, d: IpoData) {
        let key = self.current_ipo().map(|i| i.symbol.clone());
        let akey = self.current_app().map(|a| a.reference.clone());
        self.data = Some(d);
        self.error = None;
        self.signed_out = false;
        self.last_ok = Some(Instant::now());
        let vis = self.visible();
        if let Some(d) = self.data.as_ref() {
            let found = key.and_then(|k| vis.iter().position(|n| d.ipos[*n].symbol == k));
            self.sel = found.unwrap_or(self.sel).min(vis.len().saturating_sub(1));
            let found = akey.and_then(|k| d.apps.iter().position(|a| a.reference == k));
            self.asel = found.unwrap_or(self.asel).min(d.apps.len().saturating_sub(1));
        }
    }

    fn fail(&mut self, e: &Error, cx: &mut Cx) {
        match e.kind() {
            "MissingSession" | "SessionExpired" => {
                self.signed_out = true;
                self.error = Some("Sign in to see IPOs and your applications (run `pf login`)".into());
            }
            _ => {
                let text = match e.hint() {
                    Some(h) => format!("{e} - {h}"),
                    None => e.to_string(),
                };
                if self.data.is_some() {
                    cx.err(e);
                }
                self.error = Some(text);
            }
        }
    }

    fn mv(&mut self, d: isize) {
        match self.pane() {
            Pane::List => {
                let n = self.visible().len();
                self.sel = step(self.sel, d, n);
            }
            Pane::Apps => {
                let n = self.data.as_ref().map_or(0, |d| d.apps.len());
                self.asel = step(self.asel, d, n);
            }
        }
    }

    fn jump(&mut self, end: bool) {
        match self.pane() {
            Pane::List => self.sel = if end { self.visible().len().saturating_sub(1) } else { 0 },
            Pane::Apps => self.asel = if end { self.data.as_ref().map_or(0, |d| d.apps.len()).saturating_sub(1) } else { 0 },
        }
    }

    fn open_detail(&mut self, cx: &mut Cx) {
        match self.pane() {
            Pane::List => {
                if let Some(i) = self.current_ipo() {
                    cx.open(Box::new(detail::DetailModal::ipo(i, cx)));
                }
            }
            Pane::Apps => {
                if let Some(a) = self.current_app() {
                    let name = self.data.as_ref().and_then(|d| d.ipos.iter().find(|i| i.symbol == a.symbol)).map(|i| i.name.clone());
                    cx.open(Box::new(detail::DetailModal::application(a, name.as_deref(), cx)));
                }
            }
        }
    }
}

/// Move a selection by `d` inside `0..n`.
fn step(sel: usize, d: isize, n: usize) -> usize {
    if n == 0 {
        return 0;
    }
    (sel as isize + d).clamp(0, n as isize - 1) as usize
}

impl View for IpoView {
    fn id(&self) -> &'static str {
        OWNER
    }

    fn on_show(&mut self, cx: &mut Cx) {
        self.last_render = Some(Instant::now());
        if self.data.is_none() || self.last_load.is_none_or(|t| t.elapsed() >= POLL) {
            self.load(cx);
        }
    }

    fn on_session(&mut self, cx: &mut Cx) {
        self.data = None;
        self.error = None;
        self.signed_out = false;
        self.sel = 0;
        self.asel = 0;
        self.load(cx);
    }

    fn on_second(&mut self, cx: &mut Cx) {
        if !self.shown() || self.inflight {
            return;
        }
        if self.last_load.is_none_or(|t| t.elapsed() >= POLL) {
            self.load(cx);
        }
    }

    fn on_job(&mut self, done: JobDone, cx: &mut Cx) {
        let Some(n) = done.tag.strip_prefix("load:") else { return };
        if n.parse::<u64>().ok() != Some(self.seq) {
            return;
        }
        self.inflight = false;
        match done.take::<IpoData>() {
            Ok(d) => self.apply_loaded(d),
            Err(e) => self.fail(&e, cx),
        }
    }

    fn on_key(&mut self, key: KeyEvent, cx: &mut Cx) -> bool {
        if key.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) {
            return false;
        }
        if self.board.dividers {
            return self.board.on_key(key);
        }
        match key.code {
            KeyCode::Tab => {
                self.board.next_pane();
                return true;
            }
            KeyCode::BackTab => {
                self.board.prev_pane();
                return true;
            }
            _ => {}
        }
        if self.board.on_key(key) {
            return true;
        }
        let page = if self.pane() == Pane::List { self.list_page } else { self.app_page }.max(1) as isize;
        match key.code {
            KeyCode::Down | KeyCode::Char('j') => self.mv(1),
            KeyCode::Up | KeyCode::Char('k') => self.mv(-1),
            KeyCode::PageDown => self.mv(page),
            KeyCode::PageUp => self.mv(-page),
            KeyCode::Home | KeyCode::Char('g') => self.jump(false),
            KeyCode::End | KeyCode::Char('G') => self.jump(true),
            KeyCode::Char(']') if self.pane() == Pane::List => self.set_section(self.section.step(1)),
            KeyCode::Char('[') if self.pane() == Pane::List => self.set_section(self.section.step(-1)),
            KeyCode::Enter => self.open_detail(cx),
            KeyCode::Char('r') => {
                self.load(cx);
                if self.inflight {
                    cx.info("Refreshing IPOs");
                }
            }
            _ => return false,
        }
        true
    }

    fn on_mouse(&mut self, m: MouseEvent, _area: Rect, cx: &mut Cx) -> bool {
        if self.board.on_mouse(m) {
            return true;
        }
        let inside = |r: Rect| r.width > 0 && m.column >= r.x && m.column < r.x + r.width && m.row >= r.y && m.row < r.y + r.height;
        let over = (0..2).find(|i| inside(self.pane_rects[*i]));
        match m.kind {
            MouseEventKind::ScrollDown | MouseEventKind::ScrollUp => {
                let Some(i) = over else { return false };
                let d: isize = if matches!(m.kind, MouseEventKind::ScrollDown) { 3 } else { -3 };
                let keep = self.board.focus;
                self.board.focus = i;
                self.mv(d);
                self.board.focus = keep;
                true
            }
            MouseEventKind::Down(MouseButton::Left) => {
                let Some(i) = over else { return false };
                self.board.focus = i;
                if i == 0 {
                    if let Some((_, s)) = self.chips.iter().find(|(r, _)| inside(*r)).copied() {
                        self.set_section(s);
                    } else if inside(self.list_body) {
                        let idx = self.top + (m.row - self.list_body.y) as usize;
                        if idx < self.visible().len() {
                            let again = idx == self.sel;
                            self.sel = idx;
                            if again {
                                self.open_detail(cx);
                            }
                        }
                    }
                } else if inside(self.app_body) {
                    let idx = self.atop + (m.row - self.app_body.y) as usize;
                    if idx < self.data.as_ref().map_or(0, |d| d.apps.len()) {
                        let again = idx == self.asel;
                        self.asel = idx;
                        if again {
                            self.open_detail(cx);
                        }
                    }
                }
                true
            }
            _ => false,
        }
    }

    fn render(&mut self, f: &mut Frame, area: Rect, cx: &Cx) {
        self.last_render = Some(Instant::now());
        self.draw(f, area, cx);
    }

    fn hints(&self) -> Vec<(&'static str, &'static str)> {
        let mut h = vec![("Tab", "pane"), ("j/k", "move")];
        if self.pane() == Pane::List {
            h.push(("[ ]", "section"));
        }
        h.extend([("Enter", "detail"), ("r", "refresh")]);
        h.extend(Board::HINTS);
        h
    }
}

#[cfg(test)]
impl IpoView {
    /// Keys without a `Cx` (the keys under test never use it).
    fn on_key_for_test(&mut self, k: KeyEvent) -> bool {
        let mut cx = crate::tui::widgets::test_cx();
        self.on_key(k, &mut cx)
    }
}
