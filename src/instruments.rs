//! Instruments: exchange codes, normalizing search / scripInfo / watchlist / option-chain rows, symbol syntax.
//! Port of chart-engine/src/connectors/pocketful/market/instruments.ts (spec: docs/broker/03-market-data.md §3).

use crate::util::{Row, num, s};
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const NSE: u8 = 1;
pub const NFO: u8 = 2;
pub const CDS: u8 = 3;
pub const MCX: u8 = 4;
pub const BSE: u8 = 6;
pub const BFO: u8 = 7;

pub fn exchange_name(code: u8) -> &'static str {
    match code {
        NSE => "NSE",
        NFO => "NFO",
        CDS => "CDS",
        MCX => "MCX",
        BSE => "BSE",
        BFO => "BFO",
        _ => "?",
    }
}

/// "NSE" | "nse" | "NSE_INDICES" | 1 | "1" -> (code, is_indices)
pub fn parse_exchange(v: Option<&Value>) -> Option<(u8, bool)> {
    let raw = s(v);
    let t = raw.trim().to_ascii_uppercase();
    if t.is_empty() {
        return None;
    }
    if let Ok(n) = t.parse::<u8>() {
        return matches!(n, NSE | NFO | CDS | MCX | BSE | BFO).then_some((n, false));
    }
    let (base, idx) = match t.strip_suffix("_INDICES").or_else(|| t.strip_suffix("_INDEX")) {
        Some(b) => (b, true),
        None => (t.as_str(), false),
    };
    let code = match base {
        "NSE" => NSE,
        "NFO" => NFO,
        "CDS" => CDS,
        "MCX" => MCX,
        "BSE" => BSE,
        "BFO" => BFO,
        _ => return None,
    };
    Some((code, idx))
}

pub fn is_equity(code: u8) -> bool {
    code == NSE || code == BSE
}

/// Derivative exchange of an instrument's market (option chains live there).
pub fn derivative_exchange(code: u8) -> Option<&'static str> {
    match code {
        NSE | NFO => Some("NFO"),
        BSE | BFO => Some("BFO"),
        MCX => Some("MCX"),
        _ => None,
    }
}
/// Cash exchange that quotes a derivative's underlying.
pub fn spot_exchange(code: u8) -> u8 {
    match code {
        NFO => NSE,
        BFO => BSE,
        c => c,
    }
}

/// lastTradedPrice segment.
pub fn ltp_segment(code: u8) -> &'static str {
    match code {
        NFO | BFO => "FUTOPT",
        CDS => "CURRENCY",
        MCX => "COMMODITY",
        _ => "EQUITY",
    }
}

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Instrument {
    pub exchange: u8,
    /// "NSE", "NFO", "NSE_INDICES" ...
    pub exchange_name: String,
    pub token: u64,
    pub trading_symbol: String,
    pub symbol: String,
    pub name: String,
    pub instrument_type: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub segment: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expiry: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub strike: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub option_type: Option<String>,
    pub lot_size: u64,
    pub tick_size: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub freeze_qty: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub underlying_token: Option<u64>,
    pub is_index: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub isin: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_tradable: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub alternate_token: Option<u64>,
    /// Daily price band (low, high) from scripInfo `dpr`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dpr: Option<(f64, f64)>,
    /// ASM / GSM surveillance text (scripInfo `shortCode`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub surveillance: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trading_unit_factor: Option<f64>,
    #[serde(skip_serializing_if = "std::ops::Not::not", default)]
    pub agri: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mtf_eligible: Option<bool>,
}

impl Instrument {
    /// Exchange as shown to users: NSE / BSE for indices too (`exchange_name` keeps the wire code NSE_INDICES).
    pub fn display_exchange(&self) -> &str {
        self.exchange_name.strip_suffix("_INDICES").unwrap_or(&self.exchange_name)
    }
    /// "NSE:RELIANCE-EQ", "NSE:Nifty 50"
    pub fn id(&self) -> String {
        format!("{}:{}", self.display_exchange(), self.trading_symbol)
    }
    pub fn kind(&self) -> &'static str {
        if self.is_index {
            "index"
        } else if self.option_type.is_some() {
            "option"
        } else if self.instrument_type.to_ascii_uppercase().starts_with("FUT") || self.trading_symbol.ends_with("FUT") {
            "future"
        } else {
            "stock"
        }
    }
    /// Readable label: RELIANCE, Nifty 50, NIFTY 01 DEC 24850 CE, NIFTY DEC FUT.
    pub fn label(&self) -> String {
        if self.is_index {
            return if !self.name.is_empty() && !self.name.chars().all(|c| c.is_ascii_digit()) { self.name.clone() } else { self.symbol.clone() };
        }
        match self.kind() {
            "stock" => strip_series(&self.trading_symbol).to_string(),
            k => {
                let under = underlying_name(&self.symbol, &self.trading_symbol);
                let date = self.expiry.as_deref().and_then(expiry_parts);
                let mon = date.as_ref().map(|d| d.1.clone()).unwrap_or_default();
                if k == "option" {
                    let day = date.map(|d| format!("{} {} ", d.2, d.1)).unwrap_or_default();
                    let strike = self.strike.map(|x| format!("{} ", trim_num(x))).unwrap_or_default();
                    format!("{under} {day}{strike}{}", self.option_type.clone().unwrap_or_default()).split_whitespace().collect::<Vec<_>>().join(" ")
                } else {
                    format!("{under}{} FUT", if mon.is_empty() { String::new() } else { format!(" {mon}") })
                }
            }
        }
    }
}

pub fn trim_num(x: f64) -> String {
    if x.fract() == 0.0 { format!("{}", x as i64) } else { format!("{x}") }
}

fn strip_series(ts: &str) -> &str {
    for suf in ["-EQ", "-BE", "-BZ", "-SM", "-ST", "-IL", "-GB"] {
        if let Some(b) = ts.strip_suffix(suf) {
            return b;
        }
    }
    ts
}

/// 'YYYY-MM-DD' -> (year, 'DEC', 'DD')
fn expiry_parts(e: &str) -> Option<(String, String, String)> {
    let mut it = e.split('-');
    let y = it.next()?.to_string();
    let m: usize = it.next()?.parse().ok()?;
    let d = it.next()?.get(..2)?.to_string();
    Some((y, MONTHS.get(m.checked_sub(1)?)?.to_string(), d))
}

pub fn underlying_name(symbol: &str, trading: &str) -> String {
    let sym = symbol.trim();
    if !sym.is_empty() && sym != trading && !sym.chars().any(|c| c.is_ascii_digit()) {
        return sym.to_ascii_uppercase();
    }
    let head: String = trading.chars().take_while(|c| c.is_ascii_alphabetic() || *c == '&' || *c == '-').collect();
    let head = head.trim_end_matches('-');
    if head.is_empty() { trading.to_ascii_uppercase() } else { head.to_ascii_uppercase() }
}

const MONTHS: [&str; 12] = ["JAN", "FEB", "MAR", "APR", "MAY", "JUN", "JUL", "AUG", "SEP", "OCT", "NOV", "DEC"];

/// Expiry as unix s / ms / 'DDMMMYY' / ISO -> 'YYYY-MM-DD' (IST date) or None.
pub fn normalize_expiry(raw: Option<&Value>, fallback: Option<&Value>) -> Option<String> {
    let n = crate::util::numf(raw);
    if n.is_finite() && n > 86_400.0 {
        let ms = if n > 1e11 { n as i64 } else { (n * 1000.0) as i64 };
        return Some(crate::util::ist_date(ms));
    }
    for v in [raw, fallback] {
        let t = s(v);
        let t = t.trim();
        if t.is_empty() {
            continue;
        }
        // DDMMMYY / DDMMMYYYY
        let b = t.as_bytes();
        let digits_end = b.iter().take_while(|c| c.is_ascii_digit()).count();
        if (1..=2).contains(&digits_end) && t.len() >= digits_end + 5 {
            let mon = t[digits_end..digits_end + 3].to_ascii_uppercase();
            let yr = &t[digits_end + 3..];
            if let Some(mi) = MONTHS.iter().position(|m| *m == mon)
                && (yr.len() == 2 || yr.len() == 4)
                && yr.chars().all(|c| c.is_ascii_digit())
            {
                let y: i64 = yr.parse().ok()?;
                let y = if yr.len() == 2 { 2000 + y } else { y };
                return Some(format!("{y:04}-{:02}-{:0>2}", mi + 1, &t[..digits_end]));
            }
        }
        if t.len() >= 10 && t.as_bytes()[4] == b'-' && t.as_bytes()[7] == b'-' {
            return Some(t[..10].to_string());
        }
    }
    None
}

fn opt_u64(v: Option<&Value>) -> Option<u64> {
    let n = num(v);
    (n > 0.0).then_some(n as u64)
}

/// One search / scripInfo / watchlist / option-chain record -> Instrument. None for SPREAD rows, unknown exchanges,
/// rows without a token or symbol.
pub fn normalize(raw: &Row, hint_exchange: Option<u8>, hint_index: bool) -> Option<Instrument> {
    if s(raw.get("execution")).eq_ignore_ascii_case("SPREAD") {
        return None;
    }
    let ex = parse_exchange(raw.get("exchange").or_else(|| raw.get("exchangeCode"))).or_else(|| hint_exchange.map(|c| (c, false)))?;
    let token = num(raw.get("token").or_else(|| raw.get("instrumentToken")));
    if token <= 0.0 {
        return None;
    }
    let segment = Some(s(raw.get("segment"))).filter(|x| !x.is_empty());
    let mut itype = s(raw.get("instrumentName").or_else(|| raw.get("series")).or_else(|| raw.get("instrumentType")));
    if itype.is_empty() {
        itype = "EQ".into();
    }
    let seg = segment.as_deref().unwrap_or("").to_ascii_lowercase();
    let is_index = hint_index || ex.1 || seg == "indices" || seg == "idx" || itype.eq_ignore_ascii_case("INDICES");
    let mut trading = s(raw.get("tradingSymbol"));
    if trading.is_empty() {
        trading = s(raw.get("symbol"));
    }
    if trading.is_empty() {
        trading = s(raw.get("displayName"));
    }
    if trading.is_empty() {
        return None;
    }
    let symbol = Some(s(raw.get("symbol"))).filter(|x| !x.is_empty()).unwrap_or_else(|| trading.clone());
    let opt_raw = s(raw.get("optionType")).to_ascii_uppercase();
    let sym_opt = option_suffix(&trading);
    let option_type = if opt_raw == "CE" || opt_raw == "PE" {
        Some(opt_raw)
    } else if is_index {
        None
    } else {
        sym_opt.as_ref().map(|(_, t)| t.clone())
    };
    // scripInfo / search carry `strike` in paise; option-chain legs carry `strikePrice` in rupees.
    let paise = num(raw.get("strike"));
    let rupees = num(raw.get("strikePrice"));
    let strike = if paise > 0.0 {
        Some(paise / 100.0)
    } else if rupees > 0.0 {
        Some(rupees)
    } else if option_type.is_some() {
        sym_opt.map(|(k, _)| k)
    } else {
        None
    };
    // scripInfo says boardLotQuantity; search / chain rows have been seen with other spellings.
    let lot = ["boardLotQuantity", "lotSize", "lot_size", "marketLot", "lotQuantity", "marketLotSize", "lot", "minimumLot"]
        .iter()
        .map(|k| num(raw.get(*k)))
        .find(|n| *n > 0.0)
        .unwrap_or(0.0);
    let tick = num(raw.get("tickSize"));
    let name = s(raw.get("company").or_else(|| raw.get("companyName")).or_else(|| raw.get("displayName")));
    let tradable = raw.get("isTradable").and_then(Value::as_bool);
    Some(Instrument {
        exchange: ex.0,
        exchange_name: if is_index && is_equity(ex.0) { format!("{}_INDICES", exchange_name(ex.0)) } else { exchange_name(ex.0).to_string() },
        token: token as u64,
        trading_symbol: trading,
        name: if name.is_empty() { symbol.clone() } else { name },
        symbol,
        instrument_type: itype,
        segment,
        expiry: normalize_expiry(raw.get("expiry").or_else(|| raw.get("expiryDate")), raw.get("expiryString")),
        strike,
        option_type,
        lot_size: if lot > 0.0 { lot as u64 } else { 1 },
        tick_size: if tick > 0.0 {
            tick
        } else if ex.0 == CDS {
            0.0025
        } else {
            0.05
        },
        freeze_qty: opt_u64(raw.get("freeze").or_else(|| raw.get("freezeQty"))),
        underlying_token: opt_u64(raw.get("underlyingToken")),
        is_index,
        isin: Some(s(raw.get("isin"))).filter(|x| !x.is_empty()),
        is_tradable: tradable,
        alternate_token: opt_u64(raw.get("alternateToken")),
        dpr: parse_dpr(&s(raw.get("dpr"))),
        surveillance: Some(s(raw.get("shortCode")).trim().to_string()).filter(|x| !x.is_empty() && !x.eq_ignore_ascii_case("null")),
        trading_unit_factor: Some(num(raw.get("tradingUnitFactor"))).filter(|x| *x > 0.0),
        agri: s(raw.get("productCategory")).eq_ignore_ascii_case("agri"),
        mtf_eligible: raw.get("isMtfEligible").and_then(|v| v.as_bool().or_else(|| v.as_str().map(|x| x.eq_ignore_ascii_case("true") || x == "1"))),
    })
}

/// "1234.5 - 1508.9" -> (low, high)
fn parse_dpr(t: &str) -> Option<(f64, f64)> {
    let mut it = t.split_whitespace().filter(|x| *x != "-");
    let lo: f64 = it.next()?.parse().ok()?;
    let hi: f64 = it.next()?.parse().ok()?;
    (lo > 0.0 && hi >= lo).then_some((lo, hi))
}

/// "...24850CE" -> (24850, "CE")
fn option_suffix(ts: &str) -> Option<(f64, String)> {
    let up = ts.to_ascii_uppercase();
    let kind = if up.ends_with("CE") {
        "CE"
    } else if up.ends_with("PE") {
        "PE"
    } else {
        return None;
    };
    let body = &up[..up.len() - 2];
    let num_part: String = body.chars().rev().take_while(|c| c.is_ascii_digit() || *c == '.').collect::<Vec<_>>().into_iter().rev().collect();
    if num_part.is_empty() {
        return None;
    }
    num_part.parse::<f64>().ok().map(|k| (k, kind.to_string()))
}

/* ---------------------------------------------------------------- symbol syntax */

#[derive(Debug, PartialEq)]
pub struct ParsedSymbol {
    pub exchange: Option<(u8, bool)>,
    pub trading_symbol: String,
    pub token: Option<u64>,
}

/// "NSE:RELIANCE-EQ", "NFO:NIFTY26JAN24000CE#45678", "RELIANCE", "NSE_INDICES:Nifty 50", "NSE:#2885", "#2885"
pub fn parse_symbol(input: &str) -> ParsedSymbol {
    let t = input.trim();
    let (body, token) = match t.rsplit_once('#') {
        Some((b, n)) if !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()) => (b, n.parse().ok()),
        _ => (t, None),
    };
    if let Some((ex, sym)) = body.split_once(':')
        && let Some(code) = parse_exchange(Some(&Value::String(ex.to_string())))
    {
        return ParsedSymbol { exchange: Some(code), trading_symbol: sym.trim().to_string(), token };
    }
    ParsedSymbol { exchange: None, trading_symbol: body.trim().to_string(), token }
}

/// Common index nicknames -> matcher on index names.
pub fn index_alias(name: &str) -> Option<&'static [&'static str]> {
    let k: String = name.chars().filter(|c| !c.is_whitespace()).collect::<String>().to_ascii_uppercase();
    Some(match k.as_str() {
        "NIFTY" | "NIFTY50" => &["NIFTY 50", "NIFTY50"],
        "BANKNIFTY" | "NIFTYBANK" => &["NIFTY BANK", "NIFTYBANK", "BANKNIFTY"],
        "FINNIFTY" => &["NIFTY FIN SERVICE", "NIFTYFINSERVICE", "FINNIFTY"],
        "MIDCPNIFTY" | "NIFTYMIDSELECT" => &["NIFTY MID SELECT", "NIFTYMIDSELECT", "MIDCPNIFTY"],
        "NIFTYMIDCAP50" => &["NIFTY MIDCAP 50", "NIFTYMIDCAP50"],
        "NIFTYIT" => &["NIFTY IT", "NIFTYIT"],
        "NIFTYNXT50" => &["NIFTY NEXT 50", "NIFTYNEXT50", "NIFTYNXT50"],
        "SENSEX" => &["SENSEX"],
        "BANKEX" => &["BANKEX"],
        "INDIAVIX" | "VIX" => &["INDIA VIX", "INDIAVIX"],
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn row(v: Value) -> Row {
        v.as_object().unwrap().clone()
    }

    #[test]
    fn symbols() {
        assert_eq!(parse_symbol("NSE:RELIANCE-EQ"), ParsedSymbol { exchange: Some((NSE, false)), trading_symbol: "RELIANCE-EQ".into(), token: None });
        assert_eq!(parse_symbol("nfo:NIFTY26JAN24000CE#45678").token, Some(45678));
        assert_eq!(parse_symbol("NSE_INDICES:Nifty 50").exchange, Some((NSE, true)));
        assert_eq!(parse_symbol("RELIANCE").exchange, None);
        assert_eq!(parse_symbol("#2885").token, Some(2885));
    }

    #[test]
    fn normalizes_scrip_info() {
        let r = row(json!({"exchange": 2, "instrumentToken": 45678, "tradingSymbol": "NIFTY26D0124850CE", "symbol": "NIFTY",
            "strike": 2485000, "boardLotQuantity": 75, "tickSize": 0.05, "freeze": 1800, "underlyingToken": 26000, "expiry": "01DEC26"}));
        let i = normalize(&r, None, false).unwrap();
        assert_eq!(i.exchange, NFO);
        assert_eq!(i.strike, Some(24850.0));
        assert_eq!(i.option_type.as_deref(), Some("CE"));
        assert_eq!(i.lot_size, 75);
        assert_eq!(i.expiry.as_deref(), Some("2026-12-01"));
        assert_eq!(i.kind(), "option");
        assert_eq!(i.label(), "NIFTY 01 DEC 24850 CE");
        assert_eq!(parse_dpr("1234.5 - 1508.9"), Some((1234.5, 1508.9)));
    }

    #[test]
    fn indices_and_spreads() {
        let r = row(json!({"exchange": "NSE", "token": "26000", "tradingSymbol": "Nifty 50", "segment": "indices"}));
        let i = normalize(&r, None, false).unwrap();
        assert!(i.is_index);
        assert_eq!(i.exchange_name, "NSE_INDICES");
        assert_eq!(i.id(), "NSE:Nifty 50");
        assert_eq!(i.kind(), "index");
        assert!(normalize(&row(json!({"exchange": "NFO", "token": 1, "tradingSymbol": "X", "execution": "SPREAD"})), None, false).is_none());
    }

    #[test]
    fn lot_size_aliases() {
        for k in ["boardLotQuantity", "lotSize", "marketLot", "lot_size"] {
            let mut r = json!({"exchange": "NFO", "token": 1, "tradingSymbol": "INFY26DECFUT"});
            r[k] = json!(400);
            assert_eq!(normalize(&row(r), None, false).unwrap().lot_size, 400, "{k}");
        }
        let r = row(json!({"exchange": "NFO", "token": 1, "tradingSymbol": "INFY26DECFUT", "lotSize": "0", "marketLot": "400"}));
        assert_eq!(normalize(&r, None, false).unwrap().lot_size, 400);
    }

    #[test]
    fn instrument_roundtrips_through_json() {
        let r = row(
            json!({"exchange": 2, "instrumentToken": 45678, "tradingSymbol": "NIFTY26D0124850CE", "symbol": "NIFTY", "strike": 2485000, "lotSize": 75, "expiry": "01DEC26", "dpr": "1 - 2"}),
        );
        let i = normalize(&r, None, false).unwrap();
        let back: Instrument = serde_json::from_value(serde_json::to_value(&i).unwrap()).unwrap();
        assert_eq!(back.id(), i.id());
        assert_eq!(back.lot_size, 75);
        assert_eq!(back.dpr, Some((1.0, 2.0)));
    }

    #[test]
    fn stock_label() {
        let i = normalize(&row(json!({"exchange": "NSE", "token": 2885, "tradingSymbol": "RELIANCE-EQ"})), None, false).unwrap();
        assert_eq!(i.label(), "RELIANCE");
        assert_eq!(i.tick_size, 0.05);
    }

    #[test]
    fn expiry_formats() {
        assert_eq!(normalize_expiry(Some(&json!("02SEP25")), None).as_deref(), Some("2025-09-02"));
        assert_eq!(normalize_expiry(Some(&json!("2026-01-29T00:00:00")), None).as_deref(), Some("2026-01-29"));
        assert_eq!(normalize_expiry(Some(&json!(0)), None), None);
    }
}
