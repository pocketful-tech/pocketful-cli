//! Resizable panes shared by every workspace.
//!
//! A [`Split`] divides a rect in two. Drag its divider with the mouse, or nudge it from the keyboard.
//! A [`Board`] owns a workspace's splits plus the pane focus, zoom (`z`) and divider mode (`=`).
//! Split sizes persist across runs in `tui-layout.json` in the config folder, keyed by the split id.
//!
//! Typical view code:
//!
//! ```ignore
//! // in new():  board: Board::new(3, vec![Split::new("market.main", Dir::H, 45), Split::new("market.right", Dir::V, 60)]),
//! // in render():
//! let [left, right] = self.board.split(0, area);
//! let [top, bottom] = self.board.split(1, right);
//! let rects = self.board.zoomed(area, [left, top, bottom]);   // zoom: focused pane fills `area`, others get Rect::ZERO
//! // ... draw panes that have non-zero size; draw the focused one with widgets::panel(t, title, self.board.is_focused(i))
//! self.board.render_dividers(f, cx);                          // accent line on the divider being dragged / edited
//! // in on_key():   if self.board.on_key(key) { return true; }  (before your own keys)
//! // in on_mouse(): if self.board.on_mouse(m) { return true; }  (before your own mouse handling)
//! // in hints():    extend with Board::HINTS
//! ```

use std::collections::HashMap;
use std::sync::Mutex;

use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::Style;
use ratatui::widgets::Block;

use crate::tui::core::Cx;

/// Split direction: `H` puts the panes side by side (vertical divider), `V` stacks them (horizontal divider).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Dir {
    H,
    V,
}

/// Smallest pane size, in cells, that a drag or nudge may leave on either side.
const MIN_CELLS: u16 = 6;

/// One two-way resizable split. `pct` is the share of the first pane, 10..=90.
#[derive(Debug, Clone)]
pub struct Split {
    pub id: &'static str,
    pub dir: Dir,
    pub pct: u16,
    default_pct: u16,
    /// Rect passed to the last `areas()` call (for hit-testing the divider).
    last: Rect,
    dragging: bool,
}

impl Split {
    /// `default_pct` is used until the user resizes this split; after that the saved size wins.
    pub fn new(id: &'static str, dir: Dir, default_pct: u16) -> Split {
        let pct = load(id).unwrap_or(default_pct).clamp(10, 90);
        Split { id, dir, pct, default_pct: default_pct.clamp(10, 90), last: Rect::ZERO, dragging: false }
    }

    fn extent(&self, area: Rect) -> u16 {
        match self.dir {
            Dir::H => area.width,
            Dir::V => area.height,
        }
    }

    /// Size of the first pane for `area`, kept at least `MIN_CELLS` from either edge when there is room.
    fn first_len(&self, area: Rect) -> u16 {
        let total = self.extent(area);
        let want = (total as u32 * self.pct as u32 / 100) as u16;
        if total >= MIN_CELLS * 2 { want.clamp(MIN_CELLS, total - MIN_CELLS) } else { want }
    }

    /// Divide `area` and remember it for mouse hit-testing.
    pub fn areas(&mut self, area: Rect) -> [Rect; 2] {
        self.last = area;
        let a = self.first_len(area);
        match self.dir {
            Dir::H => Layout::horizontal([Constraint::Length(a), Constraint::Min(0)]).areas(area),
            Dir::V => Layout::vertical([Constraint::Length(a), Constraint::Min(0)]).areas(area),
        }
    }

    /// The divider sits on the touching borders of the two panes: the last cell of the first pane
    /// and the first cell of the second. Both are grab handles.
    fn on_divider(&self, col: u16, row: u16) -> bool {
        let r = self.last;
        if r.width == 0 || r.height == 0 || !r.contains((col, row).into()) {
            return false;
        }
        let a = self.first_len(r);
        match self.dir {
            Dir::H => {
                let x = r.x + a;
                col + 1 == x || col == x
            }
            Dir::V => {
                let y = r.y + a;
                row + 1 == y || row == y
            }
        }
    }

    /// Mouse: press on the divider starts a drag, drag moves it, release saves. Returns true when used.
    pub fn on_mouse(&mut self, m: MouseEvent) -> bool {
        match m.kind {
            MouseEventKind::Down(MouseButton::Left) if self.on_divider(m.column, m.row) => {
                self.dragging = true;
                true
            }
            MouseEventKind::Drag(MouseButton::Left) if self.dragging => {
                let r = self.last;
                let (pos, start, total) = match self.dir {
                    Dir::H => (m.column, r.x, r.width),
                    Dir::V => (m.row, r.y, r.height),
                };
                if total > 0 {
                    let off = pos.saturating_sub(start).min(total) as u32;
                    self.pct = ((off * 100 + total as u32 / 2) / total as u32).clamp(10, 90) as u16;
                }
                true
            }
            MouseEventKind::Up(MouseButton::Left) if self.dragging => {
                self.dragging = false;
                save(self.id, self.pct);
                true
            }
            _ => false,
        }
    }

    /// Keyboard resize by `delta` percent (saved at once).
    pub fn nudge(&mut self, delta: i16) {
        self.pct = (self.pct as i16 + delta).clamp(10, 90) as u16;
        save(self.id, self.pct);
    }

    pub fn reset(&mut self) {
        self.pct = self.default_pct;
        save(self.id, self.pct);
    }

    pub fn dragging(&self) -> bool {
        self.dragging
    }

    /// Draw the divider as an accent line (used while dragging or in divider mode).
    pub fn render_divider(&self, f: &mut Frame, style: Style) {
        let r = self.last;
        if r.width == 0 || r.height == 0 {
            return;
        }
        let a = self.first_len(r);
        let line = match self.dir {
            Dir::H if a < r.width => Rect { x: r.x + a, y: r.y, width: 1, height: r.height },
            Dir::V if a < r.height => Rect { x: r.x, y: r.y + a, width: r.width, height: 1 },
            _ => return,
        };
        f.render_widget(Block::new().style(style), line);
    }
}

/// A workspace's panes: splits, focus, zoom and divider mode.
#[derive(Debug, Clone)]
pub struct Board {
    pub splits: Vec<Split>,
    /// Number of focusable panes, and the focused one.
    pub panes: usize,
    pub focus: usize,
    /// `z`: the focused pane fills the workspace.
    pub zoom: bool,
    /// `=`: arrow keys move the selected divider; Tab picks the next divider.
    pub dividers: bool,
    pub sel: usize,
}

impl Board {
    /// Status-bar hints for the shared keys.
    pub const HINTS: [(&'static str, &'static str); 2] = [("z", "zoom"), ("=", "resize")];

    pub fn new(panes: usize, splits: Vec<Split>) -> Board {
        Board { splits, panes: panes.max(1), focus: 0, zoom: false, dividers: false, sel: 0 }
    }

    /// Divide `area` with split `i` (records geometry for the mouse). Zero rect in, zero rects out.
    pub fn split(&mut self, i: usize, area: Rect) -> [Rect; 2] {
        match self.splits.get_mut(i) {
            Some(s) => s.areas(area),
            None => [area, Rect::ZERO],
        }
    }

    /// With zoom on, the focused pane gets the whole `area` and the others `Rect::ZERO`.
    pub fn zoomed<const N: usize>(&self, area: Rect, rects: [Rect; N]) -> [Rect; N] {
        if !self.zoom {
            return rects;
        }
        let mut out = [Rect::ZERO; N];
        out[self.focus.min(N - 1)] = area;
        out
    }

    pub fn is_focused(&self, pane: usize) -> bool {
        self.focus == pane
    }

    pub fn next_pane(&mut self) {
        self.focus = (self.focus + 1) % self.panes;
    }
    pub fn prev_pane(&mut self) {
        self.focus = (self.focus + self.panes - 1) % self.panes;
    }

    /// Shared keys: `z` zoom, `=` divider mode (arrows / hjkl resize, Tab next divider, `0` reset, Esc or `=` done).
    /// Returns true when the key was used. Call it before the view's own keys.
    pub fn on_key(&mut self, k: KeyEvent) -> bool {
        if k.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) {
            return false;
        }
        if self.dividers {
            let Some(s) = self.splits.get_mut(self.sel) else {
                self.dividers = false;
                return false;
            };
            let step = 5;
            match (k.code, s.dir) {
                (KeyCode::Left | KeyCode::Char('h'), Dir::H) | (KeyCode::Up | KeyCode::Char('k'), Dir::V) => s.nudge(-step),
                (KeyCode::Right | KeyCode::Char('l'), Dir::H) | (KeyCode::Down | KeyCode::Char('j'), Dir::V) => s.nudge(step),
                (KeyCode::Char('0'), _) => s.reset(),
                (KeyCode::Tab, _) => self.sel = (self.sel + 1) % self.splits.len(),
                (KeyCode::BackTab, _) => self.sel = (self.sel + self.splits.len() - 1) % self.splits.len(),
                (KeyCode::Esc | KeyCode::Enter | KeyCode::Char('='), _) => self.dividers = false,
                _ => {}
            }
            return true; // divider mode swallows every key until it ends
        }
        match k.code {
            KeyCode::Char('z') => {
                self.zoom = !self.zoom;
                true
            }
            KeyCode::Char('=') if !self.splits.is_empty() => {
                self.dividers = true;
                self.sel = self.sel.min(self.splits.len() - 1);
                true
            }
            KeyCode::Esc if self.zoom => {
                self.zoom = false;
                true
            }
            _ => false,
        }
    }

    /// Divider drags. Call before the view's own mouse handling; true means the event was used.
    pub fn on_mouse(&mut self, m: MouseEvent) -> bool {
        if self.zoom {
            return false;
        }
        // A drag in progress owns the mouse until release.
        if let Some(s) = self.splits.iter_mut().find(|s| s.dragging()) {
            return s.on_mouse(m);
        }
        self.splits.iter_mut().any(|s| s.on_mouse(m))
    }

    /// Highlight the divider being dragged, or the selected one in divider mode.
    pub fn render_dividers(&self, f: &mut Frame, cx: &Cx) {
        if self.zoom {
            return;
        }
        let st = Style::new().bg(cx.theme.accent);
        for (i, s) in self.splits.iter().enumerate() {
            if s.dragging() || (self.dividers && i == self.sel) {
                s.render_divider(f, st);
            }
        }
    }

    /// One-line hint while divider mode is on (show it in the pane title or a toast line).
    pub fn mode_hint(&self) -> Option<&'static str> {
        self.dividers.then_some("resize: arrows move · Tab next divider · 0 reset · Esc done")
    }
}

/* ------------------------------------------------------------------ persistence */

static SAVED: Mutex<Option<HashMap<String, u16>>> = Mutex::new(None);

fn path() -> std::path::PathBuf {
    crate::config::config_dir().join("tui-layout.json")
}

fn with_saved<R>(f: impl FnOnce(&mut HashMap<String, u16>) -> R) -> R {
    let mut g = SAVED.lock().unwrap_or_else(|e| e.into_inner());
    let map = g.get_or_insert_with(|| {
        if cfg!(test) {
            return HashMap::new();
        }
        std::fs::read(path()).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
    });
    f(map)
}

fn load(id: &str) -> Option<u16> {
    with_saved(|m| m.get(id).copied())
}

/// Written atomically (temp file + rename); failures are ignored.
fn save(id: &str, pct: u16) {
    let json = with_saved(|m| {
        m.insert(id.to_string(), pct);
        serde_json::to_vec_pretty(m).ok()
    });
    if cfg!(test) {
        return;
    }
    if let Some(json) = json {
        let p = path();
        if let Some(dir) = p.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let tmp = p.with_extension("json.tmp");
        if std::fs::write(&tmp, json).is_ok() {
            let _ = std::fs::rename(&tmp, &p);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mouse(kind: MouseEventKind, column: u16, row: u16) -> MouseEvent {
        MouseEvent { kind, column, row, modifiers: KeyModifiers::NONE }
    }
    fn key(c: KeyCode) -> KeyEvent {
        KeyEvent::new(c, KeyModifiers::NONE)
    }

    #[test]
    fn split_divides_and_clamps() {
        let mut s = Split::new("t.a", Dir::H, 50);
        let [a, b] = s.areas(Rect::new(0, 0, 100, 10));
        assert_eq!((a.width, b.x, b.width), (50, 50, 50));
        s.pct = 99;
        assert_eq!(s.areas(Rect::new(0, 0, 100, 10))[0].width, 94);
    }

    #[test]
    fn drag_moves_divider() {
        let mut s = Split::new("t.drag", Dir::H, 50);
        s.areas(Rect::new(10, 0, 100, 20));
        assert!(!s.on_mouse(mouse(MouseEventKind::Down(MouseButton::Left), 30, 5)), "off the divider");
        assert!(s.on_mouse(mouse(MouseEventKind::Down(MouseButton::Left), 60, 5)), "on the divider");
        assert!(s.on_mouse(mouse(MouseEventKind::Drag(MouseButton::Left), 40, 5)));
        assert!(s.on_mouse(mouse(MouseEventKind::Up(MouseButton::Left), 40, 5)));
        assert_eq!(s.pct, 30);
        assert!(!s.dragging());
    }

    #[test]
    fn vertical_split_drag() {
        let mut s = Split::new("t.v", Dir::V, 50);
        s.areas(Rect::new(0, 0, 80, 40));
        assert!(s.on_mouse(mouse(MouseEventKind::Down(MouseButton::Left), 10, 19)));
        s.on_mouse(mouse(MouseEventKind::Drag(MouseButton::Left), 10, 30));
        assert_eq!(s.pct, 75);
    }

    #[test]
    fn board_keys_zoom_and_resize() {
        let mut b = Board::new(2, vec![Split::new("t.b", Dir::H, 50)]);
        assert!(b.on_key(key(KeyCode::Char('z'))));
        assert!(b.zoom);
        let z = b.zoomed(Rect::new(0, 0, 10, 10), [Rect::new(0, 0, 5, 10), Rect::new(5, 0, 5, 10)]);
        assert_eq!((z[0], z[1]), (Rect::new(0, 0, 10, 10), Rect::ZERO));
        assert!(b.on_key(key(KeyCode::Esc)));
        assert!(!b.zoom);
        assert!(b.on_key(key(KeyCode::Char('='))));
        assert!(b.on_key(key(KeyCode::Right)));
        assert_eq!(b.splits[0].pct, 55);
        assert!(b.on_key(key(KeyCode::Char('q'))), "divider mode swallows keys");
        assert!(b.on_key(key(KeyCode::Esc)));
        assert!(!b.dividers);
        assert!(!b.on_key(key(KeyCode::Char('q'))));
    }
}
