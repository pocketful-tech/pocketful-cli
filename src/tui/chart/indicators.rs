//! Indicator maths. Every series is aligned with its input: undefined leading values are NaN.

use crate::cmd_market::Candle;
use crate::util;

pub fn sma(v: &[f64], n: usize) -> Vec<f64> {
    let mut out = vec![f64::NAN; v.len()];
    if n == 0 || v.len() < n {
        return out;
    }
    let mut sum: f64 = v[..n].iter().sum();
    out[n - 1] = sum / n as f64;
    for i in n..v.len() {
        sum += v[i] - v[i - n];
        out[i] = sum / n as f64;
    }
    out
}

/// EMA seeded with the SMA of the first `n` defined values (leading NaNs are skipped).
pub fn ema(v: &[f64], n: usize) -> Vec<f64> {
    let mut out = vec![f64::NAN; v.len()];
    if n == 0 {
        return out;
    }
    let Some(s) = v.iter().position(|x| x.is_finite()) else { return out };
    let seed_at = s + n - 1;
    if seed_at >= v.len() {
        return out;
    }
    let mut e: f64 = v[s..=seed_at].iter().sum::<f64>() / n as f64;
    out[seed_at] = e;
    let a = 2.0 / (n as f64 + 1.0);
    for i in seed_at + 1..v.len() {
        e = v[i] * a + e * (1.0 - a);
        out[i] = e;
    }
    out
}

/// (middle, upper, lower) with population standard deviation.
pub fn bollinger(v: &[f64], n: usize, k: f64) -> (Vec<f64>, Vec<f64>, Vec<f64>) {
    let mid = sma(v, n);
    let mut up = vec![f64::NAN; v.len()];
    let mut lo = vec![f64::NAN; v.len()];
    for i in 0..v.len() {
        if mid[i].is_finite() {
            let w = &v[i + 1 - n..=i];
            let var = w.iter().map(|x| (x - mid[i]).powi(2)).sum::<f64>() / n as f64;
            let sd = var.sqrt();
            up[i] = mid[i] + k * sd;
            lo[i] = mid[i] - k * sd;
        }
    }
    (mid, up, lo)
}

/// Session VWAP, reset at each IST calendar day.
pub fn vwap(c: &[Candle]) -> Vec<f64> {
    let mut out = Vec::with_capacity(c.len());
    let (mut day, mut pv, mut vol) = (i64::MIN, 0.0, 0.0);
    for x in c {
        let d = util::ist_midnight(x.time);
        if d != day {
            day = d;
            pv = 0.0;
            vol = 0.0;
        }
        let tp = (x.high + x.low + x.close) / 3.0;
        pv += tp * x.volume;
        vol += x.volume;
        out.push(if vol > 0.0 { pv / vol } else { tp });
    }
    out
}

/// Wilder's RSI.
pub fn rsi(v: &[f64], n: usize) -> Vec<f64> {
    let mut out = vec![f64::NAN; v.len()];
    if n == 0 || v.len() <= n {
        return out;
    }
    let (mut g, mut l) = (0.0, 0.0);
    for i in 1..=n {
        let d = v[i] - v[i - 1];
        g += d.max(0.0);
        l += (-d).max(0.0);
    }
    let (mut ag, mut al) = (g / n as f64, l / n as f64);
    let rs = |ag: f64, al: f64| if al == 0.0 { 100.0 } else { 100.0 - 100.0 / (1.0 + ag / al) };
    out[n] = rs(ag, al);
    for i in n + 1..v.len() {
        let d = v[i] - v[i - 1];
        ag = (ag * (n as f64 - 1.0) + d.max(0.0)) / n as f64;
        al = (al * (n as f64 - 1.0) + (-d).max(0.0)) / n as f64;
        out[i] = rs(ag, al);
    }
    out
}

/// (macd line, signal, histogram).
pub fn macd(v: &[f64], fast: usize, slow: usize, sig: usize) -> (Vec<f64>, Vec<f64>, Vec<f64>) {
    let f = ema(v, fast);
    let s = ema(v, slow);
    let line: Vec<f64> = f.iter().zip(&s).map(|(a, b)| a - b).collect();
    let signal = ema(&line, sig);
    let hist = line.iter().zip(&signal).map(|(a, b)| a - b).collect();
    (line, signal, hist)
}

/// All series the chart can show, computed over the full candle list.
#[derive(Default, Clone)]
pub struct Ind {
    pub sma: Vec<f64>,
    pub ema: Vec<f64>,
    pub bb_mid: Vec<f64>,
    pub bb_up: Vec<f64>,
    pub bb_lo: Vec<f64>,
    pub vwap: Vec<f64>,
    pub rsi: Vec<f64>,
    pub macd: Vec<f64>,
    pub signal: Vec<f64>,
    pub hist: Vec<f64>,
}

impl Ind {
    pub fn compute(c: &[Candle]) -> Ind {
        let close: Vec<f64> = c.iter().map(|x| x.close).collect();
        let (bb_mid, bb_up, bb_lo) = bollinger(&close, 20, 2.0);
        let (macd, signal, hist) = macd(&close, 12, 26, 9);
        Ind { sma: sma(&close, 20), ema: ema(&close, 50), bb_mid, bb_up, bb_lo, vwap: vwap(c), rsi: rsi(&close, 14), macd, signal, hist }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close_to(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-9
    }

    #[test]
    fn sma_basic() {
        let r = sma(&[1.0, 2.0, 3.0, 4.0, 5.0], 3);
        assert!(r[0].is_nan() && r[1].is_nan());
        assert!(close_to(r[2], 2.0) && close_to(r[3], 3.0) && close_to(r[4], 4.0));
        assert!(sma(&[1.0], 3)[0].is_nan());
    }

    #[test]
    fn ema_basic() {
        // seed = sma(1,2,3) = 2; alpha = 0.5
        let r = ema(&[1.0, 2.0, 3.0, 4.0, 5.0], 3);
        assert!(r[1].is_nan());
        assert!(close_to(r[2], 2.0) && close_to(r[3], 3.0) && close_to(r[4], 4.0));
    }

    #[test]
    fn bollinger_known_deviation() {
        // mean 5, population sd 2
        let (m, u, l) = bollinger(&[2.0, 4.0, 4.0, 4.0, 5.0, 5.0, 7.0, 9.0], 8, 2.0);
        assert!(close_to(m[7], 5.0) && close_to(u[7], 9.0) && close_to(l[7], 1.0));
        assert!(u[6].is_nan());
    }

    #[test]
    fn rsi_wilder() {
        let r = rsi(&[1.0, 2.0, 1.0, 2.0], 2);
        assert!(r[1].is_nan());
        assert!(close_to(r[2], 50.0)); // gains 1, losses 1
        assert!(close_to(r[3], 75.0)); // avg gain .75, avg loss .25
        let up = rsi(&[1.0, 2.0, 3.0, 4.0], 2);
        assert!(close_to(up[3], 100.0));
    }

    #[test]
    fn macd_small() {
        let v = [1.0, 2.0, 3.0, 4.0, 5.0];
        let (m, s, h) = macd(&v, 2, 3, 2);
        // ema2: 1.5, 2.5, 3.5, 4.5  ema3: 2, 3, 4 -> macd .5 from index 2
        assert!(m[1].is_nan());
        assert!(close_to(m[2], 0.5) && close_to(m[3], 0.5) && close_to(m[4], 0.5));
        assert!(s[2].is_nan() && close_to(s[3], 0.5) && close_to(h[3], 0.0));
    }

    #[test]
    fn vwap_resets_each_day() {
        let c = |t: i64, h: f64, l: f64, cl: f64, v: f64| Candle { time: t, open: cl, high: h, low: l, close: cl, volume: v };
        let d = util::DAY_MS;
        // start at 10:00 IST on a day so both candles share the day
        let t0 = util::ist_midnight(1_700_000_000_000) + 10 * 3_600_000;
        let r = vwap(&[c(t0, 12.0, 8.0, 10.0, 100.0), c(t0 + 60_000, 22.0, 18.0, 20.0, 300.0), c(t0 + d, 32.0, 28.0, 30.0, 50.0)]);
        assert!(close_to(r[0], 10.0));
        assert!(close_to(r[1], 17.5));
        assert!(close_to(r[2], 30.0));
    }
}
