//! Pure data and maths for the Portfolio workspace: no drawing, no I/O.

use crate::cmd_account::pos_of;
use crate::instruments::{self, Instrument};
use crate::util::{Row, num};
use crate::wire::{self, Holding};

/// One row of the positions book, with the instrument resolved when we could.
pub struct PosItem {
    pub row: Row,
    pub inst: Option<Instrument>,
    pub symbol: String,
    pub exchange: String,
    pub ex: u8,
    pub token: u64,
    pub product: String,
    /// Net units (quantity x multiplier), signed.
    pub units: f64,
    pub avg: f64,
    pub api_ltp: f64,
    pub api_mtm: f64,
    /// Signed wire quantity, as the square-off endpoint wants it.
    pub wire_net: f64,
    pub multiplier: f64,
    pub buy_amt: f64,
    pub sell_amt: f64,
    pub carried: bool,
}

impl PosItem {
    pub fn from_row(row: &Row, inst: Option<Instrument>) -> Option<PosItem> {
        let p = pos_of(row, None)?;
        let m = wire::position_math(row);
        Some(PosItem {
            inst,
            symbol: p.symbol,
            exchange: p.exchange,
            ex: p.ex_code,
            token: p.token,
            product: p.product,
            units: p.units,
            avg: p.avg,
            api_ltp: p.ltp,
            api_mtm: p.mtm,
            wire_net: num(row.get("netQuantity")),
            multiplier: m.multiplier,
            buy_amt: m.buy_amt,
            sell_amt: m.sell_amt,
            carried: num(row.get("cfBuyQuantity")) != 0.0 || num(row.get("cfSellQuantity")) != 0.0,
            row: row.clone(),
        })
    }
    pub fn is_open(&self) -> bool {
        self.units != 0.0
    }
    /// -1 short, 0 flat, 1 long.
    pub fn side(&self) -> i8 {
        if self.units > 0.0 {
            1
        } else if self.units < 0.0 {
            -1
        } else {
            0
        }
    }
    /// Short CNC cannot be squared off through the exit endpoint.
    pub fn can_square_off(&self) -> bool {
        self.is_open() && !(self.product == "CNC" && self.units < 0.0)
    }
    pub fn ltp(&self, live: Option<f64>) -> f64 {
        live.filter(|x| *x > 0.0).unwrap_or(self.api_ltp)
    }
    /// Mark-to-market with the live LTP when we have one.
    pub fn mtm(&self, live: Option<f64>) -> f64 {
        match live.filter(|x| *x > 0.0) {
            Some(l) => wire::position_mtm(&self.row, l),
            None => self.api_mtm,
        }
    }
    /// P&L as a percent of what the position cost (open) or of the larger leg (closed).
    pub fn pnl_pct(&self, live: Option<f64>) -> f64 {
        let basis = if self.is_open() { self.avg * self.units.abs() } else { self.buy_amt.max(self.sell_amt) };
        if basis > 0.0 { self.mtm(live) / basis * 100.0 } else { 0.0 }
    }
    pub fn display_symbol(&self) -> &str {
        self.symbol.trim_end_matches("-EQ")
    }
    /// Instrument for the shell (chart / ticket): the resolved one, else rebuilt from the row.
    pub fn instrument(&self) -> Option<Instrument> {
        self.inst.clone().or_else(|| instruments::normalize(&self.row, Some(self.ex), false))
    }
}

pub struct PosTotals {
    pub mtm: f64,
    pub open: usize,
    pub closed: usize,
}

pub fn pos_totals(items: &[PosItem], live: &dyn Fn(&PosItem) -> Option<f64>) -> PosTotals {
    PosTotals {
        mtm: items.iter().map(|p| p.mtm(live(p))).sum(),
        open: items.iter().filter(|p| p.is_open()).count(),
        closed: items.iter().filter(|p| !p.is_open()).count(),
    }
}

/// Open positions first, then closed; each group by symbol.
pub fn sort_positions(items: &mut [PosItem]) {
    items.sort_by(|a, b| (!a.is_open()).cmp(&!b.is_open()).then_with(|| a.symbol.cmp(&b.symbol)).then_with(|| a.product.cmp(&b.product)));
}

/// Display order of positions (indices into `items`). Grouped: by product, open before closed within a product.
pub fn pos_order(items: &[PosItem], grouped: bool) -> Vec<usize> {
    let mut o: Vec<usize> = (0..items.len()).collect();
    if grouped {
        o.sort_by(|a, b| {
            let (x, y) = (&items[*a], &items[*b]);
            x.product.cmp(&y.product).then_with(|| (!x.is_open()).cmp(&!y.is_open())).then_with(|| a.cmp(b))
        });
    }
    o
}

/* ---------------------------------------------------------------- holdings */

/// A holding re-priced with the live LTP.
#[derive(Clone, Debug, Default)]
pub struct HoldView {
    pub idx: usize,
    pub ltp: f64,
    pub invested: f64,
    pub value: f64,
    pub pnl: f64,
    pub pnl_pct: f64,
    pub day: f64,
    pub day_pct: f64,
}

pub fn hold_view(idx: usize, h: &Holding, live: Option<f64>) -> HoldView {
    let ltp = live.filter(|x| *x > 0.0).unwrap_or(h.ltp);
    let invested = h.invested;
    // No price at all (illiquid / feed gap): show cost as value and no P&L instead of a fake -100%.
    let priced = ltp > 0.0;
    let pnl = if priced { wire::fix(h.quantity * ltp - h.avg * h.quantity, 2) } else { 0.0 };
    let (day, day_pct) = if h.prev_close > 0.0 && ltp > 0.0 {
        (wire::fix((ltp - h.prev_close) * h.available, 2), (ltp - h.prev_close) / h.prev_close * 100.0)
    } else {
        (0.0, 0.0)
    };
    HoldView {
        idx,
        ltp,
        invested,
        value: if priced { wire::fix(ltp * h.available, 2) } else { invested },
        pnl,
        pnl_pct: if invested > 0.0 { pnl / invested * 100.0 } else { 0.0 },
        day,
        day_pct,
    }
}

#[derive(Default, Debug, PartialEq)]
pub struct HoldTotals {
    pub invested: f64,
    pub value: f64,
    pub pnl: f64,
    pub pnl_pct: f64,
    pub day: f64,
    pub day_pct: f64,
}

pub fn hold_totals(v: &[HoldView]) -> HoldTotals {
    let invested: f64 = v.iter().map(|h| h.invested).sum();
    let value: f64 = v.iter().map(|h| h.value).sum();
    let pnl: f64 = v.iter().map(|h| h.pnl).sum();
    let day: f64 = v.iter().map(|h| h.day).sum();
    let prev = value - day;
    HoldTotals {
        invested,
        value,
        pnl,
        pnl_pct: if invested > 0.0 { pnl / invested * 100.0 } else { 0.0 },
        day,
        day_pct: if prev > 0.0 { day / prev * 100.0 } else { 0.0 },
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum HoldSort {
    Value,
    Pnl,
    Day,
    Name,
}
impl HoldSort {
    pub fn next(self) -> HoldSort {
        match self {
            HoldSort::Value => HoldSort::Pnl,
            HoldSort::Pnl => HoldSort::Day,
            HoldSort::Day => HoldSort::Name,
            HoldSort::Name => HoldSort::Value,
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            HoldSort::Value => "value",
            HoldSort::Pnl => "P&L",
            HoldSort::Day => "day change",
            HoldSort::Name => "name",
        }
    }
}

/// Display order (indices into `holdings`) for a sort key.
pub fn sort_order(holdings: &[Holding], views: &[HoldView], key: HoldSort) -> Vec<usize> {
    let mut o: Vec<usize> = (0..views.len()).collect();
    match key {
        HoldSort::Value => o.sort_by(|a, b| views[*b].value.total_cmp(&views[*a].value)),
        HoldSort::Pnl => o.sort_by(|a, b| views[*b].pnl.total_cmp(&views[*a].pnl)),
        HoldSort::Day => o.sort_by(|a, b| views[*b].day_pct.total_cmp(&views[*a].day_pct)),
        HoldSort::Name => o.sort_by(|a, b| {
            let n = |i: &usize| holdings.get(views[*i].idx).map(|h| h.trading_symbol.to_ascii_uppercase()).unwrap_or_default();
            n(a).cmp(&n(b))
        }),
    }
    o
}

/// Instrument for a holding without a network call.
pub fn holding_instrument(h: &Holding) -> Option<Instrument> {
    let mut r = Row::new();
    r.insert("exchange".into(), h.exchange.clone().into());
    r.insert("token".into(), h.token.into());
    r.insert("tradingSymbol".into(), h.trading_symbol.clone().into());
    r.insert("symbol".into(), h.trading_symbol.clone().into());
    r.insert("name".into(), h.name.clone().into());
    if !h.isin.is_empty() {
        r.insert("isin".into(), h.isin.clone().into());
    }
    instruments::normalize(&r, None, false)
}

/* ---------------------------------------------------------------- funds */

pub struct MarginSplit {
    pub avail: f64,
    pub used: f64,
    /// used / (used + avail), 0..1.
    pub util: f64,
}

pub fn margin_split(rows: &[(String, f64)]) -> MarginSplit {
    let avail = wire::available_margin(rows);
    let used = wire::fund(rows, "Margin Used")
        .or_else(|| {
            rows.iter()
                .find(|(k, _)| {
                    k.to_ascii_lowercase().contains("margin used") || k.to_ascii_lowercase().contains("utilis") || k.to_ascii_lowercase().contains("utiliz")
                })
                .map(|r| r.1)
        })
        .unwrap_or(0.0);
    let total = used.max(0.0) + avail.max(0.0);
    MarginSplit { avail, used, util: if total > 0.0 { (used.max(0.0) / total).clamp(0.0, 1.0) } else { 0.0 } }
}

/// Fund rows whose figure is a profit or loss (coloured by sign).
pub fn is_pnl_key(k: &str) -> bool {
    let l = k.to_ascii_lowercase();
    l.contains("mtm") || l.contains("p&l") || l.contains("pnl") || l.contains("profit")
}

#[cfg(test)]
pub mod fixtures {
    use super::*;
    use serde_json::{Value, json};

    pub fn row(v: Value) -> Row {
        v.as_object().cloned().unwrap_or_default()
    }

    #[allow(clippy::too_many_arguments)] // test fixture: one row per call reads best flat
    fn pos(sym: &str, ex: &str, product: &str, token: u64, buy_q: f64, sell_q: f64, buy_amt: f64, sell_amt: f64, ltp: f64) -> Row {
        row(json!({"tradingSymbol": sym, "exchange": ex, "instrumentToken": token, "product": product, "netQuantity": buy_q - sell_q,
            "buyQuantity": buy_q, "sellQuantity": sell_q, "buyAmount": buy_amt, "sellAmount": sell_amt, "multiplier": 1, "ltp": ltp,
            "realizedMtm": 0, "cfBuyQuantity": 0, "cfSellQuantity": 0}))
    }

    /// Open long MIS, open short NRML, closed MIS, long CNC.
    pub fn position_rows() -> Vec<Row> {
        vec![
            pos("RELIANCE-EQ", "NSE", "MIS", 2885, 100.0, 0.0, 290000.0, 0.0, 2915.5),
            pos("NIFTY26JAN24500CE", "NFO", "NRML", 41234, 0.0, 75.0, 0.0, 9000.0, 110.25),
            pos("INFY-EQ", "NSE", "MIS", 1594, 50.0, 50.0, 75000.0, 75600.0, 1510.0),
            pos("TCS-EQ", "NSE", "CNC", 11536, 10.0, 0.0, 41000.0, 0.0, 4150.0),
        ]
    }

    pub fn position_items() -> Vec<PosItem> {
        let mut v: Vec<PosItem> = position_rows().iter().filter_map(|r| PosItem::from_row(r, None)).collect();
        sort_positions(&mut v);
        v
    }

    pub fn holding_rows() -> Vec<Row> {
        let h = |sym: &str, token: u64, qty: f64, avg: f64, ltp: f64, prev: f64| {
            row(json!({"instrumentDetails": {"exchange": "NSE", "instrumentToken": token, "tradingSymbol": sym}, "quantity": qty, "pledgeQuantity": 0,
                "usedQuantity": 0, "actualBuyAvg": avg, "previousClose": prev, "ltp": ltp, "isin": "INE000A01010", "additionalInfo": {"companyName": sym}}))
        };
        vec![
            h("HDFCBANK-EQ", 1333, 120.0, 1500.0, 1650.0, 1640.0),
            h("ITC-EQ", 1660, 1000.0, 420.0, 410.0, 412.0),
            h("SBIN-EQ", 3045, 200.0, 600.0, 800.0, 795.0),
            h("ONGC-EQ", 2475, 5.0, 250.0, 0.0, 0.0),
        ]
    }

    pub fn holdings() -> Vec<Holding> {
        holding_rows().iter().filter_map(wire::holding_from_row).collect()
    }

    /// The live gateway shape: rows are objects {"0": name, "1": value}.
    pub fn fund_rows() -> Vec<(String, f64)> {
        let d = json!({"values": [
            {"0": "Available Margin", "1": "125000.50"}, {"0": "Margin Used", "1": 45000}, {"0": "Opening Balance", "1": 170000.5},
            {"0": "Payin", "1": 10000}, {"0": "Payout", "1": 0}, {"0": "Collateral", "1": 25000}, {"0": "Realised MTM", "1": -1250.75},
        ]});
        wire::fund_rows(&d)
    }
}

#[cfg(test)]
mod tests {
    use super::fixtures::*;
    use super::*;

    #[test]
    fn positions_sort_open_first_and_maths() {
        let v = position_items();
        assert_eq!(v.len(), 4);
        assert!(v[0].is_open() && v[1].is_open() && v[2].is_open() && !v[3].is_open());
        assert_eq!(v[3].symbol, "INFY-EQ");
        let rel = v.iter().find(|p| p.symbol == "RELIANCE-EQ").unwrap();
        // (100 * 2915.5) - 290000
        assert_eq!(rel.mtm(None), 1550.0);
        assert_eq!(rel.mtm(Some(2900.0)), 0.0);
        assert!((rel.pnl_pct(None) - 1550.0 / 290000.0 * 100.0).abs() < 1e-9);
        let opt = v.iter().find(|p| p.symbol.starts_with("NIFTY")).unwrap();
        assert_eq!(opt.side(), -1);
        // short 75 sold at 120 avg; ltp 110.25 -> +731.25
        assert!((opt.mtm(None) - 731.25).abs() < 1e-6);
        let infy = v.iter().find(|p| p.symbol == "INFY-EQ").unwrap();
        assert_eq!(infy.mtm(None), 600.0);
    }

    #[test]
    fn positions_group_by_product() {
        let v = position_items(); // RELIANCE MIS, NIFTY NRML, TCS CNC, INFY MIS (closed)
        assert_eq!(pos_order(&v, false), vec![0, 1, 2, 3]);
        let o = pos_order(&v, true);
        let prods: Vec<&str> = o.iter().map(|i| v[*i].product.as_str()).collect();
        assert_eq!(prods, ["CNC", "MIS", "MIS", "NRML"]);
        // within MIS the open position comes first
        assert!(v[o[1]].is_open() && !v[o[2]].is_open());
    }

    #[test]
    fn position_totals() {
        let v = position_items();
        let t = pos_totals(&v, &|_| None);
        assert_eq!((t.open, t.closed), (3, 1));
        assert!((t.mtm - (1550.0 + 731.25 + 600.0 + 500.0)).abs() < 1e-6);
        let live = |p: &PosItem| if p.symbol == "RELIANCE-EQ" { Some(2900.0) } else { None };
        assert!((pos_totals(&v, &live).mtm - (0.0 + 731.25 + 600.0 + 500.0)).abs() < 1e-6);
    }

    #[test]
    fn short_cnc_cannot_square_off() {
        let mut v = position_items();
        let tcs = v.iter_mut().find(|p| p.symbol == "TCS-EQ").unwrap();
        assert!(tcs.can_square_off());
        tcs.units = -10.0;
        assert!(!tcs.can_square_off());
    }

    #[test]
    fn holdings_totals_and_sort() {
        let hs = holdings();
        assert_eq!(hs.len(), 4);
        let views: Vec<HoldView> = hs.iter().enumerate().map(|(i, h)| hold_view(i, h, None)).collect();
        let t = hold_totals(&views);
        // invested 180000 + 420000 + 120000 + 1250
        assert_eq!(t.invested, 721250.0);
        assert_eq!(t.value, 198000.0 + 410000.0 + 160000.0 + 1250.0);
        assert_eq!(t.pnl, 18000.0 - 10000.0 + 40000.0);
        assert!((t.pnl_pct - t.pnl / t.invested * 100.0).abs() < 1e-9);
        assert_eq!(t.day, 1200.0 - 2000.0 + 1000.0);
        // live price overrides
        let live = hold_view(0, &hs[0], Some(1700.0));
        assert_eq!(live.value, 204000.0);
        assert_eq!(live.pnl, 24000.0);
        let o = sort_order(&hs, &views, HoldSort::Value);
        assert_eq!(o[0], 1);
        let o = sort_order(&hs, &views, HoldSort::Name);
        assert_eq!(hs[o[0]].trading_symbol, "HDFCBANK-EQ");
        assert_eq!(HoldSort::Value.next().next().next().next(), HoldSort::Value);
    }

    #[test]
    fn funds_object_rows() {
        let f = fund_rows();
        assert_eq!(f.len(), 7);
        let m = margin_split(&f);
        assert_eq!(m.avail, 125000.5);
        assert_eq!(m.used, 45000.0);
        assert!((m.util - 45000.0 / 170000.5).abs() < 1e-9);
        assert!(is_pnl_key("Realised MTM"));
        assert_eq!(margin_split(&[]).util, 0.0);
    }

    #[test]
    fn holding_instrument_builds() {
        let hs = holdings();
        let i = holding_instrument(&hs[0]).expect("instrument");
        assert_eq!(i.token, 1333);
        assert_eq!(i.exchange, 1);
    }
}
