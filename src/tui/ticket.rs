//! Order ticket modal: place a new order or modify an open one. Pure form logic lives in `ticket/form.rs`.
//!
//! Flow: edit fields (live validation, debounced margin / charges preview) -> review step -> one `app.send` in a job.
//! Nothing is ever retried: an uncertain failure tells the user to check Orders first.

mod form;

use crate::cmd_trade::{self, Preview};
use crate::error::Result;
use crate::instruments::Instrument;
use crate::out;
use crate::planner::{Plan, Ticket as Order};
use crate::tui::core::{Cx, JobDone, Modal};
use crate::tui::theme::Theme;
use crate::tui::widgets;
use crate::util::{Row, num, s};
use crate::wire;
use form::{Eval, Field, Form, Market, OTYPES, otype_label};
use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::{Alignment, Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph, Wrap};
use std::time::{Duration, Instant};

const DEBOUNCE: Duration = Duration::from_millis(400);

/// What is shown in the review step and handed to the send job.
struct Pending {
    order: Order,
    plan: Plan,
    summary: String,
    ltp: Option<f64>,
    margin: Option<f64>,
}

enum Stage {
    Edit,
    Confirm(Box<Pending>),
    Sending(Box<Pending>),
}

struct SendRes {
    id: Option<String>,
}

pub struct Ticket {
    f: Form,
    focus: Field,
    /// First keystroke on a freshly focused numeric field replaces its text.
    fresh: bool,
    stage: Stage,
    /// Error from the last send attempt (shown inline; the modal stays open).
    error: Option<String>,
    preview: Option<(String, Preview)>,
    pv_seq: u64,
    pv_pending: Option<u64>,
    fp_seen: String,
    fp_at: Instant,
    fp_requested: String,
}

impl Ticket {
    /// New order for `inst`. side 1 = buy, -1 = sell.
    pub fn new(inst: Instrument, side: i8, cx: &Cx) -> Ticket {
        let ltp = cx.ltp(&inst);
        let f = Form::new(inst.clone(), side, ltp);
        let t = Ticket::from_form(f, Field::Qty);
        cx.feed.sub_inst(&inst, crate::feed::FeedMode::MarketData);
        cx.feed.sub_inst(&inst, crate::feed::FeedMode::SnapQuote);
        cx.jobs.spawn::<bool, _>("ticket", "amo", move |app| {
            app.session()?;
            let rows = app.session_rows()?;
            Ok(wire::is_amo_window(&rows, crate::instruments::exchange_name(inst.exchange), crate::util::now_ms()))
        });
        t
    }

    /// Modify an open order: `order` is the order-book row (as returned by `App::orders` / `App::find_order`).
    pub fn modify(inst: Instrument, order: crate::util::Row, cx: &Cx) -> Ticket {
        cx.feed.sub_inst(&inst, crate::feed::FeedMode::MarketData);
        cx.feed.sub_inst(&inst, crate::feed::FeedMode::SnapQuote);
        let ltp = cx.ltp(&inst);
        Ticket::from_form(Form::for_modify(inst, order, ltp), Field::Qty)
    }

    fn from_form(f: Form, focus: Field) -> Ticket {
        Ticket {
            f,
            focus,
            fresh: true,
            stage: Stage::Edit,
            error: None,
            preview: None,
            pv_seq: 0,
            pv_pending: None,
            fp_seen: String::new(),
            fp_at: Instant::now(),
            fp_requested: String::new(),
        }
    }

    fn market(&self, cx: &Cx) -> Market {
        let t = cx.tick_of(&self.f.inst);
        let band = match t {
            Some(t) => match (t.lower_circuit, t.upper_circuit) {
                (Some(lo), Some(hi)) if hi > 0.0 && hi > lo => Some((lo, hi)),
                _ => self.f.inst.dpr,
            },
            None => self.f.inst.dpr,
        };
        Market { ltp: t.and_then(|t| t.ltp).filter(|x| *x > 0.0), band }
    }

    fn client_id(cx: &Cx) -> String {
        cx.account.as_ref().map(|a| a.client_id.clone()).filter(|c| !c.is_empty()).unwrap_or_else(|| "preview".into())
    }

    fn eval(&self, cx: &Cx) -> Eval {
        self.f.evaluate(&self.market(cx), &Self::client_id(cx))
    }

    fn fingerprint(&self, ev: &Eval) -> String {
        if ev.plan.is_ok() { format!("{:?}|{}", ev.order, self.f.amo) } else { String::new() }
    }

    /// Debounced preview fetch: runs once the inputs have been stable and valid for ~400 ms.
    fn pump(&mut self, cx: &Cx, ev: &Eval) {
        if !matches!(self.stage, Stage::Edit) {
            return;
        }
        let fp = self.fingerprint(ev);
        if fp != self.fp_seen {
            self.fp_seen = fp.clone();
            self.fp_at = Instant::now();
        }
        if fp.is_empty() || fp == self.fp_requested || self.fp_at.elapsed() < DEBOUNCE {
            return;
        }
        self.fp_requested = fp;
        self.pv_seq += 1;
        self.pv_pending = Some(self.pv_seq);
        let (o, inst) = (ev.order.clone(), self.f.inst.clone());
        let ltp = self.market(cx).ltp.unwrap_or(0.0);
        cx.jobs.spawn::<Preview, _>("ticket", format!("preview:{}", self.pv_seq), move |app| {
            let ltp = if ltp > 0.0 { ltp } else { app.ltp(&inst).unwrap_or(0.0) };
            Ok(cmd_trade::preview(app, &o, &inst, ltp))
        });
    }

    fn move_focus(&mut self, dir: i32) {
        let vis = self.f.visible();
        let i = vis.iter().position(|x| *x == self.focus).unwrap_or(0) as i32;
        self.focus = vis[(i + dir).rem_euclid(vis.len() as i32) as usize];
        self.fresh = true;
    }

    fn fix_focus(&mut self) {
        if !self.f.visible().contains(&self.focus) {
            self.focus = Field::Qty;
        }
    }

    fn submit(&mut self, cx: &mut Cx) {
        if cx.read_only {
            cx.warn("Read-only profile: sending is disabled");
            return;
        }
        self.f.attempted = true;
        self.error = None;
        let ev = self.eval(cx);
        if let Some(e) = ev.errors.first() {
            self.focus = e.field;
            self.fresh = true;
            return;
        }
        let fp = self.fingerprint(&ev);
        let plan = match ev.plan {
            Ok(p) => p,
            Err(m) => {
                self.error = Some(m);
                return;
            }
        };
        let margin = self.preview.as_ref().filter(|(pfp, _)| *pfp == fp).and_then(|(_, p)| p.margin);
        let summary = form::summary(&self.f, &ev.order, &plan, margin);
        let ltp = self.market(cx).ltp;
        self.stage = Stage::Confirm(Box::new(Pending { order: ev.order, plan, summary, ltp, margin }));
    }

    fn send(&mut self, cx: &mut Cx) {
        let Stage::Confirm(p) = std::mem::replace(&mut self.stage, Stage::Edit) else { return };
        if cx.read_only {
            return;
        }
        let (inst, row, amo) = (self.f.inst.clone(), self.f.row.clone(), self.f.amo);
        let (order, ltp) = (p.order.clone(), p.ltp);
        cx.jobs.spawn::<SendRes, _>("ticket", "send", move |app| {
            let c = app.session()?;
            let (amo, parent) = match &row {
                Some(r) => (amo, parent_ref(app, r)?),
                None => {
                    let ex = crate::instruments::exchange_name(inst.exchange);
                    (app.session_rows().map(|rows| wire::is_amo_window(&rows, ex, crate::util::now_ms())).unwrap_or(amo), None)
                }
            };
            let plan = form::build_plan(&inst, row.as_ref(), amo, &order, &c, ltp, parent)?;
            let resp = app.send(&plan)?; // exactly once, never retried
            Ok(SendRes { id: cmd_trade::order_id(&resp) })
        });
        self.stage = Stage::Sending(p);
    }

    fn on_edit_key(&mut self, key: KeyEvent, cx: &mut Cx) {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let ltp = self.market(cx).ltp;
        match key.code {
            KeyCode::Esc => cx.close_modal(),
            KeyCode::Char('s') if ctrl => self.submit(cx),
            KeyCode::Char('u') if ctrl => self.f.clear(self.focus),
            KeyCode::Tab => self.move_focus(1),
            KeyCode::BackTab => self.move_focus(-1),
            KeyCode::Up | KeyCode::Down => {
                let d = if key.code == KeyCode::Up { 1 } else { -1 };
                if self.focus.numeric() {
                    self.f.step(self.focus, d, ltp);
                    self.fresh = false;
                } else {
                    self.move_focus(-d);
                }
            }
            KeyCode::Left | KeyCode::Right => {
                let d = if key.code == KeyCode::Right { 1 } else { -1 };
                self.f.cycle(self.focus, d, ltp);
                self.fix_focus();
            }
            KeyCode::Char(' ') if !self.focus.numeric() => {
                if self.focus == Field::Submit {
                    self.submit(cx);
                } else {
                    self.f.cycle(self.focus, 1, ltp);
                    self.fix_focus();
                }
            }
            KeyCode::Enter => match self.focus {
                Field::Submit => self.submit(cx),
                Field::Advanced => {
                    self.f.cycle(Field::Advanced, 1, ltp);
                    self.fix_focus();
                }
                _ => self.move_focus(1),
            },
            KeyCode::Backspace => {
                self.f.backspace(self.focus);
                self.fresh = false;
            }
            KeyCode::Char(c) if !ctrl && !key.modifiers.contains(KeyModifiers::ALT) => {
                if self.focus.numeric() {
                    self.f.type_char(self.focus, c, self.fresh);
                    self.fresh = false;
                } else {
                    match c.to_ascii_lowercase() {
                        'b' if !self.f.is_modify() && self.f.side < 0 => self.f.cycle(Field::Side, 1, ltp),
                        's' if !self.f.is_modify() && self.f.side > 0 => self.f.cycle(Field::Side, 1, ltp),
                        'a' => {
                            self.f.cycle(Field::Advanced, 1, ltp);
                            self.fix_focus();
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
}

/// Entry price of the parent order when modifying a BO / CO child leg (same lookup as `pf modify`).
fn parent_ref(app: &mut crate::app::App, row: &Row) -> Result<Option<f64>> {
    let exec = wire::exec_type(row);
    let leg = s(row.get("legOrderIndicator")).to_ascii_uppercase();
    if !(exec == "BO" || exec == "CO") || !(leg == "SECOND" || leg == "THIRD") {
        return Ok(None);
    }
    let oms = s(row.get("omsOrderId"));
    Ok(app
        .orders(true)?
        .into_iter()
        .chain(app.orders(false)?)
        .find(|r| s(r.get("omsOrderId")) == oms && matches!(s(r.get("legOrderIndicator")).to_ascii_uppercase().as_str(), "ENTRY" | ""))
        .map(|r| [r.get("averagePrice"), r.get("price")].iter().map(|v| num(*v)).find(|x| *x > 0.0).unwrap_or(0.0))
        .filter(|x| *x > 0.0))
}

impl Modal for Ticket {
    fn id(&self) -> &'static str {
        "ticket"
    }

    fn on_key(&mut self, key: KeyEvent, cx: &mut Cx) {
        match &self.stage {
            Stage::Sending(_) => {}
            Stage::Confirm(_) => match key.code {
                KeyCode::Char('y') | KeyCode::Char('Y') | KeyCode::Enter => self.send(cx),
                KeyCode::Esc | KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Backspace => self.stage = Stage::Edit,
                _ => {}
            },
            Stage::Edit => self.on_edit_key(key, cx),
        }
    }

    fn on_job(&mut self, done: JobDone, cx: &mut Cx) {
        let tag = done.tag.clone();
        if tag == "amo" {
            if let Ok(v) = done.take::<bool>()
                && !self.f.is_modify()
            {
                self.f.amo = v;
            }
        } else if let Some(seq) = tag.strip_prefix("preview:").and_then(|x| x.parse::<u64>().ok()) {
            if self.pv_pending == Some(seq) {
                self.pv_pending = None;
                if let Ok(p) = done.take::<Preview>() {
                    self.preview = Some((self.fp_requested.clone(), p));
                }
            }
        } else if tag == "send" {
            let modify = self.f.is_modify();
            match done.take::<SendRes>() {
                Ok(r) => {
                    let id = r.id.map(|i| format!(": {i}")).unwrap_or_default();
                    cx.success(if modify { format!("Order modified{id}") } else { format!("Order placed{id}") });
                    cx.close_modal();
                }
                Err(e) if e.kind() == "OutcomeUnknown" => {
                    cx.warn("Outcome unknown: the order may or may not have been applied. Check Orders before retrying.");
                    cx.close_modal();
                }
                Err(e) => {
                    let mut m = e.to_string();
                    if let Some(h) = e.hint() {
                        m.push_str(&format!(" · {h}"));
                    }
                    self.error = Some(m);
                    self.stage = Stage::Edit;
                }
            }
        }
    }

    fn on_tick(&mut self, exchange: u8, token: u32, cx: &mut Cx) {
        if exchange != self.f.inst.exchange || u64::from(token) != self.f.inst.token {
            return;
        }
        // Prefill the price once the first tick arrives (untouched field only).
        if self.f.shows_price()
            && !self.f.is_modify()
            && self.f.price.trim().is_empty()
            && !self.f.touched.contains(&Field::Price)
            && let Some(l) = self.market(cx).ltp
        {
            self.f.price = form::fmt_px(form::round_tick(l, self.f.inst.tick_size), self.f.inst.tick_size);
        }
    }

    fn render(&mut self, f: &mut Frame, area: Rect, cx: &Cx) {
        let ev = self.eval(cx);
        self.pump(cx, &ev);
        let t = &cx.theme;
        let r = widgets::centered(area, 72, 24);
        let title = if self.f.is_modify() { "Modify order" } else { "Order ticket" };
        let inner = widgets::modal_frame(f, r, t, title);
        if inner.width < 36 || inner.height < 9 {
            widgets::empty(f, inner, t, "Terminal too small for the ticket");
            return;
        }
        let mk = self.market(cx);
        let [head, badge, body, msg, hints] =
            Layout::vertical([Constraint::Length(1), Constraint::Length(1), Constraint::Min(1), Constraint::Length(1), Constraint::Length(1)]).areas(inner);
        self.render_header(f, head, cx, &mk);
        self.render_badge(f, badge, cx);
        match &self.stage {
            Stage::Edit => {
                let wide = body.width >= 62;
                let lw = if wide { 41 } else { body.width };
                self.render_form(f, Rect { width: lw, ..body }, cx, &ev);
                if wide {
                    self.render_side(f, Rect { x: body.x + lw, width: body.width - lw, ..body }, cx, &ev, &mk);
                }
            }
            Stage::Confirm(p) => self.render_confirm(f, body, cx, p, false),
            Stage::Sending(p) => self.render_confirm(f, body, cx, p, true),
        }
        let warn = Style::new().fg(t.warn);
        let mut mline: Option<Line> = None;
        if let Some(e) = &self.error {
            mline = Some(Line::from(Span::styled(format!("✗ {e}"), t.down())));
        } else if matches!(self.stage, Stage::Edit) {
            let short = self.preview.as_ref().and_then(|(_, p)| Some((p.margin?, p.available?))).filter(|(m, a)| m > a);
            if let Err(m) = &ev.plan
                && !m.is_empty()
            {
                mline = Some(Line::from(Span::styled(format!("✗ {m}"), t.down())));
            } else if let Some((m, a)) = short {
                mline = Some(Line::from(Span::styled(format!("⚠ Margin short by ₹{}", out::money(m - a, 2)), warn)));
            } else if let Some(w) = ev.warns.iter().find(|w| w.field == Field::Submit) {
                mline = Some(Line::from(Span::styled(format!("⚠ {}", w.msg), warn)));
            }
        }
        if let Some(l) = mline {
            f.render_widget(Paragraph::new(l), msg);
        }
        let hl = match &self.stage {
            Stage::Edit => widgets::hint_line(t, &[("Tab", "next"), ("←→", "change"), ("↑↓", "step"), ("^S", "review"), ("Esc", "close")]),
            Stage::Confirm(_) => widgets::hint_line(t, &[("Enter/y", "send"), ("Esc", "back to edit")]),
            Stage::Sending(_) => Line::from(Span::styled("Waiting for the exchange response", t.muted())),
        };
        f.render_widget(Paragraph::new(hl), hints);
    }
}

/* ------------------------------------------------------------------ rendering */

fn pad(sv: &str, w: usize) -> String {
    let n = sv.chars().count();
    if n >= w { sv.chars().take(w).collect() } else { format!("{sv}{}", " ".repeat(w - n)) }
}

/// Segmented choice: the selected option is a filled chip (side colour when given).
fn choice(t: &Theme, opts: &[(&str, bool)], focused: bool, sel_bg: Option<Color>) -> Vec<Span<'static>> {
    let mut v = vec![];
    for (label, on) in opts {
        let st = if *on {
            let bg = sel_bg.unwrap_or(if focused { t.accent } else { t.surface2 });
            let fg = if focused || sel_bg.is_some() { t.on_accent } else { t.fg };
            Style::new().fg(fg).bg(bg).add_modifier(Modifier::BOLD)
        } else {
            t.muted()
        };
        v.push(Span::styled(format!(" {label} "), st));
        v.push(Span::raw(" "));
    }
    v
}

fn input(t: &Theme, text: &str, w: usize, focused: bool, fresh: bool) -> Span<'static> {
    if focused && fresh && !text.is_empty() {
        return Span::styled(pad(&format!(" {text}"), w), Style::new().fg(t.on_accent).bg(t.accent));
    }
    let body = if focused { format!(" {text}▏") } else { format!(" {text}") };
    let st = if focused { Style::new().fg(t.fg).bg(t.selection).add_modifier(Modifier::BOLD) } else { Style::new().fg(t.fg).bg(t.surface2) };
    Span::styled(pad(&body, w), st)
}

fn marker(t: &Theme, focused: bool, label: &str) -> Vec<Span<'static>> {
    vec![
        Span::styled(if focused { "▎" } else { " " }, t.accent()),
        Span::styled(format!("{label:<9}"), if focused { Style::new().fg(t.fg).add_modifier(Modifier::BOLD) } else { t.muted() }),
    ]
}

impl Ticket {
    fn render_header(&self, f: &mut Frame, area: Rect, cx: &Cx, mk: &Market) {
        let t = &cx.theme;
        let bg = if self.f.side > 0 { t.buy } else { t.sell };
        let st = Style::new().fg(t.on_accent).bg(bg).add_modifier(Modifier::BOLD);
        let verb = if self.f.side > 0 { "BUY" } else { "SELL" };
        let verb = if self.f.is_modify() { format!("MODIFY {verb}") } else { verb.to_string() };
        let mut left = format!(" {verb} {} · {}", self.f.inst.label(), self.f.ex());
        if self.f.amo {
            left.push_str("  [AMO]");
        }
        let tick = cx.tick_of(&self.f.inst);
        let right = match mk.ltp {
            Some(l) => {
                let tail = match tick.and_then(|t| t.change) {
                    Some(c) if l - c != 0.0 => format!("  {} ({})", out::signed_money(c), out::pct(c / (l - c) * 100.0)),
                    _ => String::new(),
                };
                format!("₹{}{tail} ", widgets::price(l, self.f.inst.tick_size))
            }
            None => "LTP — ".to_string(),
        };
        let gap = (area.width as usize).saturating_sub(left.chars().count() + right.chars().count());
        let line = Line::from(vec![Span::styled(left, st), Span::styled(" ".repeat(gap), st), Span::styled(right, Style::new().fg(t.on_accent).bg(bg))]);
        f.render_widget(Paragraph::new(line).style(Style::new().bg(bg)), area);
    }

    fn render_badge(&self, f: &mut Frame, area: Rect, cx: &Cx) {
        let t = &cx.theme;
        if cx.read_only {
            let st = Style::new().fg(t.bg).bg(t.warn).add_modifier(Modifier::BOLD);
            f.render_widget(Paragraph::new(Line::from(Span::styled(" READ-ONLY PROFILE: sending is disabled (preview only) ", st))), area);
            return;
        }
        let i = &self.f.inst;
        let mut parts = vec![format!("{} {}", self.f.ex(), i.instrument_type)];
        if self.f.lot() > 1.0 {
            parts.push(format!("lot {}", out::money(self.f.lot(), 0)));
        }
        parts.push(format!("tick {}", crate::instruments::trim_num(i.tick_size)));
        if let Some(fq) = i.freeze_qty {
            parts.push(format!("freeze {}", out::money(fq as f64, 0)));
        }
        if let Some(sv) = &i.surveillance {
            parts.push(format!("⚠ {sv}"));
        }
        f.render_widget(Paragraph::new(Line::from(Span::styled(format!(" {}", parts.join(" · ")), t.muted()))), area);
    }

    fn render_form(&self, f: &mut Frame, area: Rect, cx: &Cx, ev: &Eval) {
        let t = &cx.theme;
        let fm = &self.f;
        let side_bg = if fm.side > 0 { t.buy } else { t.sell };
        let mut lines: Vec<Line> = vec![];
        let show_quiet = |fld: Field| fm.attempted || fm.touched.contains(&fld);
        let indent = " ".repeat(10);
        if fm.is_modify() {
            let mut sp = marker(t, false, "Product");
            sp.push(Span::styled(format!("{} · {} (fixed)", fm.product_name(), if fm.side > 0 { "BUY" } else { "SELL" }), t.muted()));
            lines.push(Line::from(sp));
        }
        for fld in fm.visible() {
            let foc = fld == self.focus;
            let fresh = foc && self.fresh;
            let mut spans = vec![];
            match fld {
                Field::Side => {
                    spans.extend(marker(t, foc, "Side"));
                    spans.extend(choice(t, &[("BUY", fm.side > 0)], foc, (fm.side > 0).then_some(t.buy)));
                    spans.extend(choice(t, &[("SELL", fm.side < 0)], foc, (fm.side < 0).then_some(t.sell)));
                    spans.push(Span::styled(" b / s", t.faint()));
                }
                Field::Product => {
                    spans.extend(marker(t, foc, "Product"));
                    let opts: Vec<(&str, bool)> = fm.products.iter().enumerate().map(|(i, p)| (*p, i == fm.product)).collect();
                    spans.extend(choice(t, &opts, foc, None));
                    let d = match fm.product_name() {
                        "CNC" => "Delivery",
                        "MIS" => "Intraday",
                        "NRML" => "Carry",
                        "MTF" => "Margin fund",
                        _ => "",
                    };
                    spans.push(Span::styled(d, t.faint()));
                }
                Field::Type => {
                    spans.extend(marker(t, foc, "Type"));
                    let opts: Vec<(&str, bool)> = OTYPES.iter().map(|o| (otype_label(*o), *o == fm.otype)).collect();
                    spans.extend(choice(t, &opts, foc, None));
                }
                Field::Qty => {
                    spans.extend(marker(t, foc, "Quantity"));
                    spans.push(input(t, &fm.qty, 10, foc, fresh));
                    let unit = if fm.lots_mode() { format!("  lots · 1 lot = {}", out::money(fm.lot(), 0)) } else { "  shares".to_string() };
                    spans.push(Span::styled(unit, t.muted()));
                }
                Field::Price => {
                    spans.extend(marker(t, foc, "Price"));
                    spans.push(input(t, &fm.price, 10, foc, fresh));
                    spans.push(Span::styled("  ₹ · ↑↓ by tick", t.faint()));
                }
                Field::Trigger => {
                    spans.extend(marker(t, foc, "Trigger"));
                    spans.push(input(t, &fm.trigger, 10, foc, fresh));
                    spans.push(Span::styled("  ₹ · ↑↓ by tick", t.faint()));
                }
                Field::Validity => {
                    spans.extend(marker(t, foc, "Validity"));
                    spans.extend(choice(t, &[("DAY", !fm.ioc), ("IOC", fm.ioc)], foc, None));
                }
                Field::Advanced => {
                    spans.extend(marker(t, foc, "Advanced"));
                    let st = if foc { Style::new().fg(t.accent).add_modifier(Modifier::BOLD) } else { t.muted() };
                    spans.push(Span::styled(format!("{} Stop-loss & target", if fm.advanced { "▾" } else { "▸" }), st));
                    spans.push(Span::styled("  a", t.faint()));
                }
                Field::StopLoss => {
                    spans.extend(marker(t, foc, "Stop-loss"));
                    spans.push(input(t, &fm.sl, 10, foc, fresh));
                    spans.push(Span::styled("  optional", t.faint()));
                }
                Field::Target => {
                    spans.extend(marker(t, foc, "Target"));
                    spans.push(input(t, &fm.target, 10, foc, fresh));
                    spans.push(Span::styled("  optional", t.faint()));
                }
                Field::Submit => continue,
            }
            lines.push(Line::from(spans));
            if fld == Field::Qty
                && fm.lots_mode()
                && let Some(u) = fm.units().filter(|u| *u > 0.0)
            {
                lines.push(Line::from(Span::styled(format!("{indent}= {} qty", out::money(u, 0)), t.faint())));
            }
            let note_field = if fld == Field::Advanced { Field::StopLoss } else { fld };
            if let Some(e) = ev.error_for(fld, show_quiet(fld)) {
                lines.push(Line::from(Span::styled(format!("{indent}✗ {e}"), t.down())));
            } else if let Some(w) = ev.warn_for(note_field).filter(|_| fld != Field::Advanced || !fm.advanced) {
                lines.push(Line::from(Span::styled(format!("{indent}⚠ {w}"), Style::new().fg(t.warn))));
            }
        }
        let foc = self.focus == Field::Submit;
        let label = format!(" {} {} order ", if fm.is_modify() { "Send modified" } else { "Review" }, if fm.side > 0 { "BUY" } else { "SELL" });
        let (fgc, bgc) = if cx.read_only {
            (t.faint, t.surface2)
        } else if ev.ok() || !fm.attempted {
            (t.on_accent, side_bg)
        } else {
            (t.muted, t.surface2)
        };
        let mut bst = Style::new().fg(fgc).bg(bgc).add_modifier(Modifier::BOLD);
        if foc {
            bst = bst.add_modifier(Modifier::UNDERLINED);
        }
        let btn = Line::from(vec![Span::styled(if foc { "▎" } else { " " }, t.accent()), Span::raw("         "), Span::styled(label, bst)]);
        if lines.len() + 2 <= area.height as usize {
            lines.push(Line::default());
        }
        lines.push(btn);
        f.render_widget(Paragraph::new(lines), area);
    }

    fn render_side(&self, f: &mut Frame, area: Rect, cx: &Cx, ev: &Eval, mk: &Market) {
        let t = &cx.theme;
        let blk = Block::new().borders(Borders::LEFT).border_style(t.border(false));
        let inner = blk.inner(area);
        f.render_widget(blk, area);
        let inner = Rect { x: inner.x + 1, width: inner.width.saturating_sub(1), ..inner };
        let w = inner.width as usize;
        let tick = self.f.inst.tick_size;
        let tk = cx.tick_of(&self.f.inst);
        let h = inner.height as usize;
        let levels = if h >= 16 {
            3
        } else if h >= 13 {
            2
        } else {
            1
        };
        let mut l: Vec<Line> = vec![];
        let head = |txt: &str, extra: Option<Span<'static>>| {
            let mut v = vec![Span::styled(txt.to_string(), Style::new().fg(t.muted).add_modifier(Modifier::BOLD))];
            v.extend(extra);
            Line::from(v)
        };
        l.push(head("DEPTH", None));
        let asks: Vec<crate::feed::Level> = tk.map(|x| x.asks.iter().take(levels).copied().collect()).unwrap_or_default();
        let bids: Vec<crate::feed::Level> = tk.map(|x| x.bids.iter().take(levels).copied().collect()).unwrap_or_default();
        let lvl = |name: &str, lv: Option<&crate::feed::Level>, col: Color| match lv {
            Some(v) => Line::from(vec![
                Span::styled(format!("{name} "), Style::new().fg(col)),
                Span::styled(format!("{:>10}", widgets::price(v.price, tick)), Style::new().fg(col).add_modifier(Modifier::BOLD)),
                Span::styled(format!(" × {}", out::money(f64::from(v.qty), 0)), t.muted()),
            ]),
            None => Line::from(vec![Span::styled(format!("{name} "), Style::new().fg(col)), Span::styled(format!("{:>10}", "—"), t.faint())]),
        };
        for i in (0..levels).rev() {
            l.push(lvl("ASK", asks.get(i), t.sell));
        }
        for i in 0..levels {
            l.push(lvl("BID", bids.get(i), t.buy));
        }
        let band = match mk.band {
            Some((lo, hi)) => format!("{} – {}", widgets::price(lo, tick), widgets::price(hi, tick)),
            None => "—".into(),
        };
        l.push(Line::from(vec![Span::styled("Band ", t.muted()), Span::styled(band, t.base())]));
        l.push(Line::default());

        let cur_fp = self.fingerprint(ev);
        let loading = !cur_fp.is_empty() && self.preview.as_ref().map(|(fp, _)| *fp != cur_fp).unwrap_or(true);
        let spin = if loading { Span::styled(format!(" {}", widgets::spinner(cx.frame)), t.accent()) } else { Span::raw("") };
        l.push(head("ESTIMATE", Some(spin)));
        let vs = if loading { t.muted() } else { t.base() };
        let rs = |n: f64| format!("₹{}", out::money(n, 2));
        let kv = |k: &str, v: Option<String>, st: Style| {
            let v = v.unwrap_or_else(|| "—".into());
            let gap = w.saturating_sub(k.chars().count() + v.chars().count()).max(1);
            Line::from(vec![Span::styled(k.to_string(), t.muted()), Span::raw(" ".repeat(gap)), Span::styled(v, st)])
        };
        let pv = self.preview.as_ref().map(|(_, p)| p).filter(|_| ev.plan.is_ok());
        l.push(kv("Order value", self.f.value(mk.ltp).map(rs), t.base()));
        l.push(kv("Margin", pv.and_then(|p| p.margin).map(rs), vs));
        l.push(kv("Charges", pv.and_then(|p| p.charges).map(rs), vs));
        l.push(kv("Available", pv.and_then(|p| p.available).map(rs), vs));
        let after = pv.and_then(|p| Some(p.available? - p.margin?));
        let ast = match after {
            Some(a) if a < 0.0 => t.down(),
            Some(_) if !loading => t.up(),
            _ => t.muted(),
        };
        l.push(kv("After order", after.map(rs), ast));
        if ev.plan.is_err() {
            l.push(Line::from(Span::styled("Fix the marked fields", t.faint())));
        }
        f.render_widget(Paragraph::new(l), inner);
    }

    fn render_confirm(&self, f: &mut Frame, area: Rect, cx: &Cx, p: &Pending, sending: bool) {
        let t = &cx.theme;
        let side_c = t.side(p.order.side);
        let rs = |n: f64| format!("₹{}", out::money(n, 2));
        let mut l: Vec<Line> = vec![
            Line::from(Span::styled("Review order", t.accent().add_modifier(Modifier::BOLD))),
            Line::default(),
            Line::from(Span::styled(p.summary.clone(), side_c.add_modifier(Modifier::BOLD))),
            Line::default(),
        ];
        let kvs: Vec<(&str, Span)> = vec![
            ("Instrument", Span::raw(format!("{} ({})", self.f.inst.label(), self.f.inst.id()))),
            ("Order value", Span::raw(self.f.value(p.ltp).map(rs).unwrap_or_else(|| "—".into()))),
            ("Margin", Span::raw(p.margin.map(rs).unwrap_or_else(|| "—".into()))),
            ("Type", Span::raw(format!("{} · {} · {}", form::otype_label(p.order.otype), if self.f.ioc { "IOC" } else { "DAY" }, p.plan.kind.to_uppercase()))),
        ];
        l.extend(widgets::kv_lines(t, kvs, 13));
        for w in &p.plan.warnings {
            l.push(Line::from(Span::styled(format!("⚠ {w}"), Style::new().fg(t.warn))));
        }
        l.push(Line::default());
        if sending {
            l.push(Line::from(Span::styled(format!("{} Sending…", widgets::spinner(cx.frame)), t.accent())));
        } else {
            let verb = if p.order.side > 0 { "BUY" } else { "SELL" };
            let bg = if p.order.side > 0 { t.buy } else { t.sell };
            l.push(Line::from(vec![
                Span::styled(format!("  Send {verb} (Enter / y)  "), Style::new().fg(t.on_accent).bg(bg).add_modifier(Modifier::BOLD)),
                Span::raw("   "),
                Span::styled("  Back (Esc)  ", Style::new().fg(t.fg).bg(t.surface2)),
            ]));
        }
        f.render_widget(Paragraph::new(l).wrap(Wrap { trim: false }).alignment(Alignment::Left), area);
    }
}

#[cfg(test)]
mod tests;
