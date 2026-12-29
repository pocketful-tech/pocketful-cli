//! Modify-GTT dialog: edit quantity and prices, then hand the planned request to the confirm dialog.
//! Nothing is sent from here; the confirm step and `spawn_act` do that.

use super::model::GttRow;
use crate::error::Result;
use crate::instruments::Instrument;
use crate::out;
use crate::planner::{self, Ctx, OType, Plan, Ticket};
use crate::tui::core::{Cx, Modal};
use crate::tui::widgets;
use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

struct Field {
    label: &'static str,
    text: String,
    /// False until the user types: the first key replaces the prefilled value.
    touched: bool,
}

pub struct GttEdit {
    g: GttRow,
    inst: Instrument,
    client_id: String,
    fields: Vec<Field>,
    cur: usize,
    pub(super) error: Option<String>,
}

fn plain(n: f64) -> String {
    let t = format!("{n:.4}");
    t.trim_end_matches('0').trim_end_matches('.').to_string()
}

fn parse(s: &str) -> Option<f64> {
    let v = s.trim().replace(',', "").parse::<f64>().ok()?;
    (v.is_finite() && v > 0.0).then_some(v)
}

impl GttEdit {
    pub fn new(g: GttRow, inst: Instrument, client_id: String) -> GttEdit {
        let mut fields = vec![
            Field { label: "Quantity", text: plain(g.qty()), touched: false },
            Field { label: if g.is_oco() { "Target trigger" } else { "Trigger" }, text: plain(g.trigger()), touched: false },
            Field { label: if g.is_oco() { "Target price" } else { "Order price" }, text: plain(g.price()), touched: false },
        ];
        if g.is_oco() {
            fields.push(Field { label: "SL trigger", text: plain(g.sl_trigger()), touched: false });
            fields.push(Field { label: "SL price", text: plain(g.sl_price()), touched: false });
        }
        GttEdit { g, inst, client_id, fields, cur: 0, error: None }
    }

    fn values(&self) -> Option<Vec<f64>> {
        self.fields.iter().map(|f| parse(&f.text)).collect()
    }

    /// The modify request for the current field values.
    pub fn plan(&self) -> Result<Plan> {
        let Some(v) = self.values() else {
            return Err(crate::error::Error::Validation("Enter a positive number in every field".into()));
        };
        let side = if self.g.side() > 0 { 1 } else { -1 };
        let mut t = Ticket::new(side, OType::StopLimit, v[0]);
        t.stop = Some(v[1]);
        t.limit = Some(v[2]);
        t.product = "CNC".into();
        if self.g.is_oco() {
            t.sl_trigger = Some(v[3]);
            t.sl_price = Some(v[4]);
        }
        planner::plan_modify_gtt(&t, &self.g.row, &Ctx { client_id: &self.client_id, inst: &self.inst, ltp: None, amo: false })
    }

    fn submit(&mut self, cx: &mut Cx) {
        let plan = match self.plan() {
            Ok(p) => p,
            Err(e) => {
                self.error = Some(e.to_string());
                return;
            }
        };
        let v = self.values().unwrap_or_default();
        let g = &self.g;
        let mut lines = vec![
            format!("{} {} {} x {}", g.type_label(), if g.side() > 0 { "BUY" } else { "SELL" }, g.symbol(), out::money(v[0], 0)),
            format!("Trigger {} · price {}", out::money(v[1], 2), out::money(v[2], 2)),
        ];
        if g.is_oco() {
            lines.push(format!("SL trigger {} · price {}", out::money(v[3], 2), out::money(v[4], 2)));
        }
        lines.push(format!("GTT {}", g.id()));
        lines.extend(plan.warnings.iter().cloned());
        let text = format!("GTT modified: {}", g.symbol());
        cx.close_modal();
        cx.confirm("Modify GTT", lines, false, move |cx| super::spawn_act(cx, text, vec![plan]));
    }
}

impl Modal for GttEdit {
    fn id(&self) -> &'static str {
        "gtt-edit"
    }

    fn on_key(&mut self, key: KeyEvent, cx: &mut Cx) {
        if key.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) {
            return;
        }
        let n = self.fields.len();
        match key.code {
            KeyCode::Esc => cx.close_modal(),
            KeyCode::Enter => self.submit(cx),
            KeyCode::Tab | KeyCode::Down => self.cur = (self.cur + 1) % n,
            KeyCode::BackTab | KeyCode::Up => self.cur = (self.cur + n - 1) % n,
            KeyCode::Backspace => {
                let f = &mut self.fields[self.cur];
                if !f.touched {
                    f.text.clear();
                    f.touched = true;
                } else {
                    f.text.pop();
                }
                self.error = None;
            }
            KeyCode::Char(c) if c.is_ascii_digit() || c == '.' => {
                let f = &mut self.fields[self.cur];
                if !f.touched {
                    f.text.clear();
                    f.touched = true;
                }
                if f.text.len() < 12 {
                    f.text.push(c);
                }
                self.error = None;
            }
            _ => {}
        }
    }

    fn render(&mut self, f: &mut Frame, area: Rect, cx: &Cx) {
        let t = &cx.theme;
        let h = self.fields.len() as u16 + 7;
        let r = widgets::centered(area, 50, h);
        let inner = widgets::modal_frame(f, r, t, "Modify GTT");
        let mut lines = vec![
            Line::from(vec![
                Span::styled(self.g.symbol(), t.bold()),
                Span::styled(format!("  {} {} · GTT {}", self.g.type_label(), if self.g.side() > 0 { "BUY" } else { "SELL" }, self.g.id()), t.muted()),
            ]),
            Line::raw(""),
        ];
        for (i, fd) in self.fields.iter().enumerate() {
            let on = i == self.cur;
            let val = if on { format!("{}▏", fd.text) } else { fd.text.clone() };
            let st = if on { Style::new().fg(t.on_accent).bg(t.accent).add_modifier(Modifier::BOLD) } else { Style::new().bg(t.surface2) };
            lines.push(Line::from(vec![Span::styled(format!("{:<16}", fd.label), t.muted()), Span::styled(format!(" {val:<14}"), st)]));
        }
        lines.push(Line::raw(""));
        match &self.error {
            Some(e) => lines.push(Line::from(Span::styled(e.clone(), t.down()))),
            None => lines.push(Line::from(Span::styled("Tab next field · Enter review · Esc close", t.muted()))),
        }
        f.render_widget(Paragraph::new(lines), inner);
    }
}
