//! Help overlay: global keys, the current screen's keys, and the safety rules.

use crate::tui::core::{Cx, Modal};
use crate::tui::widgets::{centered, hint_line, modal_frame};
use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyEvent};
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Paragraph, Wrap};

const EXTRA_GLOBAL: &[(&str, &str)] =
    &[("Tab / S-Tab", "next / prev pane"), ("z", "zoom the pane"), ("=", "resize panes"), ("Esc", "close a dialog"), ("Ctrl-C", "quit")];

const SAFETY: &[&str] = &[
    "Orders always ask for confirmation before anything is sent.",
    "Read-only profiles cannot send orders; write screens refuse up front.",
    "Nothing is retried: if a request times out, check the order book before trying again.",
];

pub fn open_help(cx: &mut Cx, view_hints: Vec<(&'static str, &'static str)>) {
    cx.open(Box::new(Help { view_hints }));
}

struct Help {
    view_hints: Vec<(&'static str, &'static str)>,
}

fn key_lines<'a>(t: &crate::tui::theme::Theme, rows: &[(&'a str, &'a str)], key_w: usize) -> Vec<Line<'a>> {
    rows.iter()
        .map(|(k, a)| {
            Line::from(vec![
                Span::styled(format!("{k:<key_w$}"), Style::new().fg(t.accent).add_modifier(Modifier::BOLD)),
                Span::styled((*a).to_string(), Style::new().fg(t.fg)),
            ])
        })
        .collect()
}

impl Modal for Help {
    fn id(&self) -> &'static str {
        "help"
    }

    fn on_key(&mut self, key: KeyEvent, cx: &mut Cx) {
        if matches!(key.code, KeyCode::Esc | KeyCode::Char('?') | KeyCode::Char('q') | KeyCode::Enter) {
            cx.close_modal();
        }
    }

    fn render(&mut self, f: &mut Frame, area: Rect, cx: &Cx) {
        let t = &cx.theme;
        let global: Vec<(&str, &str)> = crate::tui::GLOBAL_KEYS.iter().copied().chain(EXTRA_GLOBAL.iter().copied()).collect();
        let screen_rows = self.view_hints.len().max(1);
        let rows = global.len().max(screen_rows) as u16;
        let w = area.width.saturating_sub(4).clamp(20, 84);
        let safety_h = SAFETY.len() as u16 + 1;
        // border 2 + header 1 + rows + gap 1 + safety header 1 + safety + gap 1 + hint 1
        let h = (rows + safety_h + 8).min(area.height);
        let r = centered(area, w, h);
        let inner = modal_frame(f, r, t, "Help");
        if inner.height < 4 {
            return;
        }
        let [cols, safety, hint] = Layout::vertical([Constraint::Length(rows + 1), Constraint::Min(1), Constraint::Length(1)]).areas(inner);
        let [left, _, right] = Layout::horizontal([Constraint::Percentage(50), Constraint::Length(2), Constraint::Percentage(50)]).areas(cols);

        let head = |s: &'static str| Line::from(Span::styled(s, Style::new().fg(t.muted).add_modifier(Modifier::BOLD)));
        let mut l = vec![head("EVERYWHERE")];
        l.extend(key_lines(t, &global, 13));
        f.render_widget(Paragraph::new(l), left);

        let mut r = vec![head("THIS SCREEN")];
        if self.view_hints.is_empty() {
            r.push(Line::from(Span::styled("No extra keys here.", t.muted())));
        } else {
            r.extend(key_lines(t, &self.view_hints, 13));
        }
        f.render_widget(Paragraph::new(r), right);

        let mut s = vec![head("SAFETY")];
        s.extend(SAFETY.iter().map(|x| Line::from(Span::styled(format!("- {x}"), Style::new().fg(t.fg)))));
        f.render_widget(Paragraph::new(s).wrap(Wrap { trim: false }), Rect { y: safety.y + 1, height: safety.height.saturating_sub(1), ..safety });
        f.render_widget(Paragraph::new(hint_line(t, &[("Esc / ?", "close")])), hint);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::widgets::{snapshot, test_cx};
    use ratatui::crossterm::event::KeyModifiers;

    #[test]
    fn snapshots() {
        let show = std::env::var_os("PF_SNAPSHOT").is_some();
        let hints = vec![("Enter", "open"), ("/", "filter"), ("w", "add to watchlist"), ("d", "remove")];
        for (w, h) in [(120u16, 32u16), (80, 24)] {
            let cx = test_cx();
            let mut m = Help { view_hints: hints.clone() };
            let s = snapshot(w, h, |f| m.render(f, f.area(), &cx));
            if show {
                println!("--- help {w}x{h}\n{s}");
            }
            assert!(s.contains("EVERYWHERE") && s.contains("THIS SCREEN") && s.contains("SAFETY") && s.contains("watchlist"));
            assert!(s.contains("nothing is retried") || s.contains("Nothing is retried"));
        }
        for (w, h) in [(20u16, 6u16), (250, 70), (1, 1)] {
            let cx = test_cx();
            let mut m = Help { view_hints: vec![] };
            let _ = snapshot(w, h, |f| m.render(f, f.area(), &cx));
        }
    }

    #[test]
    fn closes() {
        let mut cx = test_cx();
        let mut m = Help { view_hints: vec![] };
        m.on_key(KeyEvent::new(KeyCode::Char('?'), KeyModifiers::NONE), &mut cx);
        assert!(cx.req_close_modal);
    }
}
