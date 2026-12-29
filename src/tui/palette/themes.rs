//! Theme picker: moving the highlight previews the theme at once; Enter keeps and saves it, Esc restores the old one.
//! The choice lives in `config_dir()/tui.json` as `{"theme": "<name>"}`.

use crate::config::config_dir;
use crate::tui::core::{Cx, Modal};
use crate::tui::theme::Theme;
use crate::tui::widgets::{centered, hint_line, modal_frame};
use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyEvent, MouseEvent, MouseEventKind};
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Paragraph};
use std::path::{Path, PathBuf};

fn theme_path() -> PathBuf {
    config_dir().join("tui.json")
}

fn read_theme_at(path: &Path) -> Option<Theme> {
    let text = std::fs::read_to_string(path).ok()?;
    let v: serde_json::Value = serde_json::from_str(&text).ok()?;
    Theme::by_name(v.get("theme")?.as_str()?)
}

fn write_theme_at(path: &Path, name: &str) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let body = serde_json::to_string_pretty(&serde_json::json!({ "theme": name })).map_err(std::io::Error::other)? + "\n";
    // Write then rename so a crash never leaves a half-written file.
    let tmp = path.with_extension(format!("json.{}.tmp", std::process::id()));
    std::fs::write(&tmp, body)?;
    std::fs::rename(&tmp, path)
}

/// Theme saved from the picker, if any (a missing or unreadable file is None).
pub fn saved_theme() -> Option<Theme> {
    read_theme_at(&theme_path())
}

pub(crate) fn save_theme(name: &str) -> std::io::Result<()> {
    write_theme_at(&theme_path(), name)
}

pub fn open_themes(cx: &mut Cx) {
    cx.open(Box::new(Themes::new(cx)));
}

struct Themes {
    all: Vec<Theme>,
    sel: usize,
    original: &'static str,
}

impl Themes {
    fn new(cx: &Cx) -> Themes {
        let all = Theme::all();
        let sel = all.iter().position(|t| t.name == cx.theme.name).unwrap_or(0);
        Themes { all, sel, original: cx.theme.name }
    }

    fn go(&mut self, to: usize, cx: &mut Cx) {
        self.sel = to.min(self.all.len().saturating_sub(1));
        if let Some(t) = self.all.get(self.sel) {
            cx.set_theme(t.name);
        }
    }

    fn step(&mut self, d: isize, cx: &mut Cx) {
        let n = self.all.len().max(1) as isize;
        self.go((self.sel as isize + d).rem_euclid(n) as usize, cx);
    }
}

impl Modal for Themes {
    fn id(&self) -> &'static str {
        "themes"
    }

    fn on_key(&mut self, key: KeyEvent, cx: &mut Cx) {
        match key.code {
            KeyCode::Down | KeyCode::Char('j') | KeyCode::Tab => self.step(1, cx),
            KeyCode::Up | KeyCode::Char('k') | KeyCode::BackTab => self.step(-1, cx),
            KeyCode::Home => self.go(0, cx),
            KeyCode::End => self.go(self.all.len().saturating_sub(1), cx),
            KeyCode::Enter => {
                if let Some(t) = self.all.get(self.sel) {
                    cx.set_theme(t.name);
                    match save_theme(t.name) {
                        Ok(()) => cx.success(format!("Theme: {}", t.name)),
                        Err(e) => cx.warn(format!("Theme set but not saved: {e}")),
                    }
                }
                cx.close_modal();
            }
            KeyCode::Esc | KeyCode::Char('q') | KeyCode::Char('T') => {
                cx.set_theme(self.original);
                cx.close_modal();
            }
            _ => {}
        }
    }

    fn on_mouse(&mut self, m: MouseEvent, cx: &mut Cx) {
        match m.kind {
            MouseEventKind::ScrollDown => self.step(1, cx),
            MouseEventKind::ScrollUp => self.step(-1, cx),
            _ => {}
        }
    }

    fn render(&mut self, f: &mut Frame, area: Rect, cx: &Cx) {
        let t = &cx.theme;
        let show_preview = area.width >= 60 && area.height >= 21;
        let w = if show_preview { area.width.saturating_sub(4).clamp(56, 76) } else { area.width.saturating_sub(4).clamp(24, 40) };
        let h = if show_preview { 17 } else { (self.all.len() as u16 + 4).min(area.height) };
        let r = centered(area, w, h);
        let inner = modal_frame(f, r, t, "Theme");
        if inner.height < 3 {
            return;
        }
        let [body, hint] = Layout::vertical([Constraint::Min(1), Constraint::Length(1)]).areas(inner);
        let (list_r, prev_r) = if show_preview {
            let [l, _, p] = Layout::horizontal([Constraint::Length(20), Constraint::Length(1), Constraint::Min(10)]).areas(body);
            (l, Some(p))
        } else {
            (body, None)
        };

        let lines: Vec<Line> = self
            .all
            .iter()
            .enumerate()
            .map(|(i, th)| {
                let on = i == self.sel;
                let style = if on { t.selected() } else { Style::new().fg(t.fg) };
                let kind = if th.is_light() { "light" } else { "dark" };
                let name = format!("{:<14}", th.name);
                let spans = vec![
                    Span::styled(if on { "▌" } else { " " }, Style::new().fg(t.accent).bg(if on { t.selection } else { t.surface })),
                    Span::styled(name, style),
                    Span::styled(format!("{kind:>5}"), if on { Style::new().fg(t.muted).bg(t.selection) } else { t.muted() }),
                ];
                Line::from(spans)
            })
            .collect();
        f.render_widget(Paragraph::new(lines), list_r);

        if let (Some(p), Some(th)) = (prev_r, self.all.get(self.sel)) {
            draw_preview(f, p, th);
        }
        f.render_widget(Paragraph::new(hint_line(t, &[("Up/Down", "preview"), ("Enter", "keep"), ("Esc", "cancel")])), hint);
    }
}

/// Sample closes for the preview candles.
const CLOSES: [f64; 24] = [
    100.0, 102.0, 101.0, 104.0, 107.0, 105.0, 108.0, 112.0, 110.0, 109.0, 113.0, 116.0, 114.0, 111.0, 113.0, 117.0, 120.0, 118.0, 116.0, 119.0, 123.0, 121.0,
    124.0, 127.0,
];

/// A tiny sample screen drawn in the given theme's own colours.
fn draw_preview(f: &mut Frame, area: Rect, th: &Theme) {
    let block = Block::new()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::new().fg(th.border))
        .title(Line::from(Span::styled(format!(" {} ", th.name), Style::new().fg(th.accent).add_modifier(Modifier::BOLD))))
        .style(Style::new().bg(th.bg).fg(th.fg));
    let inner = block.inner(area);
    f.render_widget(block, area);
    if inner.height < 6 || inner.width < 12 {
        return;
    }
    let candle_h = inner.height.saturating_sub(6).max(3);
    let [head, candles, _, rows, chips] =
        Layout::vertical([Constraint::Length(1), Constraint::Length(candle_h), Constraint::Length(1), Constraint::Length(3), Constraint::Length(1)])
            .areas(inner);

    let up = Style::new().fg(th.up);
    f.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled(" RELIANCE ", Style::new().fg(th.fg).add_modifier(Modifier::BOLD)),
            Span::styled("2,456.70 ", Style::new().fg(th.fg)),
            Span::styled("+12.30 (+0.50%)", up),
        ])),
        head,
    );

    f.render_widget(Paragraph::new(candle_lines(th, candles.width as usize, candles.height as usize)), candles);

    let row = |sym: &str, ltp: &str, chg: &str, color: Color, selected: bool| {
        let bg = if selected { th.selection } else { th.bg };
        let line = Line::from(vec![
            Span::styled(format!(" {sym:<9}"), Style::new().fg(th.fg).bg(bg)),
            Span::styled(format!("{ltp:>10}"), Style::new().fg(th.fg).bg(bg)),
            Span::styled(format!("{chg:>9}"), Style::new().fg(color).bg(bg)),
        ]);
        line.style(Style::new().bg(bg))
    };
    f.render_widget(
        Paragraph::new(vec![
            row("TCS", "3,812.10", "-0.35%", th.down, false),
            row("INFY", "1,604.55", "+1.12%", th.up, true),
            row("HDFCBANK", "1,711.00", "+0.08%", th.up, false),
        ]),
        rows,
    );

    f.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled(" BUY ", Style::new().fg(th.on_accent).bg(th.buy).add_modifier(Modifier::BOLD)),
            Span::raw(" "),
            Span::styled(" SELL ", Style::new().fg(th.on_accent).bg(th.sell).add_modifier(Modifier::BOLD)),
            Span::styled("  muted  ", Style::new().fg(th.muted)),
            Span::styled("accent", Style::new().fg(th.accent)),
        ])),
        chips,
    );
}

/// Candles as coloured block characters: bodies `█`, wicks `│`, two cells per candle.
fn candle_lines(th: &Theme, width: usize, height: usize) -> Vec<Line<'static>> {
    if width < 2 || height == 0 {
        return vec![];
    }
    let n = (width / 2).min(CLOSES.len());
    let start = CLOSES.len() - n;
    let candles: Vec<(f64, f64, f64, f64)> = (start..CLOSES.len())
        .map(|i| {
            let o = if i == 0 { CLOSES[0] - 1.0 } else { CLOSES[i - 1] };
            let c = CLOSES[i];
            (o, o.max(c) + 1.5, o.min(c) - 1.5, c)
        })
        .collect();
    let lo = candles.iter().map(|c| c.2).fold(f64::MAX, f64::min);
    let hi = candles.iter().map(|c| c.1).fold(f64::MIN, f64::max);
    let span = (hi - lo).max(1e-9);
    let row_of = |p: f64| (((hi - p) / span) * (height.saturating_sub(1)) as f64).round() as usize;
    let mut grid: Vec<Vec<(char, Color)>> = vec![vec![(' ', th.bg); width]; height];
    for (i, (o, h, l, c)) in candles.iter().enumerate() {
        let x = 1 + i * 2;
        if x >= width {
            break;
        }
        let color = if c >= o { th.up } else { th.down };
        let (bt, bb) = (row_of(o.max(*c)), row_of(o.min(*c)));
        for (r, line) in grid.iter_mut().enumerate().take(row_of(*l).min(height - 1) + 1).skip(row_of(*h)) {
            line[x] = if (bt..=bb).contains(&r) { ('█', color) } else { ('│', color) };
        }
    }
    grid.into_iter()
        .map(|row| Line::from(row.into_iter().map(|(ch, col)| Span::styled(ch.to_string(), Style::new().fg(col).bg(th.bg))).collect::<Vec<_>>()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::widgets::{snapshot, test_cx};
    use ratatui::crossterm::event::KeyModifiers;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("pf-theme-test-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    #[test]
    fn theme_file_round_trip() {
        let d = tmp("rt");
        let p = d.join("tui.json");
        assert!(read_theme_at(&p).is_none());
        write_theme_at(&p, "midnight").unwrap();
        assert_eq!(read_theme_at(&p).map(|t| t.name), Some("midnight"));
        std::fs::write(&p, "{ not json").unwrap();
        assert!(read_theme_at(&p).is_none());
        std::fs::write(&p, r#"{"theme": "nope"}"#).unwrap();
        assert!(read_theme_at(&p).is_none());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn saved_theme_uses_config_dir() {
        static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let d = tmp("env");
        // SAFETY: only this test (under LOCK) touches this variable in this module.
        unsafe { std::env::set_var("POCKETFUL_CONFIG_DIR", &d) };
        assert!(saved_theme().is_none());
        save_theme("forest").unwrap();
        assert_eq!(saved_theme().map(|t| t.name), Some("forest"));
        assert!(d.join("tui.json").exists());
        unsafe { std::env::remove_var("POCKETFUL_CONFIG_DIR") };
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn highlight_previews_and_escape_restores() {
        let mut cx = test_cx();
        let mut m = Themes::new(&cx);
        let start = m.original;
        m.on_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE), &mut cx);
        let next = Theme::all()[1].name;
        assert_eq!(cx.req_theme.take().as_deref(), Some(next));
        m.on_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE), &mut cx);
        assert_eq!(cx.req_theme.take().as_deref(), Some(start));
        assert!(cx.req_close_modal);
    }

    #[test]
    fn snapshots() {
        let show = std::env::var_os("PF_SNAPSHOT").is_some();
        for (w, h) in [(120u16, 32u16), (80, 24)] {
            let cx = test_cx();
            let mut m = Themes::new(&cx);
            m.sel = 2;
            let s = snapshot(w, h, |f| m.render(f, f.area(), &cx));
            if show {
                println!("--- themes {w}x{h}\n{s}");
            }
            assert!(s.contains("midnight") && s.contains("RELIANCE") && s.contains("BUY"));
        }
        for (w, h) in [(30u16, 8u16), (250, 70), (1, 1), (60, 20)] {
            let cx = test_cx();
            let mut m = Themes::new(&cx);
            let _ = snapshot(w, h, |f| m.render(f, f.area(), &cx));
        }
    }
}
