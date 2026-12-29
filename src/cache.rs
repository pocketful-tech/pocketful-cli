//! On-disk cache of resolved instruments and search results (`<config dir>/cache/instruments.json`).
//! Valid until the next 08:00 IST (contracts change daily), capped in size, written atomically, ignored when corrupt.
//! Disabled by POCKETFUL_NO_CACHE=1.

use crate::instruments::Instrument;
use crate::util::ist_midnight;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

const DAY_MS: i64 = 86_400_000;
const REFRESH_AT_MS: i64 = 8 * 3_600_000;
/// Maximum entries per section (resolved / searches).
pub const MAX_ENTRIES: usize = 2_000;

#[derive(Serialize, Deserialize, Default)]
struct Data {
    /// Unix ms after which the whole file is stale.
    expires: i64,
    /// Oldest first.
    resolved: Vec<(String, Instrument)>,
    searches: Vec<(String, Vec<Instrument>)>,
}

/// The next 08:00 IST strictly after `now` (unix ms).
pub fn next_refresh(now: i64) -> i64 {
    let t = ist_midnight(now) + REFRESH_AT_MS;
    if now >= t { t + DAY_MS } else { t }
}

pub fn enabled() -> bool {
    !std::env::var("POCKETFUL_NO_CACHE").map(|v| !v.trim().is_empty() && v != "0" && !v.eq_ignore_ascii_case("false")).unwrap_or(false)
}

pub fn default_path() -> PathBuf {
    crate::config::config_dir().join("cache").join("instruments.json")
}

/// "  nifty   50 " -> "NIFTY 50"
pub fn norm_key(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ").to_ascii_uppercase()
}

pub fn search_key(text: &str, exchanges: &str, class: Option<&str>) -> String {
    format!("{}|{}|{}", norm_key(text), norm_key(exchanges), class.unwrap_or(""))
}

fn load(path: &Path, now: i64) -> Data {
    let Ok(text) = std::fs::read_to_string(path) else { return Data::default() };
    match serde_json::from_str::<Data>(&text) {
        // A stale file, or one stamped further ahead than a day (clock change / tampering), is ignored.
        Ok(d) if d.expires > now && d.expires <= now + DAY_MS + 1 => d,
        _ => Data::default(),
    }
}

fn save(path: &Path, d: &Data) {
    let Some(dir) = path.parent() else { return };
    if std::fs::create_dir_all(dir).is_err() {
        return;
    }
    let Ok(body) = serde_json::to_vec(d) else { return };
    let tmp = dir.join(format!("instruments.json.{}.tmp", std::process::id()));
    if std::fs::write(&tmp, body).is_err() {
        return;
    }
    if std::fs::rename(&tmp, path).is_err() {
        // Windows may refuse to replace a file another process has open.
        let _ = std::fs::remove_file(&tmp);
    }
}

pub fn get_resolved(path: &Path, now: i64, key: &str) -> Option<Instrument> {
    load(path, now).resolved.into_iter().find(|(k, _)| k == key).map(|(_, i)| i)
}

pub fn get_search(path: &Path, now: i64, key: &str) -> Option<Vec<Instrument>> {
    load(path, now).searches.into_iter().find(|(k, _)| k == key).map(|(_, v)| v)
}

fn upsert<T>(list: &mut Vec<(String, T)>, key: &str, v: T) {
    list.retain(|(k, _)| k != key);
    list.push((key.to_string(), v));
    if list.len() > MAX_ENTRIES {
        let extra = list.len() - MAX_ENTRIES;
        list.drain(..extra);
    }
}

pub fn put_resolved(path: &Path, now: i64, key: &str, inst: &Instrument) {
    let mut d = load(path, now);
    d.expires = next_refresh(now);
    upsert(&mut d.resolved, key, inst.clone());
    save(path, &d);
}

pub fn put_search(path: &Path, now: i64, key: &str, rows: &[Instrument]) {
    let mut d = load(path, now);
    d.expires = next_refresh(now);
    upsert(&mut d.searches, key, rows.to_vec());
    save(path, &d);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::instruments::normalize;
    use serde_json::json;

    fn inst(tok: u64) -> Instrument {
        normalize(json!({"exchange": "NFO", "token": tok, "tradingSymbol": "INFY26DECFUT", "lotSize": 400}).as_object().unwrap(), None, false).unwrap()
    }

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("pf-cache-test-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d.join("cache").join("instruments.json")
    }

    // 2026-12-29 12:00 IST
    const NOON: i64 = 1_798_525_800_000;

    #[test]
    fn refresh_boundary() {
        let m = ist_midnight(NOON);
        assert_eq!(next_refresh(m + 7 * 3_600_000), m + 8 * 3_600_000);
        assert_eq!(next_refresh(m + 8 * 3_600_000), m + DAY_MS + 8 * 3_600_000);
        assert_eq!(next_refresh(NOON), m + DAY_MS + 8 * 3_600_000);
    }

    #[test]
    fn roundtrip_and_expiry() {
        let p = tmp("rt");
        put_resolved(&p, NOON, "INFY FUT", &inst(5));
        put_search(&p, NOON, &search_key("infy", "NFO", None), &[inst(5), inst(6)]);
        assert_eq!(get_resolved(&p, NOON + 1000, "INFY FUT").unwrap().lot_size, 400);
        assert_eq!(get_search(&p, NOON, "INFY|NFO|").unwrap().len(), 2);
        assert!(get_resolved(&p, NOON, "OTHER").is_none());
        // Next morning 08:00 IST: stale.
        assert!(get_resolved(&p, next_refresh(NOON), "INFY FUT").is_none());
        let _ = std::fs::remove_dir_all(p.parent().unwrap().parent().unwrap());
    }

    #[test]
    fn corrupt_file_is_ignored_and_replaced() {
        let p = tmp("bad");
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, "{not json").unwrap();
        assert!(get_resolved(&p, NOON, "X").is_none());
        put_resolved(&p, NOON, "X", &inst(1));
        assert!(get_resolved(&p, NOON, "X").is_some());
        let _ = std::fs::remove_dir_all(p.parent().unwrap().parent().unwrap());
    }

    #[test]
    fn size_is_capped_oldest_dropped() {
        let mut v: Vec<(String, u8)> = vec![];
        for i in 0..MAX_ENTRIES + 5 {
            upsert(&mut v, &format!("k{i}"), 0);
        }
        assert_eq!(v.len(), MAX_ENTRIES);
        assert_eq!(v[0].0, "k5");
        upsert(&mut v, "k10", 1);
        assert_eq!(v.len(), MAX_ENTRIES);
        assert_eq!(v.last().unwrap().0, "k10");
    }

    #[test]
    fn keys_normalize() {
        assert_eq!(norm_key("  nifty   50 "), "NIFTY 50");
        assert_eq!(search_key("infy", "nse, bse", Some("FUT")), "INFY|NSE, BSE|FUT");
    }
}
