//! Loose JSON accessors (the gateway mixes strings and numbers freely), IST time helpers and small utilities.

use serde_json::{Map, Value};

pub type Row = Map<String, Value>;

/// Number from a number or numeric string; `NaN` when absent / not numeric.
pub fn numf(v: Option<&Value>) -> f64 {
    match v {
        Some(Value::Number(n)) => n.as_f64().unwrap_or(f64::NAN),
        Some(Value::String(s)) => s.trim().replace(',', "").parse::<f64>().unwrap_or(f64::NAN),
        Some(Value::Bool(b)) => f64::from(u8::from(*b)),
        _ => f64::NAN,
    }
}

/// Number or 0.
pub fn num(v: Option<&Value>) -> f64 {
    let n = numf(v);
    if n.is_finite() { n } else { 0.0 }
}

/// String form of a scalar ('' for null / missing / objects).
pub fn s(v: Option<&Value>) -> String {
    match v {
        Some(Value::String(x)) => x.clone(),
        Some(Value::Number(n)) => n.to_string(),
        Some(Value::Bool(b)) => b.to_string(),
        _ => String::new(),
    }
}

/// The list in a response: the value itself, `value[key]`, `value.data`, or `value.data[key]`.
pub fn list_of(v: &Value, key: Option<&str>) -> Vec<Row> {
    let to_rows = |a: &Vec<Value>| a.iter().filter_map(|x| x.as_object().cloned()).collect::<Vec<_>>();
    if let Some(a) = v.as_array() {
        return to_rows(a);
    }
    let Some(o) = v.as_object() else { return vec![] };
    if let Some(k) = key
        && let Some(Value::Array(a)) = o.get(k) {
            return to_rows(a);
        }
    match o.get("data") {
        Some(Value::Array(a)) => to_rows(a),
        Some(Value::Object(inner)) => match key.and_then(|k| inner.get(k)) {
            Some(Value::Array(a)) => to_rows(a),
            _ => vec![],
        },
        _ => vec![],
    }
}

/// First array found under any of the usual keys (depth-first, a few levels).
pub fn find_array(v: &Value, keys: &[&str], depth: u8) -> Vec<Value> {
    match v {
        Value::Array(a) => a.clone(),
        Value::Object(o) if depth > 0 => {
            for k in keys {
                if let Some(x) = o.get(*k) {
                    let r = find_array(x, keys, depth - 1);
                    if !r.is_empty() {
                        return r;
                    }
                }
            }
            vec![]
        }
        _ => vec![],
    }
}

/// First value stored under `key` anywhere in the tree (bounded depth).
pub fn find_key<'a>(v: &'a Value, key: &str, depth: u8) -> Option<&'a Value> {
    match v {
        Value::Object(o) => {
            if let Some(x) = o.get(key) {
                return Some(x);
            }
            if depth == 0 {
                return None;
            }
            o.values().find_map(|x| find_key(x, key, depth - 1))
        }
        Value::Array(a) if depth > 0 => a.iter().find_map(|x| find_key(x, key, depth - 1)),
        _ => None,
    }
}

pub fn round(n: f64, dp: i32) -> f64 {
    let f = 10f64.powi(dp);
    (n * f).round() / f
}

/* ---------------------------------------------------------------- time (UTC ms <-> IST civil) */

pub const IST_OFFSET_MS: i64 = 330 * 60_000;
pub const DAY_MS: i64 = 86_400_000;

pub fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

/// Days since 1970-01-01 -> (y, m, d). (H. Hinnant's civil_from_days.)
pub fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

pub fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let mp = (m as i64 + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// UTC ms -> "YYYY-MM-DD HH:MM:SS" in IST.
pub fn ist_datetime(ms: i64) -> String {
    if ms <= 0 {
        return String::new();
    }
    let t = ms + IST_OFFSET_MS;
    let days = t.div_euclid(DAY_MS);
    let rem = t.rem_euclid(DAY_MS) / 1000;
    let (y, m, d) = civil_from_days(days);
    format!("{y:04}-{m:02}-{d:02} {:02}:{:02}:{:02}", rem / 3600, (rem / 60) % 60, rem % 60)
}
pub fn ist_date(ms: i64) -> String {
    ist_datetime(ms).get(..10).unwrap_or_default().to_string()
}
pub fn ist_time(ms: i64) -> String {
    ist_datetime(ms).get(11..).unwrap_or_default().to_string()
}
/// Minutes since IST midnight.
pub fn ist_minutes(ms: i64) -> i64 {
    (ms + IST_OFFSET_MS).rem_euclid(DAY_MS) / 60_000
}
/// IST weekday, 0 = Monday.
pub fn ist_weekday(ms: i64) -> i64 {
    ((ms + IST_OFFSET_MS).div_euclid(DAY_MS) + 3).rem_euclid(7)
}

/// "2026-12-29", "2026-12-29 09:15", "2026-12-29T09:15:00" (IST wall clock), "now", "today",
/// "-5d" / "-3h" / "-90m" (relative), or epoch seconds / ms -> UTC ms.
pub fn parse_time(input: &str, now: i64) -> Option<i64> {
    let t = input.trim();
    match t.to_ascii_lowercase().as_str() {
        "now" => return Some(now),
        "today" => return Some(ist_midnight(now)),
        "yesterday" => return Some(ist_midnight(now) - DAY_MS),
        _ => {}
    }
    if let Some(rel) = t.strip_prefix('-') {
        let (n, unit) = rel.split_at(rel.len().saturating_sub(1));
        let n: i64 = n.parse().ok()?;
        let mult = match unit {
            "m" => 60_000,
            "h" => 3_600_000,
            "d" => DAY_MS,
            "w" => 7 * DAY_MS,
            "y" => 365 * DAY_MS,
            _ => return None,
        };
        return Some(now - n * mult);
    }
    if t.chars().all(|c| c.is_ascii_digit()) && t.len() >= 9 {
        let n: i64 = t.parse().ok()?;
        return Some(if n < 100_000_000_000 { n * 1000 } else { n });
    }
    let t = t.replace('T', " ");
    let (date, time) = t.split_once(' ').unwrap_or((&t, ""));
    let mut dp = date.split('-');
    let y: i64 = dp.next()?.parse().ok()?;
    let m: u32 = dp.next()?.parse().ok()?;
    let d: u32 = dp.next()?.parse().ok()?;
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
    let mut tp = time.split(':');
    let hh: i64 = tp.next().filter(|x| !x.is_empty()).map(|x| x.parse().unwrap_or(0)).unwrap_or(0);
    let mm: i64 = tp.next().map(|x| x.parse().unwrap_or(0)).unwrap_or(0);
    let ss: i64 = tp.next().map(|x| x.parse().unwrap_or(0)).unwrap_or(0);
    Some(days_from_civil(y, m, d) * DAY_MS + (hh * 3600 + mm * 60 + ss) * 1000 - IST_OFFSET_MS)
}

/// 00:00 IST of the day containing `ms`, as UTC ms.
pub fn ist_midnight(ms: i64) -> i64 {
    (ms + IST_OFFSET_MS).div_euclid(DAY_MS) * DAY_MS - IST_OFFSET_MS
}

/// Random UUID v4 (P-DeviceId).
pub fn uuid_v4() -> String {
    let mut b = [0u8; 16];
    getrandom::fill(&mut b).expect("OS randomness");
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let h: String = b.iter().map(|x| format!("{x:02x}")).collect();
    format!("{}-{}-{}-{}-{}", &h[0..8], &h[8..12], &h[12..16], &h[16..20], &h[20..32])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn civil_roundtrip() {
        for d in [-1000, 0, 1, 19_000, 20_000, 30_000] {
            let (y, m, dd) = civil_from_days(d);
            assert_eq!(days_from_civil(y, m, dd), d);
        }
        assert_eq!(civil_from_days(0), (1970, 1, 1));
    }

    #[test]
    fn ist_formatting() {
        // 2026-12-29 03:45:00 UTC = 09:15 IST
        let ms = parse_time("2026-12-29 09:15", 0).unwrap();
        assert_eq!(ist_datetime(ms), "2026-12-29 09:15:00");
        assert_eq!(ist_minutes(ms), 555);
        assert_eq!(ist_weekday(ms), 1); // Tuesday
    }

    #[test]
    fn relative_times() {
        let now = 1_000 * DAY_MS;
        assert_eq!(parse_time("-2d", now), Some(now - 2 * DAY_MS));
        assert_eq!(parse_time("1767000000", now), Some(1_767_000_000_000));
        assert_eq!(parse_time("garbage", now), None);
    }

    #[test]
    fn lists() {
        let v: Value = serde_json::json!({"data": {"orders": [{"a": 1}]}});
        assert_eq!(list_of(&v, Some("orders")).len(), 1);
        let v: Value = serde_json::json!({"holdings": [{"a": 1}, {"b": 2}]});
        assert_eq!(list_of(&v, Some("holdings")).len(), 2);
    }

    #[test]
    fn uuid_shape() {
        let u = uuid_v4();
        assert_eq!(u.len(), 36);
        assert_eq!(&u[14..15], "4");
    }
}
