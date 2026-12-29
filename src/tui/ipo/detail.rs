//! Detail modal for one issue or one application: aligned label / value lines, scrollable. `o` opens the
//! prospectus in the browser when the API gave an http(s) link.

use super::render::{app_status_style, price_band, status_style, subs};
use crate::ipo::{self, Application, Ipo};
use crate::out;
use crate::tui::core::{Cx, Modal};
use crate::tui::widgets;
use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseEvent, MouseEventKind};
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Paragraph, Wrap};

const LABEL_W: usize = 18;

type Rows = Vec<(String, String, Option<Style>)>;

fn push(rows: &mut Rows, l: &str, v: String, st: Option<Style>) {
    if !v.is_empty() {
        rows.push((l.to_string(), v, st));
    }
}

pub struct DetailModal {
    title: String,
    /// (label, value, style key): style key 0 plain, 1 status colour.
    rows: Rows,
    url: Option<String>,
    scroll: u16,
}

fn date_row(label: &str, d: &str) -> Option<(String, String, Option<Style>)> {
    let v = ipo::date_long(d);
    (!v.is_empty()).then(|| (label.to_string(), v, None))
}

impl DetailModal {
    pub fn ipo(i: &Ipo, cx: &Cx) -> DetailModal {
        let t = &cx.theme;
        let mut rows: Rows = vec![];
        push(&mut rows, "Symbol", format!("{} · {}", i.symbol, i.kind()), None);
        push(&mut rows, "ISIN", i.isin.clone(), None);
        let mut st = i.status.map(|s| s.label()).unwrap_or("").to_string();
        if i.applied {
            st.push_str(" · you applied");
        }
        rows.push(("Status".into(), st, Some(status_style(t, i.status))));
        let band = price_band(i);
        push(&mut rows, "Price band", band.split_once('-').map_or(band.clone(), |(a, b)| format!("{a} to {b}")), None);
        if i.cut_off > 0.0 {
            push(&mut rows, "Cut-off price", out::money(i.cut_off, 0), None);
        }
        if i.lot > 0 {
            push(&mut rows, "Lot size", format!("{} shares", out::money(i.lot as f64, 0)), None);
        }
        if i.max_price > 0.0 {
            push(
                &mut rows,
                "Minimum amount",
                format!("{} ({} shares at the upper band)", out::money(i.min_amount(), 0), out::money(i.min_qty.max(i.lot) as f64, 0)),
                None,
            );
        }
        if i.retail_max > 0.0 {
            push(&mut rows, "Retail limit", format!("{} to {}", out::money(i.retail_min, 0), out::money(i.retail_max, 0)), None);
        }
        if i.issue_size > 0.0 {
            let crore = if i.max_price > 0.0 { format!(" (about {} at the upper band)", out::compact(i.issue_size * i.max_price)) } else { String::new() };
            push(&mut rows, "Issue size", format!("{} shares{crore}", out::money(i.issue_size, 0)), None);
        }
        if i.face_value > 0.0 {
            push(&mut rows, "Face value", out::money(i.face_value, 0), None);
        }
        let when = if i.daily_start.is_empty() { String::new() } else { format!(" · {} to {} daily", short_time(&i.daily_start), short_time(&i.daily_end)) };
        push(&mut rows, "Bidding", format!("{}{when}", ipo::window(&i.bid_start, &i.bid_end)), None);
        for (l, d) in [("Allotment", &i.allotment), ("Refund", &i.refund), ("Shares to demat", &i.demat), ("Listing", &i.listing)] {
            if let Some(r) = date_row(l, d) {
                rows.push(r);
            }
        }
        push(&mut rows, "Subscribed", subs(i.subscription), None);
        let mut px = vec![];
        if i.nse_listing_price > 0.0 {
            px.push(format!("NSE {}", out::money(i.nse_listing_price, 2)));
        }
        if i.bse_listing_price > 0.0 {
            px.push(format!("BSE {}", out::money(i.bse_listing_price, 2)));
        }
        push(&mut rows, "Listing price", px.join(" · "), None);
        push(&mut rows, "Registrar", i.registrar.clone(), None);
        let ex: Vec<&str> = [(i.nse, "NSE"), (i.bse, "BSE")].iter().filter(|e| e.0).map(|e| e.1).collect();
        push(&mut rows, "Exchanges", ex.join(" · "), None);
        DetailModal { title: i.name.clone(), rows, url: i.prospectus.clone(), scroll: 0 }
    }

    pub fn application(a: &Application, name: Option<&str>, cx: &Cx) -> DetailModal {
        let t = &cx.theme;
        let status = a.status_text();
        let mut rows: Rows = vec![];
        push(&mut rows, "Symbol", a.symbol.clone(), None);
        push(&mut rows, "Applied on", format!("{} {}", ipo::date_long(&a.time), a.time.get(11..16).unwrap_or_default()).trim().to_string(), None);
        push(&mut rows, "Status", status.clone(), Some(app_status_style(t, &status)));
        push(&mut rows, "Mode", a.mode.to_ascii_lowercase(), None);
        if a.amo {
            push(&mut rows, "Order type", "After-market (AMO)".into(), None);
        }
        push(&mut rows, "Quantity", a.qty.to_string(), None);
        push(&mut rows, "Price", if a.cut_off { format!("{} (cut-off)", out::money(a.price, 0)) } else { out::money(a.price, 0) }, None);
        push(&mut rows, "Amount", out::money(a.amount, 0), None);
        push(&mut rows, "Category", a.category.clone(), None);
        push(&mut rows, "Depository", a.depository.clone(), None);
        push(&mut rows, "Reference", a.reference.clone(), None);
        if a.allot_qty > 0 {
            push(&mut rows, "Allotted", format!("{} shares at {}", a.allot_qty, out::money(a.allot_price, 0)), None);
        }
        push(&mut rows, "Reason", a.reason.clone(), None);
        let title = match name {
            Some(n) if !n.is_empty() => format!("{n} · application"),
            _ => format!("{} · application", a.symbol),
        };
        DetailModal { title, rows, url: None, scroll: 0 }
    }

    fn lines(&self, cx: &Cx) -> Vec<Line<'static>> {
        let t = &cx.theme;
        self.rows
            .iter()
            .map(|(k, v, st)| {
                Line::from(vec![Span::styled(format!("{k:<LABEL_W$}"), t.muted()), Span::styled(v.clone(), st.unwrap_or_else(|| Style::new().fg(t.fg)))])
            })
            .collect()
    }
}

fn short_time(t: &str) -> String {
    t.get(..5).unwrap_or(t).to_string()
}

/// Open an http(s) link with the system opener. No shell is involved: the URL is one argument.
fn open_url(url: &str) -> bool {
    if !(url.starts_with("https://") || url.starts_with("http://")) || url.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return false;
    }
    let mut cmd = if cfg!(windows) {
        let mut c = std::process::Command::new("rundll32");
        c.arg("url.dll,FileProtocolHandler");
        c
    } else if cfg!(target_os = "macos") {
        std::process::Command::new("open")
    } else {
        std::process::Command::new("xdg-open")
    };
    cmd.arg(url).stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).spawn().is_ok()
}

impl Modal for DetailModal {
    fn id(&self) -> &'static str {
        "ipo-detail"
    }

    fn on_key(&mut self, key: KeyEvent, cx: &mut Cx) {
        if key.modifiers.contains(KeyModifiers::CONTROL) {
            return;
        }
        match key.code {
            KeyCode::Esc | KeyCode::Enter | KeyCode::Char('q') => cx.close_modal(),
            KeyCode::Down | KeyCode::Char('j') => self.scroll = self.scroll.saturating_add(1),
            KeyCode::Up | KeyCode::Char('k') => self.scroll = self.scroll.saturating_sub(1),
            KeyCode::PageDown => self.scroll = self.scroll.saturating_add(8),
            KeyCode::PageUp => self.scroll = self.scroll.saturating_sub(8),
            KeyCode::Char('o') => match &self.url {
                Some(u) if open_url(u) => cx.info("Opening the prospectus in your browser"),
                Some(_) => cx.warn("Could not open the link"),
                None => cx.info("No link for this issue"),
            },
            _ => {}
        }
    }

    fn on_mouse(&mut self, m: MouseEvent, _cx: &mut Cx) {
        match m.kind {
            MouseEventKind::ScrollDown => self.scroll = self.scroll.saturating_add(2),
            MouseEventKind::ScrollUp => self.scroll = self.scroll.saturating_sub(2),
            _ => {}
        }
    }

    fn render(&mut self, f: &mut Frame, area: Rect, cx: &Cx) {
        let t = &cx.theme;
        let lines = self.lines(cx);
        let w = (area.width.saturating_sub(4)).clamp(40, 84);
        let h = (lines.len() as u16 + 4).min(area.height.saturating_sub(2)).max(5);
        let r = widgets::centered(area, w, h);
        let inner = widgets::modal_frame(f, r, t, &self.title);
        if inner.height < 2 {
            return;
        }
        let body = Rect { height: inner.height - 1, ..inner };
        let max = lines.len().saturating_sub(body.height as usize) as u16;
        self.scroll = self.scroll.min(max);
        f.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }).scroll((self.scroll, 0)), body);
        let mut hints = vec![("Esc", "close"), ("j/k", "scroll")];
        if self.url.is_some() {
            hints.push(("o", "prospectus"));
        }
        let foot = Rect { y: inner.y + inner.height - 1, height: 1, ..inner };
        f.render_widget(Paragraph::new(widgets::hint_line(t, &hints)), foot);
    }
}
