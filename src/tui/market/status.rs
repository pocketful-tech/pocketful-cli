//! Market status strip: one line with NSE / BSE / NFO / MCX open, pre-open or closed, and the next time that matters.
//! Computed from the session rows the way `pf market` does.

use crate::tui::theme::Theme;
use crate::util::{self, Row, s};
use crate::wire;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum State {
    Open,
    PreOpen,
    Closed,
    Holiday,
    Unknown,
}

#[derive(Clone, Debug)]
pub struct ExStatus {
    pub ex: &'static str,
    pub state: State,
    pub detail: String,
}

fn parse_hm(t: &str) -> Option<i64> {
    let (h, m) = t.trim().split_once(':')?;
    let h: i64 = h.parse().ok()?;
    let m: i64 = m.get(..2).unwrap_or(m).parse().ok()?;
    Some(h * 60 + m)
}

pub fn compute(rows: &[Row], now_ms: i64) -> Vec<ExStatus> {
    let now_min = util::ist_minutes(now_ms);
    let weekend = util::ist_weekday(now_ms) >= 5;
    let mut out = vec![];
    for ex in ["NSE", "BSE", "NFO", "MCX"] {
        let all: Vec<&Row> = rows.iter().filter(|r| s(r.get("exchange")).eq_ignore_ascii_case(ex)).collect();
        if all.is_empty() {
            out.push(ExStatus { ex, state: State::Unknown, detail: String::new() });
            continue;
        }
        let mine = wire::session_rows(rows, ex);
        let holiday = all.iter().any(|r| s(r.get("isHoliday")).eq_ignore_ascii_case("YES"));
        if holiday {
            out.push(ExStatus { ex, state: State::Holiday, detail: "holiday".into() });
            continue;
        }
        if mine.is_empty() {
            out.push(ExStatus { ex, state: State::Unknown, detail: String::new() });
            continue;
        }
        let r0 = mine[0];
        let g = |k: &str| s(r0.get(k));
        let set = |v: String| Some(v).filter(|x| !x.is_empty() && x != "00:00");
        let open = set(g("bufferEndTime")).unwrap_or_else(|| if ex == "MCX" { "09:00".into() } else { "09:15".into() });
        let close = set(g("marketCloseTime")).or_else(|| set(g("postClosingEnd"))).unwrap_or_default();
        let open_min = parse_hm(&open).unwrap_or(555);
        let live = !weekend && !wire::is_amo_window(rows, ex, now_ms);
        let (state, detail) = if live {
            (State::Open, if close.is_empty() { "open".to_string() } else { format!("open till {close}") })
        } else if weekend {
            (State::Closed, "closed (weekend)".to_string())
        } else if now_min < open_min {
            let pre = ex != "MCX" && open_min - now_min <= 15;
            if pre { (State::PreOpen, format!("pre-open, opens {open}")) } else { (State::Closed, format!("closed, opens {open}")) }
        } else {
            (State::Closed, "closed".to_string())
        };
        out.push(ExStatus { ex, state, detail });
    }
    out
}

pub fn render(f: &mut Frame, area: Rect, t: &Theme, status: Option<&[ExStatus]>, failed: bool) {
    if area.height == 0 || area.width == 0 {
        return;
    }
    let bg = Style::new().bg(t.surface).fg(t.fg);
    let mut spans: Vec<Span> = vec![Span::raw(" ")];
    match status {
        Some(list) if !list.is_empty() => {
            let w = area.width as usize;
            let long: usize = list.iter().map(|e| e.ex.len() + 3 + e.detail.chars().count() + 5).sum::<usize>();
            let short: usize = list.iter().map(|e| e.ex.len() + 3 + 8 + 5).sum::<usize>();
            let show_detail = long <= w;
            let show_label = short <= w;
            for (i, e) in list.iter().enumerate() {
                if i > 0 {
                    spans.push(Span::styled("  │  ", t.faint()));
                }
                let (dot, label) = match e.state {
                    State::Open => (t.up(), "open"),
                    State::PreOpen => (Style::new().fg(t.warn), "pre-open"),
                    State::Closed => (t.muted(), "closed"),
                    State::Holiday => (t.down(), "holiday"),
                    State::Unknown => (t.faint(), "n/a"),
                };
                spans.push(Span::styled(e.ex, t.bold()));
                spans.push(Span::raw(" "));
                spans.push(Span::styled("●", dot));
                if show_detail {
                    let d = if e.detail.is_empty() { label.to_string() } else { e.detail.clone() };
                    spans.push(Span::styled(format!(" {d}"), t.muted()));
                } else if show_label {
                    spans.push(Span::styled(format!(" {label}"), t.muted()));
                }
            }
        }
        _ => spans.push(Span::styled(if failed { "Market status unavailable" } else { "Loading market status…" }, t.muted())),
    }
    f.render_widget(Paragraph::new(Line::from(spans)).style(bg), area);
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn row(ex: &str, name: &str, extra: serde_json::Value) -> Row {
        let mut r = json!({"exchange": ex, "sessionName": name, "bufferStartTime": "00:00", "bufferEndTime": "09:15", "amoStartTime": "15:45", "amoEndTime": "08:59", "marketCloseTime": "15:30", "isHoliday": "NO"});
        if let (Some(o), Some(e)) = (r.as_object_mut(), extra.as_object()) {
            for (k, v) in e {
                o.insert(k.clone(), v.clone());
            }
        }
        r.as_object().cloned().unwrap_or_default()
    }

    // 2026-12-29 is a Tuesday. IST = UTC+5:30.
    fn ist(h: i64, m: i64) -> i64 {
        let day = util::days_from_civil(2026, 12, 29);
        day * 86_400_000 + (h * 60 + m) * 60_000 - 19_800_000
    }

    #[test]
    fn open_and_closed() {
        let rows = vec![row("NSE", "amo", json!({}))];
        let o = compute(&rows, ist(11, 0));
        assert_eq!(o[0].state, State::Open);
        assert!(o[0].detail.contains("15:30"));
        let c = compute(&rows, ist(18, 0));
        assert_eq!(c[0].state, State::Closed);
        let p = compute(&rows, ist(9, 5));
        assert_eq!(p[0].state, State::PreOpen);
        assert_eq!(compute(&rows, ist(5, 0))[0].state, State::Closed);
        assert_eq!(o[1].state, State::Unknown);
    }
}
