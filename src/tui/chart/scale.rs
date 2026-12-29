//! Price scales, nice axis ticks, time labels, intervals and live-candle bucketing.

use crate::cmd_market::Candle;
use crate::util;

/* ------------------------------------------------------------------ intervals */

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Intraday(i64),
    Daily,
    Weekly,
    Monthly,
}

pub struct Interval {
    pub label: &'static str,
    pub kind: Kind,
    /// Calendar days of history to request.
    pub days: i64,
}

pub const INTERVALS: [Interval; 10] = [
    Interval { label: "1m", kind: Kind::Intraday(1), days: 5 },
    Interval { label: "3m", kind: Kind::Intraday(3), days: 15 },
    Interval { label: "5m", kind: Kind::Intraday(5), days: 30 },
    Interval { label: "15m", kind: Kind::Intraday(15), days: 90 },
    Interval { label: "30m", kind: Kind::Intraday(30), days: 180 },
    Interval { label: "1h", kind: Kind::Intraday(60), days: 365 },
    Interval { label: "4h", kind: Kind::Intraday(240), days: 730 },
    Interval { label: "1D", kind: Kind::Daily, days: 1095 },
    Interval { label: "1W", kind: Kind::Weekly, days: 1825 },
    Interval { label: "1M", kind: Kind::Monthly, days: 3650 },
];
pub const DEFAULT_INTERVAL: usize = 7;

impl Kind {
    pub fn intraday(self) -> bool {
        matches!(self, Kind::Intraday(_))
    }
}

/* ------------------------------------------------------------------ scale */

/// Maps prices to half-rows (two per terminal row) inside a pane of `rows` rows.
#[derive(Clone, Copy, Debug)]
pub struct Scale {
    pub lo: f64,
    pub hi: f64,
    pub rows: u16,
}

impl Scale {
    pub fn new(lo: f64, hi: f64, rows: u16) -> Scale {
        let (mut lo, mut hi) = if lo.is_finite() && hi.is_finite() { (lo, hi) } else { (0.0, 1.0) };
        if hi - lo < 1e-9 {
            let pad = (hi.abs() * 0.01).max(0.5);
            lo -= pad;
            hi += pad;
        }
        Scale { lo, hi, rows }
    }
    pub fn halves(&self) -> i64 {
        self.rows as i64 * 2
    }
    /// Half-row index (0 = top) of a price, clamped into the pane.
    pub fn half(&self, p: f64) -> i64 {
        let f = (self.hi - p) / (self.hi - self.lo);
        let h = (f * self.halves() as f64).floor();
        if !h.is_finite() {
            return 0;
        }
        (h as i64).clamp(0, (self.halves() - 1).max(0))
    }
    /// Row (0 = top) holding a price, or None when outside the scale.
    pub fn row_of(&self, p: f64) -> Option<u16> {
        if !p.is_finite() || p < self.lo || p > self.hi {
            return None;
        }
        Some((self.half(p) / 2) as u16)
    }
    /// Price at the vertical middle of a row.
    pub fn price_at_row(&self, row: u16) -> f64 {
        let r = (row.min(self.rows.saturating_sub(1)) as f64 + 0.5) / self.rows.max(1) as f64;
        self.hi - r * (self.hi - self.lo)
    }
}

/// Round axis values inside [lo, hi], about `target` of them.
pub fn nice_ticks(lo: f64, hi: f64, target: usize) -> Vec<f64> {
    let range = hi - lo;
    if !(range.is_finite() && range > 0.0) || target == 0 {
        return vec![];
    }
    let raw = range / target as f64;
    let mag = 10f64.powf(raw.log10().floor());
    let norm = raw / mag;
    let mult = if norm <= 1.0 {
        1.0
    } else if norm <= 2.0 {
        2.0
    } else if norm <= 2.5 {
        2.5
    } else if norm <= 5.0 {
        5.0
    } else {
        10.0
    };
    let step = mult * mag;
    let mut v = (lo / step).ceil() * step;
    let mut out = vec![];
    while v <= hi && out.len() < 64 {
        out.push(v);
        v += step;
    }
    out
}

/// Decimals needed to print multiples of `step` exactly (capped at 2).
pub fn step_dp(step: f64) -> usize {
    let near = |x: f64| (x - x.round()).abs() < 1e-6;
    if near(step) {
        0
    } else if near(step * 10.0) {
        1
    } else {
        2
    }
}

/// Step between consecutive ticks (0 when fewer than two).
pub fn tick_step(t: &[f64]) -> f64 {
    if t.len() >= 2 { t[1] - t[0] } else { 1.0 }
}

/* ------------------------------------------------------------------ time */

const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
const DAYS: [&str; 7] = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];

/// (year, month, day, hour, minute) in IST.
pub fn parts(ms: i64) -> (i64, u32, u32, i64, i64) {
    let t = ms + util::IST_OFFSET_MS;
    let (y, m, d) = util::civil_from_days(t.div_euclid(util::DAY_MS));
    let mins = t.rem_euclid(util::DAY_MS) / 60_000;
    (y, m, d, mins / 60, mins % 60)
}

fn mon(m: u32) -> &'static str {
    MONTHS.get((m as usize).wrapping_sub(1)).copied().unwrap_or("")
}

/// Axis label for a bar. `new_day` marks the first label of a new date on intraday charts.
pub fn axis_label(kind: Kind, ms: i64, new_day: bool) -> String {
    let (y, m, d, hh, mm) = parts(ms);
    match kind {
        Kind::Intraday(_) if new_day => format!("{d:02} {}", mon(m)),
        Kind::Intraday(_) => format!("{hh:02}:{mm:02}"),
        Kind::Daily | Kind::Weekly => format!("{d:02} {}", mon(m)),
        Kind::Monthly => format!("{} {:02}", mon(m), y.rem_euclid(100)),
    }
}

/// Long label for the crosshair: "Mon 29 Dec 2026 09:15".
pub fn full_label(kind: Kind, ms: i64) -> String {
    let (y, m, d, hh, mm) = parts(ms);
    let wd = DAYS[util::ist_weekday(ms).rem_euclid(7) as usize];
    match kind {
        Kind::Intraday(_) => format!("{wd} {d:02} {} {y} {hh:02}:{mm:02}", mon(m)),
        Kind::Monthly => format!("{} {y}", mon(m)),
        _ => format!("{wd} {d:02} {} {y}", mon(m)),
    }
}

/// IST calendar day key.
pub fn day_key(ms: i64) -> i64 {
    util::ist_midnight(ms)
}

/* ------------------------------------------------------------------ live candles */

/// Start of the session-aligned bucket (09:15 IST origin) holding `t`, or None outside 09:15-15:30.
pub fn bucket_start(t: i64, mins: i64) -> Option<i64> {
    let mm = util::ist_minutes(t);
    if mins <= 0 || !(555..930).contains(&mm) {
        return None;
    }
    Some(util::ist_midnight(t) + (555 + (mm - 555) / mins * mins) * 60_000)
}

pub fn session_aligned(exchange_name: &str) -> bool {
    let e = exchange_name.to_ascii_uppercase();
    e.starts_with("NSE") || e.starts_with("BSE") || e.starts_with("NFO") || e.starts_with("BFO")
}

/// Start (UTC ms, IST midnight) of the daily / weekly (Monday) / monthly period holding `t`.
pub fn period_start(kind: Kind, t: i64) -> Option<i64> {
    let mid = util::ist_midnight(t);
    match kind {
        Kind::Intraday(_) => None,
        Kind::Daily => Some(mid),
        Kind::Weekly => Some(mid - util::ist_weekday(t) * util::DAY_MS),
        Kind::Monthly => {
            let (y, m, _) = util::civil_from_days((t + util::IST_OFFSET_MS).div_euclid(util::DAY_MS));
            Some(util::days_from_civil(y, m, 1) * util::DAY_MS - util::IST_OFFSET_MS)
        }
    }
}

/// Fold a live price into the candle list. Returns true when something changed.
pub fn apply_tick(c: &mut Vec<Candle>, kind: Kind, aligned: bool, ltp: f64, t: i64) -> bool {
    if !ltp.is_finite() || ltp <= 0.0 {
        return false;
    }
    let Some(last) = c.last().copied() else { return false };
    if let (Kind::Intraday(m), true) = (kind, aligned)
        && let Some(b) = bucket_start(t, m)
    {
        let lb = bucket_start(last.time, m).unwrap_or(last.time);
        if b > lb {
            c.push(Candle { time: b, open: ltp, high: ltp, low: ltp, close: ltp, volume: 0.0 });
            return true;
        }
    }
    if let Some(ps) = period_start(kind, t)
        && ps > period_start(kind, last.time).unwrap_or(last.time)
        && !(kind == Kind::Daily && util::ist_weekday(t) >= 5)
    {
        c.push(Candle { time: ps, open: ltp, high: ltp, low: ltp, close: ltp, volume: 0.0 });
        return true;
    }
    if let Some(l) = c.last_mut() {
        l.high = l.high.max(ltp);
        l.low = l.low.min(ltp);
        l.close = ltp;
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nice_ticks_round() {
        let t = nice_ticks(24_310.0, 24_480.0, 6);
        assert!(t.len() >= 3 && t.len() <= 9, "{t:?}");
        assert!(t.iter().all(|v| (v / 10.0).fract().abs() < 1e-9 || ((v / 10.0).fract() - 1.0).abs() < 1e-9));
        assert!(nice_ticks(5.0, 5.0, 6).is_empty());
        assert_eq!(step_dp(0.5), 1);
        assert_eq!(step_dp(25.0), 0);
        assert_eq!(step_dp(0.05), 2);
    }

    #[test]
    fn scale_half_rows() {
        let s = Scale::new(0.0, 100.0, 10);
        assert_eq!(s.half(100.0), 0);
        assert_eq!(s.half(0.0), 19);
        assert_eq!(s.half(50.0), 10);
        assert_eq!(s.row_of(150.0), None);
        assert!(Scale::new(5.0, 5.0, 4).hi > 5.0);
    }

    #[test]
    fn buckets_align_to_session_start() {
        // 2026-12-29 10:07 IST
        let day = util::days_from_civil(2026, 12, 29) * util::DAY_MS - util::IST_OFFSET_MS;
        let t = day + (10 * 60 + 7) * 60_000;
        assert_eq!(bucket_start(t, 5), Some(day + (10 * 60 + 5) * 60_000));
        assert_eq!(bucket_start(t, 60), Some(day + (9 * 60 + 15) * 60_000));
        assert_eq!(bucket_start(day + 8 * 3_600_000, 5), None);
        assert_eq!(bucket_start(day + (15 * 60 + 30) * 60_000, 5), None);
    }

    #[test]
    fn tick_updates_and_rolls() {
        let day = util::days_from_civil(2026, 12, 29) * util::DAY_MS - util::IST_OFFSET_MS;
        let t0 = day + (9 * 60 + 15) * 60_000;
        let mut c = vec![Candle { time: t0, open: 100.0, high: 101.0, low: 99.0, close: 100.5, volume: 10.0 }];
        assert!(apply_tick(&mut c, Kind::Intraday(5), true, 102.0, t0 + 60_000));
        assert_eq!(c.len(), 1);
        assert_eq!((c[0].high, c[0].close), (102.0, 102.0));
        assert!(apply_tick(&mut c, Kind::Intraday(5), true, 98.0, t0 + 5 * 60_000 + 1000));
        assert_eq!(c.len(), 2);
        assert_eq!(c[1].time, t0 + 5 * 60_000);
        assert_eq!(c[1].open, 98.0);
        // not session aligned: only updates
        assert!(apply_tick(&mut c, Kind::Intraday(5), false, 97.0, t0 + 20 * 60_000));
        assert_eq!(c.len(), 2);
    }

    #[test]
    fn daily_weekly_monthly_roll_to_new_candle() {
        let ist = |y, m, d| util::days_from_civil(y, m, d) * util::DAY_MS - util::IST_OFFSET_MS;
        let mk = |t| vec![Candle { time: t, open: 100.0, high: 101.0, low: 99.0, close: 100.5, volume: 10.0 }];
        // Tue 29 Dec 2026 -> same day: update only
        let mut c = mk(ist(2026, 12, 29));
        assert!(apply_tick(&mut c, Kind::Daily, true, 105.0, ist(2026, 12, 29) + 10 * 3_600_000));
        assert_eq!((c.len(), c[0].high, c[0].close), (1, 105.0, 105.0));
        // Wed 30 Dec: new daily candle
        assert!(apply_tick(&mut c, Kind::Daily, true, 98.0, ist(2026, 12, 30) + 9 * 3_600_000));
        assert_eq!(c.len(), 2);
        assert_eq!((c[1].time, c[1].open, c[1].high, c[1].low, c[1].close), (ist(2026, 12, 30), 98.0, 98.0, 98.0, 98.0));
        // Saturday tick does not start a daily candle
        let mut c = mk(ist(2026, 12, 31));
        assert!(apply_tick(&mut c, Kind::Daily, true, 90.0, ist(2027, 1, 2) + 3_600_000));
        assert_eq!(c.len(), 1);
        // weekly: Mon 28 Dec bucket; Thu 31 Dec same week, Mon 4 Jan new week
        let mut c = mk(ist(2026, 12, 28));
        apply_tick(&mut c, Kind::Weekly, true, 101.0, ist(2026, 12, 31) + 3_600_000);
        assert_eq!(c.len(), 1);
        apply_tick(&mut c, Kind::Weekly, true, 97.0, ist(2027, 1, 4) + 3_600_000);
        assert_eq!((c.len(), c[1].time, c[1].open), (2, ist(2027, 1, 4), 97.0));
        // monthly: Dec bucket, a tick on 1 Jan starts a new month
        let mut c = mk(ist(2026, 12, 1));
        apply_tick(&mut c, Kind::Monthly, true, 101.0, ist(2026, 12, 30));
        assert_eq!(c.len(), 1);
        apply_tick(&mut c, Kind::Monthly, true, 96.0, ist(2027, 1, 1) + 3_600_000);
        assert_eq!((c.len(), c[1].time), (2, ist(2027, 1, 1)));
    }

    #[test]
    fn labels() {
        let day = util::days_from_civil(2026, 12, 29) * util::DAY_MS - util::IST_OFFSET_MS;
        let t = day + (9 * 60 + 15) * 60_000;
        assert_eq!(axis_label(Kind::Intraday(5), t, false), "09:15");
        assert_eq!(axis_label(Kind::Intraday(5), t, true), "29 Dec");
        assert_eq!(axis_label(Kind::Daily, t, false), "29 Dec");
        assert_eq!(axis_label(Kind::Monthly, t, false), "Dec 26");
        assert!(full_label(Kind::Daily, t).starts_with("Tue 29 Dec 2026"));
    }
}
