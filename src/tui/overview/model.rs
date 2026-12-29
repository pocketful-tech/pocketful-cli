//! Pure data for the Overview workspace: summary cards, index list, movers parsing and ranking. No drawing, no I/O.

use crate::feed::Tick;
use crate::instruments::{self, Instrument};
use crate::tui::portfolio::model::{HoldTotals, HoldView, PosItem, hold_totals, hold_view, pos_totals};
use crate::util::{Row, num, s};
use crate::wire::{self, Holding};
use serde_json::Value;

/* ------------------------------------------------------------------ indices */

/// (label, name the chart knows it by, exchange, token). Tokens are the exchange's index tokens.
const INDICES: [(&str, &str, u8, u64); 5] = [
    ("NIFTY 50", "Nifty 50", instruments::NSE, 26000),
    ("BANKNIFTY", "Nifty Bank", instruments::NSE, 26009),
    ("SENSEX", "Sensex", instruments::BSE, 1),
    ("FINNIFTY", "Nifty Fin Service", instruments::NSE, 26037),
    ("INDIA VIX", "India VIX", instruments::NSE, 26017),
];

/// The index rows of the Overview: (display label, instrument).
pub fn indices() -> Vec<(&'static str, Instrument)> {
    INDICES.iter().map(|(label, name, ex, token)| (*label, index_inst(name, *ex, *token))).collect()
}

fn index_inst(name: &str, ex: u8, token: u64) -> Instrument {
    Instrument {
        exchange: ex,
        exchange_name: format!("{}_INDICES", instruments::exchange_name(ex)),
        token,
        trading_symbol: name.to_string(),
        symbol: name.to_string(),
        name: name.to_string(),
        instrument_type: "INDEX".into(),
        segment: None,
        expiry: None,
        strike: None,
        option_type: None,
        lot_size: 1,
        tick_size: 0.05,
        freeze_qty: None,
        underlying_token: None,
        is_index: true,
        isin: None,
        is_tradable: Some(false),
        alternate_token: None,
        dpr: None,
        surveillance: None,
        trading_unit_factor: None,
        agri: false,
        mtf_eligible: None,
    }
}

/// (ltp, change, change %) of a tick, using the previous close when the tick carries no change.
pub fn tick_move(t: &Tick) -> Option<(f64, f64, f64)> {
    let ltp = t.ltp.filter(|x| x.is_finite() && *x > 0.0)?;
    let change = t.change.or_else(|| t.prev_close.filter(|p| *p > 0.0).map(|p| ltp - p))?;
    let prev = ltp - change;
    let pct = if prev > 0.0 { change / prev * 100.0 } else { 0.0 };
    Some((ltp, change, pct))
}

/* ------------------------------------------------------------------ movers */

/// One stock in the movers list (as the screener returned it).
#[derive(Clone, Debug)]
pub struct Mover {
    pub symbol: String,
    pub ex: u8,
    pub token: u64,
    pub ltp: f64,
    pub pct: f64,
    pub volume: f64,
    pub row: Row,
}

impl Mover {
    pub fn instrument(&self) -> Option<Instrument> {
        instruments::normalize(&self.row, Some(self.ex), false)
    }
    /// Same stock, priced from a live tick when there is one.
    pub fn live(&self, t: Option<&Tick>) -> Mover {
        match t.and_then(tick_move) {
            Some((ltp, _, pct)) => Mover { ltp, pct, ..self.clone() },
            None => self.clone(),
        }
    }
}

/// Read the screener reply: `{"gainers": [...], "losers": [...]}` (possibly nested under `data`).
pub fn parse_movers(d: &Value) -> Vec<Mover> {
    let mut out = vec![];
    for key in ["gainers", "losers"] {
        let list = d.get(key).or_else(|| d.get("data").and_then(|x| x.get(key))).and_then(Value::as_array);
        for r in list.into_iter().flatten().filter_map(Value::as_object) {
            let Some((ex, _)) = instruments::parse_exchange(r.get("exchange")) else { continue };
            let ltp = num(r.get("ltp"));
            let close = num(r.get("closePrice").or_else(|| r.get("close_price")));
            let pct = match r.get("netPrice") {
                Some(v) if crate::util::numf(Some(v)).is_finite() => num(Some(v)),
                _ if close > 0.0 => (ltp - close) / close * 100.0,
                _ => 0.0,
            };
            let symbol = s(r.get("symbol"));
            let symbol = if symbol.is_empty() { s(r.get("tradingSymbol")).trim_end_matches("-EQ").to_string() } else { symbol };
            if symbol.is_empty() || ltp <= 0.0 {
                continue;
            }
            out.push(Mover {
                symbol,
                ex,
                token: num(r.get("instrumentToken").or_else(|| r.get("token"))) as u64,
                ltp,
                pct,
                volume: num(r.get("tradedQuantity")),
                row: r.clone(),
            });
        }
    }
    // The same stock never appears twice.
    let mut seen = std::collections::HashSet::new();
    out.retain(|m| seen.insert((m.ex, m.token)));
    out
}

/// Top `n` gainers (biggest rise first) and losers (biggest fall first). Flat or non-finite moves are left out.
pub fn rank_movers(all: &[Mover], n: usize) -> (Vec<Mover>, Vec<Mover>) {
    let mut up: Vec<Mover> = all.iter().filter(|m| m.pct.is_finite() && m.pct > 0.0).cloned().collect();
    let mut down: Vec<Mover> = all.iter().filter(|m| m.pct.is_finite() && m.pct < 0.0).cloned().collect();
    up.sort_by(|a, b| b.pct.total_cmp(&a.pct).then_with(|| a.symbol.cmp(&b.symbol)));
    down.sort_by(|a, b| a.pct.total_cmp(&b.pct).then_with(|| a.symbol.cmp(&b.symbol)));
    up.truncate(n);
    down.truncate(n);
    (up, down)
}

/* ------------------------------------------------------------------ cards */

/// Numbers on the four summary cards, priced with live ticks.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Summary {
    /// Holdings at current prices.
    pub value: f64,
    pub invested: f64,
    pub day: f64,
    pub day_pct: f64,
    pub total: f64,
    pub total_pct: f64,
    /// Net P&L of today's positions (included in `day` and `total`).
    pub pos_mtm: f64,
    pub funds: Option<f64>,
}

pub fn summary(
    pos: &[PosItem],
    hold: &[Holding],
    funds: Option<&[(String, f64)]>,
    live_pos: &dyn Fn(&PosItem) -> Option<f64>,
    live_hold: &dyn Fn(&Holding) -> Option<f64>,
) -> Summary {
    let views: Vec<HoldView> = hold.iter().enumerate().map(|(i, h)| hold_view(i, h, live_hold(h))).collect();
    let ht: HoldTotals = hold_totals(&views);
    let pos_mtm = pos_totals(pos, live_pos).mtm;
    let base = ht.invested + pos.iter().filter(|p| p.is_open()).map(|p| p.avg * p.units.abs()).sum::<f64>();
    let total = ht.pnl + pos_mtm;
    Summary {
        value: ht.value,
        invested: ht.invested,
        day: ht.day + pos_mtm,
        day_pct: if ht.value - ht.day > 0.0 { (ht.day + pos_mtm) / (ht.value - ht.day) * 100.0 } else { 0.0 },
        total,
        total_pct: if base > 0.0 { total / base * 100.0 } else { 0.0 },
        pos_mtm,
        funds: funds.map(wire::available_margin),
    }
}

/// Open orders among a list of order rows (anything not yet filled, cancelled or rejected).
pub fn open_orders(rows: &[Row]) -> usize {
    rows.iter().filter(|r| !wire::is_terminal(&s(r.get("orderStatus")))).count()
}

#[cfg(test)]
pub mod fixtures {
    use super::*;
    use serde_json::json;

    pub fn mover_rows() -> Value {
        let r = |sym: &str, token: u64, ltp: f64, pct: f64| {
            json!({"symbol": sym, "tradingSymbol": format!("{sym}-EQ"), "companyName": format!("{sym} LTD"), "exchange": "NSE", "instrumentToken": token,
                "ltp": ltp, "netPrice": pct, "closePrice": ltp / (1.0 + pct / 100.0), "tradedQuantity": 1_200_000})
        };
        json!({"gainers": [r("TRENT", 1964, 3264.0, 1.65), r("BAJAJ-AUTO", 16669, 10437.0, 0.94), r("SUNPHARMA", 3351, 2167.5, 0.86), r("ITC", 1660, 410.0, 0.0)],
               "losers": [r("BEL", 383, 400.0, -3.33), r("TATACONSUM", 3432, 1095.8, -2.58), r("SBIN", 3045, 1085.1, -1.52)]})
    }
}

#[cfg(test)]
mod tests {
    use super::fixtures::mover_rows;
    use super::*;
    use crate::tui::portfolio::model::fixtures as pf;

    #[test]
    fn parses_and_ranks_movers() {
        let all = parse_movers(&mover_rows());
        assert_eq!(all.len(), 7);
        let (up, down) = rank_movers(&all, 5);
        assert_eq!(up.iter().map(|m| m.symbol.as_str()).collect::<Vec<_>>(), ["TRENT", "BAJAJ-AUTO", "SUNPHARMA"], "flat ITC is not a gainer");
        assert_eq!(down.iter().map(|m| m.symbol.as_str()).collect::<Vec<_>>(), ["BEL", "TATACONSUM", "SBIN"]);
        assert_eq!(rank_movers(&all, 2).0.len(), 2);
        assert!(all[0].instrument().is_some_and(|i| i.token == 1964));
    }

    #[test]
    fn ranking_follows_live_ticks_and_ignores_bad_numbers() {
        let all = parse_movers(&mover_rows());
        // SBIN rallies live and overtakes everything; TRENT's tick has no usable price so it keeps the API value.
        let sbin = Tick { exchange: instruments::NSE, token: 3045, ltp: Some(1110.0), prev_close: Some(1101.8), ..Default::default() };
        let live: Vec<Mover> = all.iter().map(|m| if m.symbol == "SBIN" { m.live(Some(&sbin)) } else { m.live(None) }).collect();
        let (up, down) = rank_movers(&live, 5);
        assert_eq!(up[0].symbol, "TRENT");
        assert!(up.iter().any(|m| m.symbol == "SBIN"));
        assert!(down.iter().all(|m| m.symbol != "SBIN"));
        let mut bad = all.clone();
        bad[0].pct = f64::NAN;
        assert!(rank_movers(&bad, 5).0.iter().all(|m| m.symbol != "TRENT"));
        // Ties order by symbol.
        let mut tie = all.clone();
        tie[1].pct = tie[0].pct;
        let (up, _) = rank_movers(&tie, 5);
        assert_eq!((up[0].symbol.as_str(), up[1].symbol.as_str()), ("BAJAJ-AUTO", "TRENT"));
    }

    #[test]
    fn tick_move_uses_change_or_prev_close() {
        let t = Tick { ltp: Some(110.0), prev_close: Some(100.0), ..Default::default() };
        assert_eq!(tick_move(&t), Some((110.0, 10.0, 10.0)));
        let t = Tick { ltp: Some(95.0), change: Some(-5.0), ..Default::default() };
        assert_eq!(tick_move(&t), Some((95.0, -5.0, -5.0)));
        assert_eq!(tick_move(&Tick { ltp: Some(95.0), ..Default::default() }), None);
    }

    #[test]
    fn summary_adds_holdings_and_positions() {
        let pos = pf::position_items();
        let hold = pf::holdings();
        let none = |_: &PosItem| None;
        let nonh = |_: &Holding| None;
        let sm = summary(&pos, &hold, Some(&pf::fund_rows()), &none, &nonh);
        assert_eq!(sm.funds, Some(125000.50));
        let hv: Vec<HoldView> = hold.iter().enumerate().map(|(i, h)| hold_view(i, h, None)).collect();
        let ht = hold_totals(&hv);
        assert!((sm.value - ht.value).abs() < 1e-6);
        assert!((sm.total - (ht.pnl + sm.pos_mtm)).abs() < 1e-6);
        assert!((sm.day - (ht.day + sm.pos_mtm)).abs() < 1e-6);
        // Live prices move the numbers.
        let live = |h: &Holding| (h.trading_symbol == "HDFCBANK-EQ").then_some(1800.0);
        assert!(summary(&pos, &hold, None, &none, &live).value > sm.value);
        assert_eq!(summary(&[], &[], None, &none, &nonh), Summary::default());
    }

    #[test]
    fn counts_open_orders() {
        let rows = vec![
            serde_json::json!({"orderStatus": "open"}).as_object().cloned().unwrap_or_default(),
            serde_json::json!({"orderStatus": "complete"}).as_object().cloned().unwrap_or_default(),
            serde_json::json!({"orderStatus": "rejected"}).as_object().cloned().unwrap_or_default(),
            serde_json::json!({"orderStatus": "trigger pending"}).as_object().cloned().unwrap_or_default(),
        ];
        assert_eq!(open_orders(&rows), 2);
    }

    #[test]
    fn index_list_has_five() {
        let v = indices();
        assert_eq!(v.iter().map(|x| x.0).collect::<Vec<_>>(), ["NIFTY 50", "BANKNIFTY", "SENSEX", "FINNIFTY", "INDIA VIX"]);
        assert!(v.iter().all(|x| x.1.is_index));
    }
}
