//! Shared drawing helpers so every screen looks like one product. Use these instead of hand-rolling blocks.

use crate::out;
use crate::tui::core::Cx;
use crate::tui::theme::Theme;
use ratatui::Frame;
use ratatui::layout::{Alignment, Constraint, Flex, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Clear, Padding, Paragraph, Wrap};

/// Standard panel: rounded border, title on the left, optional right-aligned title (e.g. "12 rows · 3s ago").
pub fn panel<'a>(t: &Theme, title: &'a str, focused: bool) -> Block<'a> {
    let title_style = if focused { Style::new().fg(t.accent).add_modifier(Modifier::BOLD) } else { Style::new().fg(t.muted).add_modifier(Modifier::BOLD) };
    Block::new()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(t.border(focused))
        .title(Line::from(Span::styled(format!(" {title} "), title_style)))
        .style(Style::new().bg(t.bg).fg(t.fg))
}

/// `panel` with a right-aligned muted note in the top border.
pub fn panel_note<'a>(t: &Theme, title: &'a str, note: String, focused: bool) -> Block<'a> {
    panel(t, title, focused).title(Line::from(Span::styled(format!(" {note} "), t.muted())).alignment(Alignment::Right))
}

/// Rect of `w` x `h` centered in `area` (clamped to area).
pub fn centered(area: Rect, w: u16, h: u16) -> Rect {
    let w = w.min(area.width);
    let h = h.min(area.height);
    let [r] = Layout::horizontal([Constraint::Length(w)]).flex(Flex::Center).areas(area);
    let [r] = Layout::vertical([Constraint::Length(h)]).flex(Flex::Center).areas(r);
    r
}

/// Modal frame: clears the area and draws a raised, accent-bordered box. Returns the inner area.
pub fn modal_frame(f: &mut Frame, area: Rect, t: &Theme, title: &str) -> Rect {
    f.render_widget(Clear, area);
    let b = Block::new()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::new().fg(t.border_focus))
        .title(Line::from(Span::styled(format!(" {title} "), Style::new().fg(t.accent).add_modifier(Modifier::BOLD))))
        .padding(Padding::horizontal(1))
        .style(Style::new().bg(t.surface).fg(t.fg));
    let inner = b.inner(area);
    f.render_widget(b, area);
    inner
}

/// Centered muted message (empty states, errors) inside `area`.
pub fn empty(f: &mut Frame, area: Rect, t: &Theme, msg: &str) {
    if area.height == 0 {
        return;
    }
    let y = area.y + area.height / 2;
    let r = Rect { x: area.x, y, width: area.width, height: 1 };
    f.render_widget(Paragraph::new(Span::styled(msg.to_string(), t.muted())).alignment(Alignment::Center), r);
}

const SPIN: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
pub fn spinner(frame: u64) -> &'static str {
    SPIN[(frame / 2 % SPIN.len() as u64) as usize]
}

/// Centered "⠋ Loading …" message.
pub fn loading(f: &mut Frame, area: Rect, cx: &Cx, what: &str) {
    empty(f, area, &cx.theme, &format!("{} {what}", spinner(cx.frame)));
}

/* ----------------------------------------------------------------- numbers */

/// Indian grouping, 2 dp: 1,23,456.70
pub fn money(n: f64) -> String {
    out::money(n, 2)
}
/// Signed money: +1,234.50 / -1,234.50
pub fn signed_money(n: f64) -> String {
    out::signed_money(n)
}
/// +1.23% / -0.40%
pub fn pct(n: f64) -> String {
    out::pct(n)
}
/// Price with the instrument's tick decimals.
pub fn price(n: f64, tick: f64) -> String {
    out::price(n, tick)
}
/// 1.2K / 3.4L / 5.6Cr
pub fn compact(n: f64) -> String {
    out::compact(n)
}

/// "+12.30 (+0.45%)" coloured by sign.
pub fn change_span(t: &Theme, change: f64, pct_v: f64) -> Span<'static> {
    Span::styled(format!("{} ({})", signed_money(change), pct(pct_v)), t.signed(change))
}

/// Label/value pairs as aligned lines: "Label      value".
pub fn kv_lines<'a>(t: &Theme, rows: Vec<(&'a str, Span<'a>)>, label_w: usize) -> Vec<Line<'a>> {
    rows.into_iter().map(|(k, v)| Line::from(vec![Span::styled(format!("{k:<label_w$}"), t.muted()), v])).collect()
}

/// A horizontal bar of `frac` (0..1) in `width` cells using eighth blocks.
pub fn bar(frac: f64, width: u16) -> String {
    const P: [&str; 8] = ["", "▏", "▎", "▍", "▌", "▋", "▊", "▉"];
    let total = (frac.clamp(0.0, 1.0) * width as f64 * 8.0).round() as usize;
    let mut s = "█".repeat(total / 8);
    s.push_str(P[total % 8]);
    s
}

/// Key hint chips for footers: [(key, action)] -> "key action  key action".
pub fn hint_line<'a>(t: &Theme, hints: &[(&'a str, &'a str)]) -> Line<'a> {
    let mut v = vec![];
    for (i, (k, a)) in hints.iter().enumerate() {
        if i > 0 {
            v.push(Span::raw("  "));
        }
        v.push(Span::styled(format!(" {k} "), Style::new().fg(t.fg).bg(t.surface2).add_modifier(Modifier::BOLD)));
        v.push(Span::styled(format!(" {a}"), t.muted()));
    }
    Line::from(v)
}

/// Render the generic confirm dialog (used by `core::Confirm`).
pub fn confirm_box(f: &mut Frame, area: Rect, cx: &Cx, title: &str, lines: &[String], danger: bool, yes_focused: bool) {
    let t = &cx.theme;
    let w = lines.iter().map(|l| l.chars().count()).max().unwrap_or(20).clamp(36, 76) as u16 + 6;
    let h = lines.len() as u16 + 6;
    let r = centered(area, w, h);
    let inner = modal_frame(f, r, t, title);
    let [body, _, buttons] = Layout::vertical([Constraint::Min(1), Constraint::Length(1), Constraint::Length(1)]).areas(inner);
    let text: Vec<Line> = lines.iter().map(|l| Line::from(l.as_str())).collect();
    f.render_widget(Paragraph::new(text).wrap(Wrap { trim: false }), body);
    let yes_color = if danger { t.sell } else { t.accent };
    let btn = |label: &str, on: bool, color| {
        if on {
            Span::styled(format!("  {label}  "), Style::new().fg(t.on_accent).bg(color).add_modifier(Modifier::BOLD))
        } else {
            Span::styled(format!("  {label}  "), Style::new().fg(t.fg).bg(t.surface2))
        }
    };
    let line = Line::from(vec![btn("No (Esc)", !yes_focused, t.accent), Span::raw("   "), btn("Yes (y)", yes_focused, yes_color)]).alignment(Alignment::Right);
    f.render_widget(Paragraph::new(line), buttons);
}

/// Render any widget-drawing closure into a text snapshot (for tests: eyeball layouts without a terminal).
/// Each cell's symbol, rows joined by '\n'; trailing spaces trimmed.
#[cfg(test)]
pub fn snapshot(w: u16, h: u16, draw: impl FnOnce(&mut Frame)) -> String {
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    let mut term = Terminal::new(TestBackend::new(w, h)).expect("terminal");
    term.draw(draw).expect("draw");
    let buf = term.backend().buffer().clone();
    let mut s = String::new();
    for y in 0..h {
        let mut line = String::new();
        for x in 0..w {
            line.push_str(buf[(x, y)].symbol());
        }
        s.push_str(line.trim_end());
        s.push('\n');
    }
    s
}

/// A `Cx` for tests (no workers, no feed, default theme).
#[cfg(test)]
pub fn test_cx() -> Cx {
    use crate::cli::GlobalArgs;
    use crate::tui::core::{FeedCtl, FeedState, Jobs};
    let g = GlobalArgs { json: false, profile: None, yes: false, dry_run: false, debug: false, quiet: true, no_color: false, timeout: 20 };
    Cx {
        theme: Theme::default(),
        jobs: Jobs::null(),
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
    }
}

/// Render to a standalone HTML page with true colours (for screenshots).
#[cfg(test)]
pub fn snapshot_html(w: u16, h: u16, bg_default: ratatui::style::Color, fg_default: ratatui::style::Color, draw: impl FnOnce(&mut Frame)) -> String {
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::style::Color;
    let mut term = Terminal::new(TestBackend::new(w, h)).expect("terminal");
    term.draw(draw).expect("draw");
    let buf = term.backend().buffer().clone();
    let hex = |c: Color, d: Color| -> String {
        let c = if c == Color::Reset { d } else { c };
        match c {
            Color::Rgb(r, g, b) => format!("#{r:02x}{g:02x}{b:02x}"),
            Color::Black => "#000".into(),
            Color::White | Color::Gray => "#ddd".into(),
            Color::Red | Color::LightRed => "#e55".into(),
            Color::Green | Color::LightGreen => "#3c3".into(),
            Color::Yellow | Color::LightYellow => "#dd3".into(),
            Color::Blue | Color::LightBlue => "#58f".into(),
            Color::DarkGray => "#666".into(),
            _ => "#ccc".into(),
        }
    };
    let esc = |s: &str| s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
    let mut out = String::new();
    out.push_str(&format!(
        "<!DOCTYPE html><html><head><meta charset='utf-8'><style>body{{margin:0;background:{bg}}}pre{{margin:0;padding:10px;font:13px/1.25 'Cascadia Mono','JetBrains Mono',Consolas,monospace;color:{fg};background:{bg}}}span{{white-space:pre}}</style></head><body><pre>",
        bg = hex(bg_default, Color::Black),
        fg = hex(fg_default, Color::White)
    ));
    for y in 0..h {
        let mut x = 0;
        while x < w {
            let cell = &buf[(x, y)];
            let (fg, bg, bold) = (cell.fg, cell.bg, cell.modifier.contains(Modifier::BOLD));
            let rev = cell.modifier.contains(Modifier::REVERSED);
            let mut text = String::new();
            while x < w {
                let c = &buf[(x, y)];
                if c.fg != fg || c.bg != bg || c.modifier != cell.modifier {
                    break;
                }
                text.push_str(c.symbol());
                x += 1;
            }
            let (mut f, mut b) = (hex(fg, fg_default), hex(bg, bg_default));
            if rev {
                std::mem::swap(&mut f, &mut b);
            }
            out.push_str(&format!("<span style='color:{f};background:{b}{}'>{}</span>", if bold { ";font-weight:bold" } else { "" }, esc(&text)));
        }
        out.push('\n');
    }
    out.push_str("</pre></body></html>");
    out
}
