//! Pure ticket form logic: field state, stepping, validation and the planner order it produces. No UI here.

use crate::error::Result;
use crate::instruments::{Instrument, exchange_name};
use crate::planner::{self, Ctx, OType, Plan, Ticket as Order};
use crate::util::{Row, num, s};
use crate::wire;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Field {
    Side,
    Product,
    Type,
    Qty,
    Price,
    Trigger,
    Validity,
    Advanced,
    StopLoss,
    Target,
    Submit,
}

impl Field {
    pub fn numeric(self) -> bool {
        matches!(self, Field::Qty | Field::Price | Field::Trigger | Field::StopLoss | Field::Target)
    }
}

/// Live market facts the form validates against.
#[derive(Clone, Copy, Default, Debug)]
pub struct Market {
    pub ltp: Option<f64>,
    pub band: Option<(f64, f64)>,
}

pub struct FieldMsg {
    pub field: Field,
    pub msg: String,
    /// Empty-input complaints stay hidden until the user touches the field or tries to send.
    pub quiet: bool,
}

pub struct Eval {
    pub errors: Vec<FieldMsg>,
    pub warns: Vec<FieldMsg>,
    pub order: Order,
    /// Planner result, only attempted once every field is valid.
    pub plan: std::result::Result<Plan, String>,
}

impl Eval {
    pub fn ok(&self) -> bool {
        self.errors.is_empty() && self.plan.is_ok()
    }
    pub fn error_for(&self, f: Field, show_quiet: bool) -> Option<&str> {
        self.errors.iter().find(|e| e.field == f && (!e.quiet || show_quiet)).map(|e| e.msg.as_str())
    }
    pub fn warn_for(&self, f: Field) -> Option<&str> {
        self.warns.iter().find(|e| e.field == f).map(|e| e.msg.as_str())
    }
}

pub const OTYPES: [OType; 4] = [OType::Limit, OType::Market, OType::StopLimit, OType::Stop];

pub fn otype_label(t: OType) -> &'static str {
    match t {
        OType::Limit => "Limit",
        OType::Market => "Market",
        OType::StopLimit => "SL",
        OType::Stop => "SL-M",
    }
}

pub struct Form {
    pub inst: Instrument,
    pub side: i8,
    /// The order row when modifying.
    pub row: Option<Row>,
    pub products: Vec<&'static str>,
    pub product: usize,
    pub otype: OType,
    pub qty: String,
    pub price: String,
    pub trigger: String,
    pub sl: String,
    pub target: String,
    pub ioc: bool,
    pub advanced: bool,
    /// Exchange is in its after-market window (set by a job for new orders, from the row when modifying).
    pub amo: bool,
    pub touched: Vec<Field>,
    pub attempted: bool,
}

pub fn fmt_px(v: f64, tick: f64) -> String {
    format!("{:.*}", crate::out::tick_dp(tick), v)
}

pub fn round_tick(v: f64, tick: f64) -> f64 {
    if tick > 0.0 { (v / tick).round() * tick } else { v }
}

fn parse(t: &str) -> Option<f64> {
    let t = t.trim();
    if t.is_empty() { None } else { t.parse::<f64>().ok().filter(|x| x.is_finite()) }
}

fn trim_qty(v: f64) -> String {
    if v.fract() == 0.0 { format!("{}", v as i64) } else { format!("{v}") }
}

impl Form {
    pub fn new(inst: Instrument, side: i8, ltp: Option<f64>) -> Form {
        let ex = exchange_name(inst.exchange);
        let mut products = if wire::is_equity(ex) { vec!["CNC", "MIS"] } else { vec!["NRML", "MIS"] };
        if wire::is_equity(ex) && inst.mtf_eligible == Some(true) {
            products.push("MTF");
        }
        let price = ltp.filter(|x| *x > 0.0).map(|l| fmt_px(round_tick(l, inst.tick_size), inst.tick_size)).unwrap_or_default();
        Form {
            inst,
            side: if side < 0 { -1 } else { 1 },
            row: None,
            products,
            product: 0,
            otype: OType::Limit,
            qty: "1".into(),
            price,
            trigger: String::new(),
            sl: String::new(),
            target: String::new(),
            ioc: false,
            advanced: false,
            amo: false,
            touched: vec![],
            attempted: false,
        }
    }

    /// Prefill from an order-book row, mirroring `cmd_trade::modify`.
    pub fn for_modify(inst: Instrument, row: Row, ltp: Option<f64>) -> Form {
        let ex = exchange_name(inst.exchange);
        let side = if s(row.get("orderSide").or_else(|| row.get("transactionType"))).eq_ignore_ascii_case("SELL") { -1 } else { 1 };
        let mut f = Form::new(inst, side, ltp);
        let lot = f.inst.lot_size.max(1) as f64;
        let tick = f.inst.tick_size;
        let units = wire::from_wire_qty(num(row.get("quantity")), lot, ex);
        f.qty = trim_qty(if f.lots_mode() { units / lot } else { units });
        let ot = OType::from_wire(&s(row.get("orderType")));
        f.otype = ot;
        let px = num(row.get("price"));
        f.price = if px > 0.0 && matches!(ot, OType::Limit | OType::StopLimit) { fmt_px(px, tick) } else { String::new() };
        let tg = num(row.get("triggerPrice"));
        f.trigger = if tg > 0.0 && matches!(ot, OType::Stop | OType::StopLimit) { fmt_px(tg, tick) } else { String::new() };
        f.ioc = s(row.get("validity")).eq_ignore_ascii_case("IOC");
        let p = s(row.get("product")).to_ascii_uppercase();
        let p = p.strip_prefix("BO_").or_else(|| p.strip_prefix("CO_")).unwrap_or(&p).to_string();
        let wp = wire::product_to_wire(&p, ex).unwrap_or(if wire::is_equity(ex) { "CNC" } else { "NRML" });
        f.products = vec![wp];
        f.product = 0;
        let exec = wire::exec_type(&row);
        f.amo = exec == "AMO";
        if exec == "BO" || exec == "CO" {
            let reference = if px > 0.0 { px } else { ltp.unwrap_or(0.0) };
            let sf = f64::from(side);
            let slv = num(row.get("stopLossValue")).abs();
            if slv != 0.0 {
                f.sl = fmt_px(reference - sf * slv, tick);
                f.advanced = true;
            }
            let sq = num(row.get("squareOffValue")).abs();
            if exec == "BO" && sq != 0.0 {
                f.target = fmt_px(reference + sf * sq, tick);
            }
        }
        f.row = Some(row);
        f
    }

    pub fn is_modify(&self) -> bool {
        self.row.is_some()
    }
    pub fn exec(&self) -> String {
        self.row.as_ref().map(wire::exec_type).unwrap_or_else(|| "REGULAR".into())
    }
    pub fn ex(&self) -> &'static str {
        exchange_name(self.inst.exchange)
    }
    pub fn lot(&self) -> f64 {
        self.inst.lot_size.max(1) as f64
    }
    /// Quantity is typed in lots (same rule the planner enforces: non-equity with a lot size above 1).
    pub fn lots_mode(&self) -> bool {
        !wire::is_equity(self.ex()) && self.lot() > 1.0
    }
    pub fn units(&self) -> Option<f64> {
        parse(&self.qty).map(|q| if self.lots_mode() { q * self.lot() } else { q })
    }
    pub fn product_name(&self) -> &'static str {
        self.products.get(self.product).copied().unwrap_or("")
    }
    pub fn shows_price(&self) -> bool {
        matches!(self.otype, OType::Limit | OType::StopLimit)
    }
    pub fn shows_trigger(&self) -> bool {
        matches!(self.otype, OType::Stop | OType::StopLimit)
    }
    pub fn can_advanced(&self) -> bool {
        !self.is_modify() || matches!(self.exec().as_str(), "BO" | "CO")
    }
    pub fn shows_target(&self) -> bool {
        !self.is_modify() || self.exec() == "BO"
    }

    /// Fields in tab order.
    pub fn visible(&self) -> Vec<Field> {
        let mut v = vec![];
        if !self.is_modify() {
            v.push(Field::Side);
            if self.products.len() > 1 {
                v.push(Field::Product);
            }
        }
        v.push(Field::Type);
        v.push(Field::Qty);
        if self.shows_price() {
            v.push(Field::Price);
        }
        if self.shows_trigger() {
            v.push(Field::Trigger);
        }
        v.push(Field::Validity);
        if self.can_advanced() {
            v.push(Field::Advanced);
            if self.advanced {
                v.push(Field::StopLoss);
                if self.shows_target() {
                    v.push(Field::Target);
                }
            }
        }
        v.push(Field::Submit);
        v
    }

    pub fn text_mut(&mut self, f: Field) -> Option<&mut String> {
        match f {
            Field::Qty => Some(&mut self.qty),
            Field::Price => Some(&mut self.price),
            Field::Trigger => Some(&mut self.trigger),
            Field::StopLoss => Some(&mut self.sl),
            Field::Target => Some(&mut self.target),
            _ => None,
        }
    }
    pub fn text(&self, f: Field) -> &str {
        match f {
            Field::Qty => &self.qty,
            Field::Price => &self.price,
            Field::Trigger => &self.trigger,
            Field::StopLoss => &self.sl,
            Field::Target => &self.target,
            _ => "",
        }
    }

    pub fn touch(&mut self, f: Field) {
        if !self.touched.contains(&f) {
            self.touched.push(f);
        }
    }

    /// Type a character into a numeric field (digits and one dot).
    pub fn type_char(&mut self, f: Field, c: char, replace: bool) {
        let lots_int = f == Field::Qty;
        if !(c.is_ascii_digit() || (c == '.' && !lots_int)) {
            return;
        }
        self.touch(f);
        if let Some(t) = self.text_mut(f) {
            if replace {
                t.clear();
            }
            if c == '.' && t.contains('.') || t.len() >= 14 {
                return;
            }
            t.push(c);
        }
    }
    pub fn backspace(&mut self, f: Field) {
        self.touch(f);
        if let Some(t) = self.text_mut(f) {
            t.pop();
        }
    }
    pub fn clear(&mut self, f: Field) {
        self.touch(f);
        if let Some(t) = self.text_mut(f) {
            t.clear();
        }
    }

    /// Up / Down: step a numeric field (quantity by 1, prices by the tick).
    pub fn step(&mut self, f: Field, dir: i32, ltp: Option<f64>) {
        self.touch(f);
        let tick = self.inst.tick_size;
        if f == Field::Qty {
            let cur = parse(&self.qty).unwrap_or(0.0);
            let n = (cur.floor() + f64::from(dir)).max(1.0);
            self.qty = trim_qty(n);
            return;
        }
        if !f.numeric() {
            return;
        }
        let tk = if tick > 0.0 { tick } else { 0.05 };
        let cur = parse(self.text(f)).or(ltp).filter(|x| *x > 0.0);
        let base = match cur {
            Some(c) => round_tick(c, tk),
            None => return,
        };
        let had = parse(self.text(f)).is_some();
        let n = if had { base + f64::from(dir) * tk } else { base };
        let n = n.max(tk);
        let txt = fmt_px(round_tick(n, tk), tick);
        if let Some(t) = self.text_mut(f) {
            *t = txt;
        }
    }

    /// Cycle a choice field (dir = +1 / -1).
    pub fn cycle(&mut self, f: Field, dir: i32, ltp: Option<f64>) {
        match f {
            Field::Side if !self.is_modify() => self.side = -self.side,
            Field::Product if self.products.len() > 1 => {
                let n = self.products.len() as i32;
                self.product = (self.product as i32 + dir).rem_euclid(n) as usize;
            }
            Field::Type => {
                let i = OTYPES.iter().position(|t| *t == self.otype).unwrap_or(0) as i32;
                self.otype = OTYPES[(i + dir).rem_euclid(OTYPES.len() as i32) as usize];
                if !self.shows_price() {
                    self.price.clear();
                } else if self.price.trim().is_empty()
                    && let Some(l) = ltp.filter(|x| *x > 0.0)
                {
                    self.price = fmt_px(round_tick(l, self.inst.tick_size), self.inst.tick_size);
                }
                if !self.shows_trigger() {
                    self.trigger.clear();
                }
            }
            Field::Validity => self.ioc = !self.ioc,
            Field::Advanced if self.can_advanced() => {
                self.advanced = !self.advanced;
                if !self.advanced && !self.is_modify() {
                    self.sl.clear();
                    self.target.clear();
                }
            }
            _ => {}
        }
    }

    /// The planner order for the current inputs (lenient: bad input becomes a planner validation error).
    pub fn order(&self) -> Order {
        let mut t = Order::new(self.side, self.otype, self.units().unwrap_or(0.0));
        t.limit = if self.shows_price() { parse(&self.price) } else { None };
        t.stop = if self.shows_trigger() { parse(&self.trigger) } else { None };
        t.validity = if self.ioc { "IOC".into() } else { "DAY".into() };
        let adv = self.advanced && self.can_advanced();
        t.stop_loss = if adv { parse(&self.sl) } else { None };
        t.take_profit = if adv && self.shows_target() { parse(&self.target) } else { None };
        t.product = self.product_name().to_string();
        if !self.is_modify() && (t.stop_loss.is_some() || t.take_profit.is_some()) {
            t.product = "MIS".into(); // cover / bracket orders are intraday (same as `pf buy --sl`)
        }
        t
    }

    pub fn evaluate(&self, m: &Market, client_id: &str) -> Eval {
        let order = self.order();
        let tick = self.inst.tick_size;
        let mut errors: Vec<FieldMsg> = vec![];
        let mut warns: Vec<FieldMsg> = vec![];
        macro_rules! err {
            ($f:expr, $m:expr, $q:expr) => {
                errors.push(FieldMsg { field: $f, msg: $m, quiet: $q })
            };
        }

        // quantity
        let unit = if self.lots_mode() { "lots" } else { "shares" };
        match (self.qty.trim().is_empty(), parse(&self.qty)) {
            (true, _) => err!(Field::Qty, "Enter a quantity".into(), true),
            (_, None) => err!(Field::Qty, "Not a number".into(), false),
            (_, Some(q)) if q <= 0.0 => err!(Field::Qty, "Quantity must be at least 1".into(), false),
            (_, Some(q)) if q.fract() != 0.0 => err!(Field::Qty, format!("Whole {unit} only"), false),
            (_, Some(_)) => {
                let units = self.units().unwrap_or(0.0);
                let wq = wire::to_wire_qty(units, self.lot(), self.ex());
                let sl = wire::freeze_slices(wq, self.inst.freeze_qty);
                if sl > 1 {
                    warns.push(FieldMsg {
                        field: Field::Qty,
                        msg: format!("Over freeze limit: sent as {sl} orders"),
                        quiet: false,
                    });
                }
            }
        }

        let band_msg = |v: f64| -> Option<String> {
            let (lo, hi) = m.band?;
            if hi > 0.0 && (v < lo - 1e-9 || v > hi + 1e-9) { Some(format!("Outside price band {} - {}", fmt_px(lo, tick), fmt_px(hi, tick))) } else { None }
        };
        let price_field = |field: Field, label: &str, text: &str, errs: &mut Vec<FieldMsg>| -> Option<f64> {
            if text.trim().is_empty() {
                errs.push(FieldMsg { field, msg: format!("Enter a {label}"), quiet: true });
                return None;
            }
            let Some(v) = parse(text) else {
                errs.push(FieldMsg { field, msg: "Not a number".into(), quiet: false });
                return None;
            };
            if v <= 0.0 {
                errs.push(FieldMsg { field, msg: "Must be above zero".into(), quiet: false });
                return None;
            }
            if !wire::is_on_tick(v, tick) {
                errs.push(FieldMsg { field, msg: format!("Not on tick ({})", crate::instruments::trim_num(tick)), quiet: false });
                return None;
            }
            if let Some(b) = band_msg(v) {
                errs.push(FieldMsg { field, msg: b, quiet: false });
            }
            Some(v)
        };
        let price = if self.shows_price() { price_field(Field::Price, "price", &self.price, &mut errors) } else { None };
        let trig = if self.shows_trigger() { price_field(Field::Trigger, "trigger price", &self.trigger, &mut errors) } else { None };
        if let (OType::StopLimit, Some(p), Some(t)) = (self.otype, price, trig) {
            if self.side > 0 && t > p {
                errors.push(FieldMsg { field: Field::Trigger, msg: "Trigger must be at or below price".into(), quiet: false });
            }
            if self.side < 0 && t < p {
                errors.push(FieldMsg { field: Field::Trigger, msg: "Trigger must be at or above price".into(), quiet: false });
            }
        }

        if self.advanced && self.can_advanced() {
            let reference = price.or(trig).or(m.ltp).filter(|x| *x > 0.0);
            let sf = f64::from(self.side);
            let opt = |field: Field, text: &str, is_sl: bool, errs: &mut Vec<FieldMsg>| {
                if text.trim().is_empty() {
                    return;
                }
                let Some(v) = parse(text).filter(|x| *x > 0.0) else {
                    errs.push(FieldMsg { field, msg: "Enter a valid price".into(), quiet: false });
                    return;
                };
                if !wire::is_on_tick(v, tick) {
                    errs.push(FieldMsg { field, msg: format!("Not on tick ({})", crate::instruments::trim_num(tick)), quiet: false });
                    return;
                }
                if let Some(r) = reference {
                    let below = (v - r) * sf < 0.0; // on the losing side of the entry
                    if is_sl && !below {
                        errs.push(FieldMsg { field, msg: format!("Stop-loss must be {} the entry", if sf > 0.0 { "below" } else { "above" }), quiet: false });
                    }
                    if !is_sl && below {
                        errs.push(FieldMsg { field, msg: format!("Target must be {} the entry", if sf > 0.0 { "above" } else { "below" }), quiet: false });
                    }
                }
            };
            opt(Field::StopLoss, &self.sl, true, &mut errors);
            if self.shows_target() {
                opt(Field::Target, &self.target, false, &mut errors);
            }
            if self.shows_target() && !self.target.trim().is_empty() && self.sl.trim().is_empty() {
                errors.push(FieldMsg { field: Field::StopLoss, msg: "A target needs a stop-loss".into(), quiet: false });
            }
            if !self.is_modify() && (!self.sl.trim().is_empty() || !self.target.trim().is_empty()) && self.product_name() != "MIS" {
                warns.push(FieldMsg { field: Field::StopLoss, msg: "Stop-loss / target orders are intraday (MIS)".into(), quiet: false });
            }
        }

        let plan = if errors.is_empty() { self.plan(&order, client_id, m.ltp, None).map_err(|e| e.to_string()) } else { Err(String::new()) };
        if let Ok(p) = &plan {
            for w in &p.warnings {
                if !w.starts_with("Max quantity per order") {
                    warns.push(FieldMsg { field: Field::Submit, msg: w.clone(), quiet: false });
                }
            }
        }
        Eval { errors, warns, order, plan }
    }

    /// The exact request the planner builds. `parent_ref` only matters for modifying BO / CO child legs.
    pub fn plan(&self, order: &Order, client_id: &str, ltp: Option<f64>, parent_ref: Option<f64>) -> Result<Plan> {
        build_plan(&self.inst, self.row.as_ref(), self.amo, order, client_id, ltp, parent_ref)
    }

    /// Best estimate of the order value in rupees.
    pub fn value(&self, ltp: Option<f64>) -> Option<f64> {
        let o = self.order();
        let px = o.limit.or(o.stop).or(ltp).filter(|x| *x > 0.0)?;
        Some(px * self.units().filter(|u| *u > 0.0)?)
    }
}

/// "1 lot (75)" / "10"
pub fn qty_text(f: &Form, o: &Order) -> String {
    if f.lots_mode() {
        let lots = o.qty / f.lot();
        format!("{} lot{} ({})", trim_qty(lots), if lots == 1.0 { "" } else { "s" }, trim_qty(o.qty))
    } else {
        trim_qty(o.qty)
    }
}

/// One-line summary of exactly what will be sent.
pub fn summary(f: &Form, o: &Order, plan: &Plan, margin: Option<f64>) -> String {
    let side = if o.side > 0 { "BUY" } else { "SELL" };
    let px = |v: Option<f64>| crate::out::price(v.unwrap_or(0.0), f.inst.tick_size);
    let kind = match o.otype {
        OType::Market => "MARKET".to_string(),
        OType::Limit => format!("@ {} LIMIT", px(o.limit)),
        OType::StopLimit => format!("@ {} trigger {} SL", px(o.limit), px(o.stop)),
        OType::Stop => format!("trigger {} SL-M", px(o.stop)),
    };
    let product = plan.body.as_ref().map(|b| s(b.get("product"))).filter(|p| !p.is_empty()).unwrap_or_else(|| f.product_name().to_string());
    let mut out = format!("{side} {} {} {kind} {product}", qty_text(f, o), f.inst.label());
    if f.is_modify() {
        out = format!("MODIFY {out}");
    }
    match plan.kind.as_str() {
        "regular" => {}
        k => out.push_str(&format!(" [{}]", k.to_ascii_uppercase())),
    }
    if let Some(sl) = o.stop_loss {
        out.push_str(&format!(" SL {}", px(Some(sl))));
    }
    if let Some(tp) = o.take_profit {
        out.push_str(&format!(" TGT {}", px(Some(tp))));
    }
    if let Some(m) = margin {
        out.push_str(&format!(" · margin ₹{}", crate::out::money(m, 0)));
    }
    out
}

/// plan_place / plan_modify exactly as `cmd_trade::place` / `cmd_trade::modify` call them.
pub fn build_plan(inst: &Instrument, row: Option<&Row>, amo: bool, order: &Order, client_id: &str, ltp: Option<f64>, parent_ref: Option<f64>) -> Result<Plan> {
    let ltp = ltp.filter(|x| *x > 0.0);
    match row {
        Some(row) => planner::plan_modify(order, row, &Ctx { client_id, inst, ltp, amo: wire::exec_type(row) == "AMO" }, parent_ref),
        None => planner::plan_place(order, &Ctx { client_id, inst, ltp, amo }),
    }
}
