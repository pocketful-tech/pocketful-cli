//! search / instrument / ltp / quote / depth / history / chain / market / watch / stream / watchlist

use crate::app::App;
use crate::cli::{ChainArgs, HistoryArgs, SearchArgs, StreamCmd, WatchArgs, WatchlistCmd};
use crate::error::{Error, Result};
use crate::feed::{Feed, FeedMode, Frame, Tick};
use crate::http::Opts;
use crate::instruments::{self, Instrument, exchange_name, normalize, normalize_expiry};
use crate::out::{Style, Table, col, compact, m2, money, pct, price, rcol, signed_cell, styled};
use crate::planner::Plan;
use crate::util::{self, DAY_MS, Row, find_array, find_key, ist_date, ist_datetime, ist_time, num, s};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::time::{Duration, Instant};

pub fn search(app: &mut App, a: SearchArgs) -> Result<()> {
    let text = a.text.join(" ");
    let scope = a.exchange.clone().unwrap_or_else(|| "NSE,BSE,NFO,BFO,MCX".into()).to_ascii_uppercase();
    let mut list = app.search(&text, &scope)?;
    // Indices only come back with assetClass=INDEX: list the ones matching the text first.
    if scope.contains("NSE") || scope.contains("BSE") {
        let idx_scope: Vec<&str> = scope.split(',').filter(|e| *e == "NSE" || *e == "BSE").collect();
        if let Ok(idx) = app.search_class(&text, &idx_scope.join(","), Some("INDEX")) {
            let mut idx: Vec<Instrument> = idx.into_iter().filter(|i| i.is_index).take(5).collect();
            idx.append(&mut list);
            list = idx;
        }
    }
    let mut seen = std::collections::HashSet::new();
    list.retain(|i| seen.insert((i.exchange, i.token)));
    list.truncate(a.limit);
    if app.g.json {
        app.out.json(&list);
        return Ok(());
    }
    let mut t = Table::new(vec![col("SYMBOL").p(9), col("NAME").p(5).max(32), col("TYPE").p(6), col("EXPIRY").p(4), rcol("LOT").p(3), rcol("TOKEN").p(2)])
        .empty(format!("Nothing found for '{text}'."));
    for i in &list {
        t.push(vec![
            i.id().into(),
            (if i.kind() == "stock" || i.kind() == "index" { i.name.clone() } else { i.label() }).into(),
            i.kind().into(),
            i.expiry.clone().unwrap_or_default().into(),
            (match (i.lot_size, i.kind()) {
                (n, _) if n > 1 => n.to_string(),
                (_, "future" | "option") => "-".to_string(),
                _ => String::new(),
            })
            .into(),
            i.token.to_string().into(),
        ]);
    }
    app.out.table(&t);
    Ok(())
}

pub fn instrument(app: &mut App, sym: &str) -> Result<()> {
    let i = app.resolve(sym)?;
    if app.g.json {
        app.out.json(&i);
        return Ok(());
    }
    app.out.kv(&[
        ("Symbol", i.id()),
        ("Name", i.label()),
        ("Company", if i.name != i.label() { i.name.clone() } else { String::new() }),
        ("Type", format!("{} ({})", i.kind(), i.instrument_type)),
        ("Token", i.token.to_string()),
        ("ISIN", i.isin.clone().unwrap_or_default()),
        ("Expiry", i.expiry.clone().unwrap_or_default()),
        ("Strike", i.strike.map(instruments::trim_num).unwrap_or_default()),
        ("Lot size", i.lot_size.to_string()),
        ("Tick size", instruments::trim_num(i.tick_size)),
        ("Freeze qty", i.freeze_qty.map(|f| f.to_string()).unwrap_or_default()),
        ("Price band", i.dpr.map(|(lo, hi)| format!("{} - {}", m2(lo), m2(hi))).unwrap_or_default()),
        ("Underlying", i.underlying_token.map(|t| t.to_string()).unwrap_or_default()),
        ("MTF", i.mtf_eligible.map(|m| if m { "eligible".into() } else { "no".into() }).unwrap_or_default()),
        ("Surveillance", i.surveillance.clone().map(|x| app.out.c(Style::Yellow, &x)).unwrap_or_default()),
    ]);
    Ok(())
}

pub fn ltp(app: &mut App, symbols: &[String]) -> Result<()> {
    let mut out = vec![];
    for sym in symbols {
        let i = app.resolve(sym)?;
        let p = app.ltp(&i)?;
        out.push((i, p));
    }
    if app.g.json {
        app.out.json(&out.iter().map(|(i, p)| json!({"symbol": i.id(), "token": i.token, "ltp": p})).collect::<Vec<_>>());
        return Ok(());
    }
    if out.len() == 1 && app.g.quiet {
        app.out.print(&price(out[0].1, out[0].0.tick_size));
        return Ok(());
    }
    let mut t = Table::new(vec![col("SYMBOL").p(9), rcol("LTP").p(9)]);
    for (i, p) in &out {
        t.push(vec![i.id().into(), price(*p, i.tick_size).into()]);
    }
    app.out.table(&t);
    Ok(())
}

/* ---------------------------------------------------------------- feed helpers */

pub fn open_feed(app: &mut App) -> Result<Feed> {
    let c = app.session()?;
    let token = app.token().unwrap_or_default();
    let mut f = Feed::new(&app.feed_host(), &c, &token, app.g.debug);
    f.connect()?;
    Ok(f)
}

/// One tick per (instrument, mode) within `wait`.
pub fn snapshot(feed: &mut Feed, keys: &[(u8, u32)], modes: &[FeedMode], wait: Duration) -> HashMap<(u8, u32, &'static str), Tick> {
    let mut got = HashMap::new();
    let want = keys.len() * modes.len();
    let end = Instant::now() + wait;
    while got.len() < want && Instant::now() < end {
        if let Some(Frame::Tick(t)) = feed.next(end.saturating_duration_since(Instant::now())) {
            got.insert((t.exchange, t.token, t.kind), t);
        }
    }
    got
}

pub fn chg_pct(t: &Tick) -> f64 {
    match (t.change, t.prev_close) {
        (Some(c), Some(p)) if p > 0.0 => c / p * 100.0,
        _ => 0.0,
    }
}

pub fn quote(app: &mut App, symbols: &[String]) -> Result<()> {
    let insts: Vec<Instrument> = symbols.iter().map(|s| app.resolve(s)).collect::<Result<_>>()?;
    let mut feed = open_feed(app)?;
    for i in &insts {
        feed.subscribe(i.exchange, i.token as u32, FeedMode::MarketData)?;
    }
    let keys: Vec<(u8, u32)> = insts.iter().map(|i| (i.exchange, i.token as u32)).collect();
    let got = snapshot(&mut feed, &keys, &[FeedMode::MarketData], Duration::from_secs(6));
    feed.close();
    let ticks: Vec<(&Instrument, Option<&Tick>)> = insts.iter().map(|i| (i, got.get(&(i.exchange, i.token as u32, "marketdata")))).collect();
    if app.g.json {
        app.out.json(&ticks.iter().map(|(i, t)| json!({"symbol": i.id(), "token": i.token, "quote": t})).collect::<Vec<_>>());
        return Ok(());
    }
    if ticks.len() == 1 {
        let (i, t) = ticks[0];
        let Some(t) = t else { return Err(Error::other("NoData", format!("No quote for {} (market closed or feed silent)", i.id()))) };
        let p = |v: Option<f64>| v.filter(|x| *x != 0.0).map(|x| price(x, i.tick_size)).unwrap_or_default();
        let pair = |a: Option<f64>, b: Option<f64>, sep: &str| {
            let (x, y) = (p(a), p(b));
            if x.is_empty() && y.is_empty() {
                String::new()
            } else {
                format!("{}{sep}{}", if x.is_empty() { "-".into() } else { x }, if y.is_empty() { "-".into() } else { y })
            }
        };
        app.out.kv(&[
            ("Symbol", format!("{}  {}", i.id(), app.out.c(Style::Dim, &i.label()))),
            (
                "LTP",
                format!(
                    "{}  {}",
                    p(t.ltp),
                    app.out.signed(t.change.unwrap_or(0.0), &format!("{} ({})", crate::out::signed_money(t.change.unwrap_or(0.0)), pct(chg_pct(t))))
                ),
            ),
            ("Open / High", pair(t.open, t.high, " / ")),
            ("Low / Close", pair(t.low, t.prev_close, " / ")),
            ("Bid / Ask", pair(t.bid, t.ask, " / ")),
            ("Volume", t.volume.filter(|v| *v > 0).map(|v| money(f64::from(v), 0)).unwrap_or_default()),
            ("Avg price", p(t.avg_price)),
            (
                "Buy / Sell qty",
                match (t.total_buy_qty, t.total_sell_qty) {
                    (Some(b), Some(s)) if b != 0.0 || s != 0.0 => format!("{} / {}", money(b, 0), money(s, 0)),
                    _ => String::new(),
                },
            ),
            (
                "OI",
                t.oi.filter(|x| *x > 0.0)
                    .map(|v| format!("{} ({})", money(v, 0), crate::out::signed_money(t.oi_change.unwrap_or(0.0)).trim_end_matches(".00")))
                    .unwrap_or_default(),
            ),
            ("52w high / low", pair(t.high52, t.low52, " / ")),
            ("Circuit", pair(t.lower_circuit, t.upper_circuit, " - ")),
            ("Time", ist_datetime(t.time)),
        ]);
        return Ok(());
    }
    let mut tb = Table::new(vec![
        col("SYMBOL").p(9),
        rcol("LTP").p(9),
        rcol("CHG%").p(8),
        rcol("OPEN").p(3),
        rcol("HIGH").p(4),
        rcol("LOW").p(4),
        rcol("CLOSE").p(3),
        rcol("VOLUME").p(6),
    ]);
    for (i, t) in &ticks {
        match t {
            Some(t) => tb.push(vec![
                i.id().into(),
                t.ltp.map(|x| price(x, i.tick_size)).unwrap_or_default().into(),
                signed_cell(t.change.unwrap_or(0.0), pct(chg_pct(t))),
                t.open.map(m2).unwrap_or_default().into(),
                t.high.map(m2).unwrap_or_default().into(),
                t.low.map(m2).unwrap_or_default().into(),
                t.prev_close.map(m2).unwrap_or_default().into(),
                t.volume.map(|v| compact(f64::from(v))).unwrap_or_default().into(),
            ]),
            None => tb.push(vec![i.id().into(), styled("no data", Some(Style::Dim))]),
        }
    }
    app.out.table(&tb);
    Ok(())
}

pub fn depth(app: &mut App, sym: &str) -> Result<()> {
    let i = app.resolve(sym)?;
    let mut feed = open_feed(app)?;
    feed.subscribe(i.exchange, i.token as u32, FeedMode::SnapQuote)?;
    feed.subscribe(i.exchange, i.token as u32, FeedMode::Compact)?;
    let got = snapshot(&mut feed, &[(i.exchange, i.token as u32)], &[FeedMode::SnapQuote, FeedMode::Compact], Duration::from_secs(6));
    feed.close();
    let Some(d) = got.get(&(i.exchange, i.token as u32, "depth")) else {
        return Err(Error::other("NoData", format!("No depth for {} (market closed or feed silent)", i.id())));
    };
    let ltp = got.get(&(i.exchange, i.token as u32, "compact")).and_then(|t| t.ltp);
    if app.g.json {
        app.out.json(&json!({"symbol": i.id(), "ltp": ltp, "bids": d.bids, "asks": d.asks, "totalBuyQty": d.total_buy_qty, "totalSellQty": d.total_sell_qty}));
        return Ok(());
    }
    app.out.print(&format!("{}  LTP {}", app.out.c(Style::Bold, &i.id()), ltp.map(|x| price(x, i.tick_size)).unwrap_or_else(|| "-".into())));
    let mut t = Table::new(vec![rcol("ORDERS").p(9), rcol("BID QTY").p(9), rcol("BID").p(9), rcol("ASK").p(9), rcol("ASK QTY").p(9), rcol("ORDERS ").p(9)]);
    for k in 0..5 {
        let (b, a) = (d.bids.get(k).copied().unwrap_or_default(), d.asks.get(k).copied().unwrap_or_default());
        t.push(vec![
            b.orders.to_string().into(),
            money(f64::from(b.qty), 0).into(),
            styled(price(b.price, i.tick_size), Some(Style::Green)),
            styled(price(a.price, i.tick_size), Some(Style::Red)),
            money(f64::from(a.qty), 0).into(),
            a.orders.to_string().into(),
        ]);
    }
    t.push(vec![
        "".into(),
        styled(d.total_buy_qty.map(|v| money(v, 0)).unwrap_or_default(), Some(Style::Dim)),
        styled("total", Some(Style::Dim)),
        styled("total", Some(Style::Dim)),
        styled(d.total_sell_qty.map(|v| money(v, 0)).unwrap_or_default(), Some(Style::Dim)),
        "".into(),
    ]);
    app.out.table(&t);
    Ok(())
}

/* ---------------------------------------------------------------- history */

pub struct Spec {
    pub candle_type: &'static str,
    pub duration: &'static str,
    pub window_days: i64,
    pub default_days: f64,
    pub agg: Option<char>,
}

pub fn spec_of(i: &str) -> Option<Spec> {
    let m = |d: &'static str, w: i64| Spec { candle_type: "1", duration: d, window_days: w, default_days: 4.0, agg: None };
    let h = |d: &'static str| Spec { candle_type: "2", duration: d, window_days: 730, default_days: 60.0, agg: None };
    Some(match i {
        "1m" | "1" => m("1", 90),
        "2m" | "2" => m("2", 120),
        "3m" | "3" => m("3", 120),
        "5m" | "5" => m("5", 120),
        "10m" | "10" => m("10", 180),
        "15m" | "15" => m("15", 365),
        "30m" | "30" => m("30", 365),
        "45m" | "45" => m("45", 365),
        "1h" | "60m" | "60" => h("1"),
        "2h" | "120m" | "120" => h("2"),
        "3h" | "180m" | "180" => h("3"),
        "4h" | "240m" | "240" => h("4"),
        "1d" | "d" | "1D" | "D" | "day" => Spec { candle_type: "3", duration: "1", window_days: 1825, default_days: 365.0, agg: None },
        "1w" | "w" | "1W" | "W" | "week" => Spec { candle_type: "3", duration: "1", window_days: 1825, default_days: 365.0 * 3.0, agg: Some('w') },
        "1M" | "M" | "1mo" | "mo" | "month" => Spec { candle_type: "3", duration: "1", window_days: 1825, default_days: 3650.0, agg: Some('m') },
        _ => return None,
    })
}

/// Candle timestamp -> UTC ms. Numbers < 1e11 are seconds; zone-less strings are IST wall clock.
pub fn candle_time(v: Option<&Value>) -> Option<i64> {
    let n = util::numf(v);
    if n.is_finite() && n > 0.0 {
        return Some(if n < 1e11 { (n * 1000.0) as i64 } else { n as i64 });
    }
    let t = s(v);
    let t = t.trim();
    if t.is_empty() {
        return None;
    }
    if let Some(x) = t.strip_suffix('Z') {
        return util::parse_time(x.split('.').next().unwrap_or(x), 0).map(|ms| ms + util::IST_OFFSET_MS);
    }
    let base = t.strip_suffix("+05:30").unwrap_or(t);
    util::parse_time(base.split('.').next().unwrap_or(base), 0)
}

#[derive(Clone, Copy, serde::Serialize)]
pub struct Candle {
    pub time: i64,
    pub open: f64,
    pub high: f64,
    pub low: f64,
    pub close: f64,
    pub volume: f64,
}

pub fn parse_candles(data: &Value) -> Vec<Candle> {
    let rows = match find_key(data, "candles", 4) {
        Some(Value::Array(a)) => a.clone(),
        _ => find_array(data, &["candles", "data"], 3),
    };
    let mut out: Vec<Candle> = rows
        .iter()
        .filter_map(|r| {
            let (t, o, h, l, c, v) = match r {
                Value::Array(a) => (a.first(), a.get(1), a.get(2), a.get(3), a.get(4), a.get(5)),
                Value::Object(m) => (m.get("time"), m.get("open"), m.get("high"), m.get("low"), m.get("close"), m.get("volume")),
                _ => return None,
            };
            let c = Candle { time: candle_time(t)?, open: util::numf(o), high: util::numf(h), low: util::numf(l), close: util::numf(c), volume: num(v) };
            (c.open.is_finite() && c.high.is_finite() && c.low.is_finite() && c.close.is_finite()).then_some(c)
        })
        .collect();
    out.sort_by_key(|c| c.time);
    out.dedup_by_key(|c| c.time);
    out
}

/// Daily candles -> weekly (Monday) or monthly (1st) buckets, keyed by the IST calendar.
pub fn aggregate(daily: &[Candle], kind: char) -> Vec<Candle> {
    let mut out: Vec<Candle> = vec![];
    for c in daily {
        let mid = util::ist_midnight(c.time);
        let key = if kind == 'w' {
            mid - util::ist_weekday(c.time) * DAY_MS
        } else {
            let (y, m, _) = util::civil_from_days((c.time + util::IST_OFFSET_MS).div_euclid(DAY_MS));
            util::days_from_civil(y, m, 1) * DAY_MS - util::IST_OFFSET_MS
        };
        match out.last_mut() {
            Some(b) if b.time == key => {
                b.high = b.high.max(c.high);
                b.low = b.low.min(c.low);
                b.close = c.close;
                b.volume += c.volume;
            }
            _ => out.push(Candle { time: key, ..*c }),
        }
    }
    out
}

pub fn history(app: &mut App, a: HistoryArgs) -> Result<()> {
    let spec =
        spec_of(a.interval.trim()).ok_or_else(|| Error::usage_hint(format!("Unknown interval '{}'", a.interval), "1m 3m 5m 15m 30m 1h 2h 4h 1d 1w 1M"))?;
    let now = util::now_ms();
    let to = match &a.to {
        Some(t) => util::parse_time(t, now).ok_or_else(|| Error::usage(format!("Bad --to '{t}'")))?,
        None => now,
    };
    let from = match (&a.from, a.days) {
        (Some(f), _) => util::parse_time(f, now).ok_or_else(|| Error::usage(format!("Bad --from '{f}'")))?,
        (None, Some(d)) => to - (d * DAY_MS as f64) as i64,
        (None, None) => to - (spec.default_days * DAY_MS as f64) as i64,
    };
    if from >= to {
        return Err(Error::usage("--from must be before --to"));
    }
    app.session()?;
    let i = app.resolve(&a.symbol)?;
    let mut candles = vec![];
    let step = spec.window_days * DAY_MS;
    let mut end = to;
    while end > from {
        let start = (end - step).max(from);
        let body = json!({"candleType": spec.candle_type, "dataDuration": spec.duration, "startTime": (start / 1000).to_string(),
            "endTime": (end / 1000).to_string(), "exchange": i.exchange_name, "token": i.token.to_string()});
        let d = app.api().post("v1/screeners/chartData", &body)?;
        let chunk = parse_candles(&d);
        let empty = chunk.is_empty();
        candles.extend(chunk);
        if empty && end != to {
            break; // ran past the start of the available history
        }
        end = start;
    }
    candles.sort_by_key(|c| c.time);
    candles.dedup_by_key(|c| c.time);
    candles.retain(|c| c.time >= from - DAY_MS && c.time <= to);
    if let Some(k) = spec.agg {
        candles = aggregate(&candles, k);
    }
    if let Some(n) = a.last {
        let skip = candles.len().saturating_sub(n);
        candles.drain(..skip);
    }
    let daily = spec.candle_type == "3";
    let fmt_t = |t: i64| if daily { ist_date(t) } else { ist_datetime(t)[..16].to_string() };
    if a.csv {
        let mut o = String::from("time,open,high,low,close,volume\n");
        for c in &candles {
            let iso = if daily { ist_date(c.time) } else { format!("{}+05:30", ist_datetime(c.time).replace(' ', "T")) };
            o.push_str(&format!("{iso},{},{},{},{},{}\n", c.open, c.high, c.low, c.close, c.volume));
        }
        let _ = std::io::Write::write_all(&mut std::io::stdout(), o.as_bytes());
        return Ok(());
    }
    if app.g.json {
        app.out.json(&json!({"symbol": i.id(), "interval": a.interval, "candles": candles.iter().map(|c| json!({"time": c.time, "date": fmt_t(c.time),
            "open": c.open, "high": c.high, "low": c.low, "close": c.close, "volume": c.volume})).collect::<Vec<_>>()}));
        return Ok(());
    }
    let mut t =
        Table::new(vec![col("TIME").p(9), rcol("OPEN").p(6), rcol("HIGH").p(7), rcol("LOW").p(7), rcol("CLOSE").p(9), rcol("CHG%").p(5), rcol("VOLUME").p(4)])
            .empty("No candles in this range (market holiday, or before the listing date).");
    let mut prev: Option<f64> = None;
    for c in &candles {
        let ch = prev.map(|p| if p > 0.0 { (c.close - p) / p * 100.0 } else { 0.0 });
        t.push(vec![
            fmt_t(c.time).into(),
            price(c.open, i.tick_size).into(),
            price(c.high, i.tick_size).into(),
            price(c.low, i.tick_size).into(),
            price(c.close, i.tick_size).into(),
            ch.map(|x| signed_cell(x, pct(x))).unwrap_or_else(|| "".into()),
            compact(c.volume).into(),
        ]);
        prev = Some(c.close);
    }
    app.out.table(&t);
    if !app.g.quiet && !candles.is_empty() {
        app.out.hint(&format!("{} candles of {} {}", candles.len(), a.interval, i.id()));
    }
    Ok(())
}

/* ---------------------------------------------------------------- option chain */

pub struct Leg {
    pub inst: Instrument,
    pub close: f64,
}
pub struct StrikeRow {
    pub strike: f64,
    pub call: Option<Leg>,
    pub put: Option<Leg>,
}
pub struct Expiry {
    pub label: String,
    pub date: String,
    pub strikes: Vec<StrikeRow>,
}

pub fn parse_chain(data: &Value, dx: u8) -> Vec<Expiry> {
    let mut rows = find_array(data, &["data", "expiries", "result"], 3);
    if rows.len() == 1 && rows[0].get("strikes").is_none() {
        rows = find_array(&rows[0], &["data", "expiries", "result"], 3);
    }
    let mut out = vec![];
    for e in rows {
        let Some(strikes) = e.get("strikes").and_then(Value::as_array) else { continue };
        let label = s(e.get("expiryDate").or_else(|| e.get("expiry")));
        let mut list = vec![];
        for st in strikes {
            let k = num(st.get("strikePrice"));
            let leg = |v: Option<&Value>, side: &str| -> Option<Leg> {
                let mut r: Row = v?.as_object()?.clone();
                r.insert("strikePrice".into(), json!(k));
                r.remove("strike");
                r.entry("optionType").or_insert(json!(side));
                let mut inst = normalize(&r, Some(dx), false)?;
                inst.strike = Some(k);
                inst.option_type = Some(side.into());
                Some(Leg { close: num(r.get("closePrice")), inst })
            };
            let call = leg(st.get("callOption"), "CE");
            let put = leg(st.get("putOption"), "PE");
            if call.is_some() || put.is_some() {
                list.push(StrikeRow { strike: k, call, put });
            }
        }
        list.sort_by(|a, b| a.strike.total_cmp(&b.strike));
        let date = normalize_expiry(Some(&Value::String(label.clone())), None).unwrap_or_default();
        out.push(Expiry { label, date, strikes: list });
    }
    out.sort_by(|a, b| a.date.cmp(&b.date));
    out
}

/// Spec ATM: the largest strike strictly below spot (else the first).
pub fn atm_index(strikes: &[StrikeRow], spot: f64) -> usize {
    strikes.iter().rposition(|r| r.strike < spot).unwrap_or(0)
}

pub fn chain(app: &mut App, a: ChainArgs) -> Result<()> {
    app.session()?;
    let p = instruments::parse_symbol(&a.underlying);
    // Underlying instrument and the token the chain API wants.
    let under = if p.exchange.map(|e| e.0) == Some(instruments::MCX) {
        let sym = p.trading_symbol.to_ascii_uppercase();
        let mut futs: Vec<Instrument> = app.search(&sym, "MCX")?.into_iter().filter(|i| i.kind() == "future" && i.symbol.eq_ignore_ascii_case(&sym)).collect();
        futs.sort_by(|x, y| x.expiry.cmp(&y.expiry));
        let f = futs.into_iter().next().ok_or_else(|| Error::not_found(format!("No MCX future for {sym}")))?;
        app.scrip_info(f.exchange, f.token, false).unwrap_or(f)
    } else {
        app.resolve(&a.underlying)?
    };
    let dx_name = instruments::derivative_exchange(under.exchange).ok_or_else(|| Error::usage(format!("{} has no option chain", under.id())))?;
    let dx = instruments::parse_exchange(Some(&json!(dx_name))).map(|e| e.0).unwrap_or(instruments::NFO);
    // NFO / BFO contracts point at their underlying; an MCX chain is keyed by the future contract itself (the
    // commodity's underlying token returns expiries without strikes).
    let is_deriv = matches!(under.exchange, instruments::NFO | instruments::BFO);
    let token = if is_deriv { under.underlying_token.unwrap_or(under.token) } else { under.token };
    let spot_inst = if under.exchange == instruments::MCX || !is_deriv {
        under.clone()
    } else {
        let ex = instruments::spot_exchange(under.exchange);
        app.scrip_info(ex, token, false).unwrap_or_else(|_| Instrument { exchange: ex, token, ..under.clone() })
    };
    let spot = app.ltp(&spot_inst).unwrap_or(0.0);
    let d = app.api().post("v1/optionchain/fetchOptionChain", &json!({"exchange": dx_name, "token": token, "num": 100, "price": spot}))?;
    let expiries = parse_chain(&d, dx);
    if expiries.is_empty() {
        return Err(Error::not_found(format!("No options listed for {}", under.label())));
    }
    if a.expiries {
        if app.g.json {
            app.out.json(&expiries.iter().map(|e| json!({"expiry": e.date, "label": e.label, "strikes": e.strikes.len()})).collect::<Vec<_>>());
        } else {
            for (n, e) in expiries.iter().enumerate() {
                app.out.print(&format!("{:>2}  {}  {}", n + 1, e.date, app.out.c(Style::Dim, &format!("{} strikes", e.strikes.len()))));
            }
        }
        return Ok(());
    }
    let exp = match &a.expiry {
        None => &expiries[0],
        Some(x) => {
            let want = x.trim().to_ascii_uppercase();
            let by_index = want.parse::<usize>().ok().filter(|n| *n >= 1 && *n <= expiries.len() && want.len() <= 2).map(|n| &expiries[n - 1]);
            let norm = normalize_expiry(Some(&Value::String(want.clone())), None).unwrap_or_default();
            by_index
                .or_else(|| expiries.iter().find(|e| e.date == want || e.date == norm || e.label.eq_ignore_ascii_case(&want)))
                .ok_or_else(|| Error::usage_hint(format!("No expiry '{x}'"), format!("pf chain {} --expiries", a.underlying)))?
        }
    };
    let atm = atm_index(&exp.strikes, spot);
    let lo = atm.saturating_sub(a.strikes);
    let hi = (atm + a.strikes + 1).min(exp.strikes.len());
    let rows = &exp.strikes[lo..hi];
    let greeks = a.greeks || a.watch;

    let mut live: HashMap<(u8, u32), Tick> = HashMap::new();
    let mut feed = None;
    if greeks {
        let mut f = open_feed(app)?;
        for r in rows {
            for l in [&r.call, &r.put].into_iter().flatten() {
                f.subscribe(l.inst.exchange, l.inst.token as u32, FeedMode::Greek)?;
            }
        }
        f.subscribe(spot_inst.exchange, spot_inst.token as u32, FeedMode::Compact)?;
        let want = rows.iter().map(|r| r.call.is_some() as usize + r.put.is_some() as usize).sum::<usize>();
        let end = Instant::now() + Duration::from_secs(4);
        while live.len() < want && Instant::now() < end {
            if let Some(Frame::Tick(t)) = f.next(Duration::from_millis(200)) {
                live.insert((t.exchange, t.token), t);
            }
        }
        feed = Some(f);
    }
    let mut spot_now = spot;
    let mut last_draw = Instant::now() - Duration::from_secs(5);
    loop {
        if let Some(t) = live.get(&(spot_inst.exchange, spot_inst.token as u32)).and_then(|t| t.ltp) {
            spot_now = t;
        }
        let leg_view = |l: &Option<Leg>| -> Value {
            let Some(l) = l else { return Value::Null };
            let t = live.get(&(l.inst.exchange, l.inst.token as u32)).filter(|t| t.kind == "greek");
            json!({"symbol": l.inst.trading_symbol, "token": l.inst.token, "close": l.close, "ltp": t.and_then(|t| t.ltp),
                "iv": t.and_then(|t| t.iv), "delta": t.and_then(|t| t.delta), "gamma": t.and_then(|t| t.gamma), "theta": t.and_then(|t| t.theta),
                "vega": t.and_then(|t| t.vega), "oi": t.and_then(|t| t.oi), "oiChange": t.and_then(|t| t.oi_change)})
        };
        if app.g.json {
            let v = json!({"underlying": under.label(), "spot": spot_now, "expiry": exp.date, "atm": exp.strikes.get(atm).map(|r| r.strike), "time": util::now_ms(),
                "strikes": rows.iter().map(|r| json!({"strike": r.strike, "call": leg_view(&r.call), "put": leg_view(&r.put)})).collect::<Vec<_>>()});
            if a.watch { app.out.line(&v) } else { app.out.json(&v) }
        } else {
            let f = |v: &Value, k: &str, dp: usize| v.get(k).and_then(Value::as_f64).map(|x| money(x, dp)).unwrap_or_default();
            let mut cols = vec![];
            if greeks {
                cols.extend([rcol("OI").p(3), rcol("IV").p(4), rcol("DELTA").p(2)]);
            }
            cols.extend([rcol("CALL").p(8), col("  STRIKE  ").p(9), rcol("PUT").p(8)]);
            if greeks {
                cols.extend([rcol("DELTA ").p(2), rcol("IV ").p(4), rcol("OI ").p(3)]);
            }
            let mut t = Table::new(cols);
            for (n, r) in rows.iter().enumerate() {
                let (c, p) = (leg_view(&r.call), leg_view(&r.put));
                let px = |v: &Value| {
                    let l = v.get("ltp").and_then(Value::as_f64).filter(|x| *x > 0.0);
                    l.or_else(|| v.get("close").and_then(Value::as_f64)).map(m2).unwrap_or_default()
                };
                let is_atm = lo + n == atm;
                let itm_call = r.strike < spot_now;
                let strike = format!("  {:^8}  ", instruments::trim_num(r.strike));
                let mut cells: Vec<crate::out::Cell> = vec![];
                if greeks {
                    cells.extend([f(&c, "oi", 2).into(), f(&c, "iv", 2).into(), f(&c, "delta", 2).into()]);
                }
                cells.push(styled(px(&c), if itm_call { Some(Style::Bold) } else { None }));
                cells.push(styled(strike, Some(if is_atm { Style::Yellow } else { Style::Cyan })));
                cells.push(styled(px(&p), if !itm_call { Some(Style::Bold) } else { None }));
                if greeks {
                    cells.extend([f(&p, "delta", 2).into(), f(&p, "iv", 2).into(), f(&p, "oi", 2).into()]);
                }
                t.push(cells);
            }
            let head = format!(
                "{}  spot {}  expiry {}{}",
                app.out.c(Style::Bold, &under.label()),
                m2(spot_now),
                exp.date,
                if greeks { String::new() } else { app.out.c(Style::Dim, "  (prices: last close; --greeks for live)") }
            );
            let body = t.render(app.out.width, app.out.color);
            if a.watch {
                app.out
                    .print(&format!("\x1b[H\x1b[2J{head}\n{body}\n{}", app.out.c(Style::Dim, &format!("live {} · Ctrl+C to stop", ist_time(util::now_ms())))));
            } else {
                app.out.print(&head);
                app.out.print(&body);
            }
        }
        if !a.watch {
            break;
        }
        // Collect ticks for ~1 s between redraws.
        let f = feed.as_mut().expect("feed");
        while last_draw.elapsed() < Duration::from_secs(1) {
            if let Some(Frame::Tick(t)) = f.next(Duration::from_millis(200)) {
                live.insert((t.exchange, t.token), t);
            }
        }
        last_draw = Instant::now();
    }
    if let Some(mut f) = feed {
        f.close();
    }
    Ok(())
}

/* ---------------------------------------------------------------- market status */

pub fn market(app: &mut App) -> Result<()> {
    let rows = app.session_rows()?;
    let now = util::now_ms();
    let exchanges = ["NSE", "BSE", "NFO", "BFO", "MCX", "CDS"];
    let mut out = vec![];
    for ex in exchanges {
        let mine = crate::wire::session_rows(&rows, ex);
        let all: Vec<&Row> = rows.iter().filter(|r| s(r.get("exchange")).eq_ignore_ascii_case(ex)).collect();
        if all.is_empty() {
            continue;
        }
        let holiday = all.iter().any(|r| s(r.get("isHoliday")).eq_ignore_ascii_case("YES"));
        let amo = crate::wire::is_amo_window(&rows, ex, now);
        let status = if holiday {
            "holiday"
        } else if mine.is_empty() {
            "unknown"
        } else if amo {
            "closed (AMO)"
        } else {
            "open"
        };
        let r0 = mine.first().copied().or(all.first().copied());
        let g = |k: &str| r0.map(|r| s(r.get(k))).unwrap_or_default();
        let set = |v: String| Some(v).filter(|x| !x.is_empty() && x != "00:00");
        // Open = the AMO row's bufferEndTime; close = marketCloseTime, else postClosingEnd (spec 02 §8).
        let open = set(g("bufferEndTime")).unwrap_or_else(|| if matches!(ex, "MCX" | "CDS") { "09:00".into() } else { "09:15".into() });
        let close = set(g("marketCloseTime")).or_else(|| set(g("postClosingEnd"))).unwrap_or_default();
        out.push(json!({"exchange": ex, "status": status, "open": open, "close": close, "amoStart": g("amoStartTime"), "amoEnd": g("amoEndTime"), "holiday": holiday}));
    }
    if app.g.json {
        app.out.json(&json!({"time": ist_datetime(now), "exchanges": out}));
        return Ok(());
    }
    let mut t = Table::new(vec![col("EXCHANGE").p(9), col("STATUS").p(9), col("MARKET").p(6), col("AMO WINDOW").p(5)]).empty("No session data.");
    for e in &out {
        let st = e["status"].as_str().unwrap_or("");
        t.push(vec![
            e["exchange"].as_str().unwrap_or("").into(),
            styled(
                st,
                Some(if st == "open" {
                    Style::Green
                } else if st == "holiday" {
                    Style::Red
                } else {
                    Style::Yellow
                }),
            ),
            format!("{} - {}", e["open"].as_str().unwrap_or(""), e["close"].as_str().unwrap_or("")).into(),
            format!("{} - {}", e["amoStart"].as_str().unwrap_or(""), e["amoEnd"].as_str().unwrap_or("")).into(),
        ]);
    }
    app.out.table(&t);
    app.out.hint(&format!("now {} IST", &ist_datetime(now)[11..16]));
    Ok(())
}

/* ---------------------------------------------------------------- watch / stream */

pub fn watch(app: &mut App, a: WatchArgs) -> Result<()> {
    let insts: Vec<Instrument> = a.symbols.iter().map(|s| app.resolve(s)).collect::<Result<_>>()?;
    let mut feed = open_feed(app)?;
    for i in &insts {
        feed.subscribe(i.exchange, i.token as u32, FeedMode::MarketData)?;
    }
    let names: HashMap<(u8, u32), &Instrument> = insts.iter().map(|i| ((i.exchange, i.token as u32), i)).collect();
    let mut last: HashMap<(u8, u32), Tick> = HashMap::new();
    let started = Instant::now();
    let mut drawn = Instant::now() - Duration::from_secs(1);
    let tty = app.out.stdout_tty && !app.g.json;
    loop {
        if a.duration.map(|d| started.elapsed() > Duration::from_secs(d)).unwrap_or(false) {
            feed.close();
            return Ok(());
        }
        if let Some(Frame::Tick(t)) = feed.next(Duration::from_millis(250)) {
            let key = (t.exchange, t.token);
            if (app.g.json || !tty)
                && let Some(i) = names.get(&key)
            {
                let mut v = serde_json::to_value(&t)?;
                v["symbol"] = json!(i.id());
                if app.g.json {
                    app.out.line(&v);
                } else {
                    app.out.print(&format!(
                        "{} {} {} {}",
                        ist_time(t.time.max(util::now_ms() - 1)),
                        i.id(),
                        t.ltp.map(m2).unwrap_or_default(),
                        pct(chg_pct(&t))
                    ));
                }
            }
            last.insert(key, t);
        }
        if tty && drawn.elapsed() >= Duration::from_millis(300) {
            drawn = Instant::now();
            let mut tb = Table::new(vec![
                col("SYMBOL").p(9),
                rcol("LTP").p(9),
                rcol("CHG").p(6),
                rcol("CHG%").p(8),
                rcol("VOLUME").p(5),
                rcol("BID").p(3),
                rcol("ASK").p(3),
                rcol("HIGH").p(4),
                rcol("LOW").p(4),
                rcol("TIME").p(2),
            ]);
            for i in &insts {
                match last.get(&(i.exchange, i.token as u32)) {
                    Some(t) => tb.push(vec![
                        i.id().into(),
                        t.ltp.map(|x| price(x, i.tick_size)).unwrap_or_default().into(),
                        signed_cell(t.change.unwrap_or(0.0), crate::out::signed_money(t.change.unwrap_or(0.0))),
                        signed_cell(t.change.unwrap_or(0.0), pct(chg_pct(t))),
                        t.volume.map(|v| compact(f64::from(v))).unwrap_or_default().into(),
                        t.bid.map(m2).unwrap_or_default().into(),
                        t.ask.map(m2).unwrap_or_default().into(),
                        t.high.map(m2).unwrap_or_default().into(),
                        t.low.map(m2).unwrap_or_default().into(),
                        ist_time(t.time).into(),
                    ]),
                    None => tb.push(vec![i.id().into(), styled("waiting", Some(Style::Dim))]),
                }
            }
            app.out.print(&format!("\x1b[H\x1b[2J{}\n{}", tb.render(app.out.width, app.out.color), app.out.c(Style::Dim, "Ctrl+C to stop")));
        }
    }
}

pub fn stream(app: &mut App, cmd: StreamCmd) -> Result<()> {
    match cmd {
        StreamCmd::Ticks { symbols, mode, duration } => {
            let mode = match mode.as_str() {
                "compact" | "ltp" => FeedMode::Compact,
                "full" | "marketdata" | "quote" => FeedMode::MarketData,
                "depth" | "snapquote" => FeedMode::SnapQuote,
                "greeks" | "greek" => FeedMode::Greek,
                m => return Err(Error::usage(format!("Unknown mode '{m}' (compact, full, depth, greeks)"))),
            };
            let insts: Vec<Instrument> = symbols.iter().map(|s| app.resolve(s)).collect::<Result<_>>()?;
            let mut feed = open_feed(app)?;
            for i in &insts {
                feed.subscribe(i.exchange, i.token as u32, mode)?;
            }
            let names: HashMap<(u8, u32), String> = insts.iter().map(|i| ((i.exchange, i.token as u32), i.id())).collect();
            let started = Instant::now();
            loop {
                if duration.map(|d| started.elapsed() > Duration::from_secs(d)).unwrap_or(false) {
                    feed.close();
                    return Ok(());
                }
                if let Some(Frame::Tick(t)) = feed.next(Duration::from_millis(500)) {
                    let mut v = serde_json::to_value(&t)?;
                    v["symbol"] = json!(names.get(&(t.exchange, t.token)).cloned().unwrap_or_default());
                    app.out.line(&v);
                }
            }
        }
        StreamCmd::Orders { duration } => {
            let mut feed = open_feed(app)?;
            feed.subscribe_user()?;
            app.out.info("Listening for order, trade and position updates (Ctrl+C to stop)");
            let started = Instant::now();
            loop {
                if duration.map(|d| started.elapsed() > Duration::from_secs(d)).unwrap_or(false) {
                    feed.close();
                    return Ok(());
                }
                if let Some(Frame::User(ch, v)) = feed.next(Duration::from_millis(500)) {
                    let data = if ch == "order" {
                        let (row, is_order) = crate::wire::parse_order_frame(&v);
                        if is_order { crate::cmd_account::order_json(&row) } else { Value::Object(row) }
                    } else {
                        v.get("tlOrderUpdatePacket")
                            .cloned()
                            .unwrap_or(v)
                            .as_object()
                            .map(|o| Value::Object(crate::wire::camelize_row(o)))
                            .unwrap_or(Value::Null)
                    };
                    app.out.line(&json!({"channel": ch, "time": util::now_ms(), "data": data}));
                }
            }
        }
    }
}

/* ---------------------------------------------------------------- watchlists */

pub struct Wl {
    pub id: String,
    pub name: String,
    pub stocks: Vec<(String, Instrument)>,
}

pub fn watchlists(app: &mut App) -> Result<Vec<Wl>> {
    let c = app.session()?;
    let d = app.api().get("v4/watchlist/details", Opts::default().q("clientId", &c))?;
    Ok(find_array(&d, &["data", "watchlists", "watchLists"], 3)
        .iter()
        .filter_map(|r| {
            let id = s(r.get("watchListId").or_else(|| r.get("id")));
            if id.is_empty() {
                return None;
            }
            let stocks = r
                .get("stocks")
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(|x| {
                            let row = x.as_object()?;
                            let i = normalize(row, None, false)?;
                            let mut sid = s(row.get("isinStockId"));
                            if sid.is_empty() {
                                sid = s(row.get("stockId"));
                            }
                            if sid.is_empty() {
                                sid = stock_id(&i);
                            }
                            Some((sid, i))
                        })
                        .collect()
                })
                .unwrap_or_default();
            Some(Wl { id, name: s(r.get("name").or_else(|| r.get("watchListName"))), stocks })
        })
        .collect())
}

/// `<EXCHANGE>-<isin>` when the instrument has an ISIN, else `<EXCHANGE>-<token>`.
pub fn stock_id(i: &Instrument) -> String {
    format!("{}-{}", exchange_name(i.exchange), i.isin.clone().unwrap_or_else(|| i.token.to_string()))
}

fn find_wl<'a>(lists: &'a [Wl], name: &str) -> Result<&'a Wl> {
    lists
        .iter()
        .find(|w| w.name.eq_ignore_ascii_case(name.trim()) || w.id == name)
        .ok_or_else(|| Error::hinted("NotFound", format!("No watchlist '{name}'"), "see `pf watchlist list`"))
}

fn valid_wl_name(n: &str) -> Result<String> {
    let t = n.trim();
    if t.is_empty() || t.chars().count() > 20 {
        return Err(Error::usage("Watchlist names are 1-20 characters"));
    }
    Ok(t.to_string())
}

fn plan(method: &'static str, path: &str, body: Value) -> Plan {
    Plan { method, path: path.into(), query: vec![], body: Some(body), kind: "watchlist".into(), warnings: vec![], slices: 1 }
}

fn write_wl(app: &mut App, summary: &str, p: Plan) -> Result<()> {
    if !app.confirm(summary, std::slice::from_ref(&p), None)? {
        return Ok(());
    }
    let r = app.send(&p)?;
    if app.g.json {
        app.out.json(&json!({"ok": true, "response": r}));
    } else {
        app.out.success(&format!("{summary}: done"));
    }
    Ok(())
}

pub fn watchlist(app: &mut App, cmd: WatchlistCmd) -> Result<()> {
    let c = app.session()?;
    match cmd {
        WatchlistCmd::List => {
            let lists = watchlists(app)?;
            if app.g.json {
                app.out.json(
                    &lists
                        .iter()
                        .map(|w| {
                            json!({"id": w.id, "name": w.name, "count": w.stocks.len(),
                    "symbols": w.stocks.iter().map(|(_, i)| i.id()).collect::<Vec<_>>()})
                        })
                        .collect::<Vec<_>>(),
                );
                return Ok(());
            }
            let mut t = Table::new(vec![col("NAME").p(9), rcol("ITEMS").p(8), col("ID").p(3)]).empty("No watchlists.");
            for w in &lists {
                t.push(vec![w.name.as_str().into(), w.stocks.len().to_string().into(), w.id.as_str().into()]);
            }
            app.out.table(&t);
        }
        WatchlistCmd::Show { name } => {
            let lists = watchlists(app)?;
            let w = find_wl(&lists, &name)?;
            let mut feed = open_feed(app)?;
            for (_, i) in &w.stocks {
                feed.subscribe(i.exchange, i.token as u32, FeedMode::Compact)?;
            }
            let keys: Vec<(u8, u32)> = w.stocks.iter().map(|(_, i)| (i.exchange, i.token as u32)).collect();
            let got = snapshot(&mut feed, &keys, &[FeedMode::Compact], Duration::from_secs(4));
            feed.close();
            let tick = |i: &Instrument| got.get(&(i.exchange, i.token as u32, "compact"));
            if app.g.json {
                app.out.json(&json!({"id": w.id, "name": w.name, "items": w.stocks.iter().map(|(sid, i)| json!({"symbol": i.id(), "stockId": sid,
                    "token": i.token, "ltp": tick(i).and_then(|t| t.ltp), "change": tick(i).and_then(|t| t.change)})).collect::<Vec<_>>()}));
                return Ok(());
            }
            let mut t = Table::new(vec![col("SYMBOL").p(9), col("NAME").p(3).max(28), rcol("LTP").p(9), rcol("CHG%").p(8)]).empty("Empty watchlist.");
            for (_, i) in &w.stocks {
                let tk = tick(i);
                t.push(vec![
                    i.id().into(),
                    i.label().into(),
                    tk.and_then(|t| t.ltp).map(|x| price(x, i.tick_size)).unwrap_or_default().into(),
                    tk.map(|t| signed_cell(t.change.unwrap_or(0.0), pct(chg_pct(t)))).unwrap_or_else(|| "".into()),
                ]);
            }
            app.out.table(&t);
        }
        WatchlistCmd::Create { name } => {
            let n = valid_wl_name(&name)?;
            write_wl(app, &format!("Create watchlist '{n}'"), plan("POST", "v4/watchlist/", json!({"clientId": c, "watchListName": n})))?;
        }
        WatchlistCmd::Rename { name, new_name } => {
            let lists = watchlists(app)?;
            let w = find_wl(&lists, &name)?;
            let n = valid_wl_name(&new_name)?;
            let p = plan("POST", "v4/watchlist/updateName", json!({"clientId": c, "watchLists": [{"newWatchListName": n, "watchListId": w.id}]}));
            write_wl(app, &format!("Rename watchlist '{}' to '{n}'", w.name), p)?;
        }
        WatchlistCmd::Delete { name } => {
            let lists = watchlists(app)?;
            let w = find_wl(&lists, &name)?;
            let p = plan("DELETE", "v4/watchlist/", json!({"clientId": c, "watchListIds": [w.id]}));
            write_wl(app, &format!("Delete watchlist '{}' ({} items)", w.name, w.stocks.len()), p)?;
        }
        WatchlistCmd::Add { name, symbols } => {
            let lists = watchlists(app)?;
            let w = find_wl(&lists, &name)?;
            let (wid, wname) = (w.id.clone(), w.name.clone());
            let mut plans = vec![];
            let mut names = vec![];
            for sym in &symbols {
                let i = app.resolve(sym)?;
                names.push(i.id());
                plans.push(plan(
                    "POST",
                    "v4/watchlist/addStock",
                    json!({"clientId": c, "stock": {"exchange": exchange_name(i.exchange), "isin": i.isin.clone().unwrap_or_default(), "token": i.token.to_string()}, "watchLists": [wid]}),
                ));
            }
            if !app.confirm(&format!("Add {} to '{wname}'", names.join(", ")), &plans, None)? {
                return Ok(());
            }
            for p in &plans {
                app.send(p)?;
            }
            if app.g.json {
                app.out.json(&json!({"ok": true, "added": names}));
            } else {
                app.out.success(&format!("Added {} to '{wname}'", names.join(", ")));
            }
        }
        WatchlistCmd::Remove { name, symbols } => {
            let lists = watchlists(app)?;
            let w = find_wl(&lists, &name)?;
            let mut ids = vec![];
            for sym in &symbols {
                let up = sym.to_ascii_uppercase();
                let hit = w.stocks.iter().find(|(_, i)| {
                    i.id().eq_ignore_ascii_case(&up)
                        || i.trading_symbol.eq_ignore_ascii_case(&up)
                        || i.trading_symbol.to_ascii_uppercase().trim_end_matches("-EQ") == up
                });
                match hit {
                    Some((sid, _)) => ids.push(sid.clone()),
                    None => return Err(Error::not_found(format!("{sym} is not in '{}'", w.name))),
                }
            }
            let p = plan("DELETE", "v4/watchlist/stock", json!({"clientId": c, "stockIds": ids, "watchListIds": [w.id]}));
            write_wl(app, &format!("Remove {} from '{}'", symbols.join(", "), w.name), p)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn candle_parsing() {
        let d = json!({"data": {"candles": [[1767000000, 1, 2, 0.5, 1.5, 100], [1766900000, 1, 1, 1, 1, 1], [1767000000, 9, 9, 9, 9, 9]]}});
        let c = parse_candles(&d);
        assert_eq!(c.len(), 2);
        assert_eq!(c[0].time, 1_766_900_000_000);
        assert_eq!(candle_time(Some(&json!("2026-12-29 09:15:00"))), util::parse_time("2026-12-29 09:15", 0));
        assert_eq!(candle_time(Some(&json!("2026-12-29T03:45:00Z"))), util::parse_time("2026-12-29 09:15", 0));
    }

    #[test]
    fn weekly_aggregation() {
        let day = |d: &str, o: f64, c: f64| Candle { time: util::parse_time(d, 0).unwrap(), open: o, high: c.max(o), low: c.min(o), close: c, volume: 1.0 };
        // Mon 28 Dec .. Wed 30 Dec 2026, then Mon 4 Jan 2027
        let w = aggregate(&[day("2026-12-28", 10.0, 11.0), day("2026-12-30", 11.0, 9.0), day("2027-01-04", 9.0, 12.0)], 'w');
        assert_eq!(w.len(), 2);
        assert_eq!((w[0].open, w[0].close, w[0].high, w[0].low, w[0].volume), (10.0, 9.0, 11.0, 9.0, 2.0));
        let m = aggregate(&[day("2026-12-28", 10.0, 11.0), day("2027-01-04", 9.0, 12.0)], 'm');
        assert_eq!(m.len(), 2);
        assert_eq!(ist_date(m[1].time), "2027-01-01");
    }

    #[test]
    fn chain_parsing_and_atm() {
        let d = json!([{"expiryDate": "02SEP25", "strikes": [
            {"strikePrice": 24900, "callOption": {"token": 2, "exchange": "NFO", "tradingSymbol": "NIFTY25SEP24900CE", "closePrice": 80}, "putOption": {"token": 3, "tradingSymbol": "NIFTY25SEP24900PE"}},
            {"strikePrice": 24800, "callOption": {"token": 1, "exchange": "NFO", "tradingSymbol": "NIFTY25SEP24800CE", "closePrice": 120}}
        ]}]);
        let e = parse_chain(&d, instruments::NFO);
        assert_eq!(e.len(), 1);
        assert_eq!(e[0].date, "2025-09-02");
        assert_eq!(e[0].strikes[0].strike, 24800.0);
        assert_eq!(e[0].strikes[1].put.as_ref().unwrap().inst.option_type.as_deref(), Some("PE"));
        assert_eq!(atm_index(&e[0].strikes, 24850.0), 0);
        assert_eq!(atm_index(&e[0].strikes, 24950.0), 1);
    }
}
