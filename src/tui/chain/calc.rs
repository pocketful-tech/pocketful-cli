//! Chain maths and number formatting.

use crate::cmd_market::StrikeRow;
use crate::instruments::Instrument;

/// Put OI / call OI over the strikes whose OI is known; None when there is no call OI yet.
pub(super) fn pcr(rows: &[StrikeRow], oi: &dyn Fn(&Instrument) -> Option<f64>) -> Option<f64> {
    let (mut c, mut p) = (0.0, 0.0);
    for r in rows {
        c += r.call.as_ref().and_then(|l| oi(&l.inst)).unwrap_or(0.0);
        p += r.put.as_ref().and_then(|l| oi(&l.inst)).unwrap_or(0.0);
    }
    if c > 0.0 { Some(p / c) } else { None }
}

/// Strike where option writers lose least: minimise sum(callOI * max(0, K - k)) + sum(putOI * max(0, k - K)).
pub(super) fn max_pain(rows: &[StrikeRow], oi: &dyn Fn(&Instrument) -> Option<f64>) -> Option<f64> {
    let data: Vec<(f64, f64, f64)> = rows
        .iter()
        .map(|r| (r.strike, r.call.as_ref().and_then(|l| oi(&l.inst)).unwrap_or(0.0), r.put.as_ref().and_then(|l| oi(&l.inst)).unwrap_or(0.0)))
        .collect();
    if data.iter().all(|d| d.1 <= 0.0 && d.2 <= 0.0) {
        return None;
    }
    let mut best: Option<(f64, f64)> = None;
    for (k, _, _) in &data {
        let pain: f64 = data.iter().map(|(s, c, p)| c * (k - s).max(0.0) + p * (s - k).max(0.0)).sum();
        if best.map(|b| pain < b.1).unwrap_or(true) {
            best = Some((*k, pain));
        }
    }
    best.map(|b| b.0)
}

/// Index of the strike nearest to spot.
pub(super) fn nearest_index(rows: &[StrikeRow], spot: f64) -> usize {
    rows.iter().enumerate().min_by(|a, b| (a.1.strike - spot).abs().total_cmp(&(b.1.strike - spot).abs())).map(|x| x.0).unwrap_or(0)
}

pub(super) fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

/// Calendar days from IST today to a 'YYYY-MM-DD' date.
pub(super) fn days_to(date: &str, now_secs: i64) -> Option<i64> {
    let mut it = date.split('-');
    let y: i64 = it.next()?.parse().ok()?;
    let m: i64 = it.next()?.parse().ok()?;
    let d: i64 = it.next()?.parse().ok()?;
    let today = (now_secs + 19_800).div_euclid(86_400);
    Some(days_from_civil(y, m, d) - today)
}

const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];

/// "2026-12-03" -> "03 Dec"
pub(super) fn short_date(date: &str) -> String {
    let mut it = date.split('-');
    let _y = it.next();
    let m: usize = it.next().and_then(|x| x.parse().ok()).unwrap_or(0);
    let d = it.next().unwrap_or("");
    match MONTHS.get(m.wrapping_sub(1)) {
        Some(mon) if !d.is_empty() => format!("{d} {mon}"),
        _ => date.to_string(),
    }
}

pub(super) fn now_secs() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

/// Short quantities: 950, 12.3K, 4.56L, 1.20Cr.
pub(super) fn qty(n: f64) -> String {
    let a = n.abs();
    if a >= 1e7 {
        format!("{:.2}Cr", n / 1e7)
    } else if a >= 1e5 {
        format!("{:.2}L", n / 1e5)
    } else if a >= 1e4 {
        format!("{:.1}K", n / 1e3)
    } else {
        format!("{n:.0}")
    }
}

pub(super) fn signed_qty(n: f64) -> String {
    if n > 0.0 { format!("+{}", qty(n)) } else { qty(n) }
}

pub(super) fn strike_text(k: f64) -> String {
    if k.fract().abs() < 1e-9 { crate::out::money(k, 0) } else { crate::out::money(k, 2) }
}

pub(super) fn fit(s: &str, w: usize) -> String {
    let n = s.chars().count();
    if n >= w { s.chars().skip(n - w).collect() } else { format!("{}{s}", " ".repeat(w - n)) }
}

/// Open interest for a table cell: 26,390 below a lakh, then 11.58L and 1.65Cr.
pub(super) fn oi_compact(n: f64) -> String {
    let a = n.abs();
    if a >= 1e7 {
        format!("{:.2}Cr", n / 1e7)
    } else if a >= 1e5 {
        format!("{:.2}L", n / 1e5)
    } else {
        crate::out::money(n, 0)
    }
}
