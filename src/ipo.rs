//! IPO reads: the issue list (open, upcoming, closed, listed) and my applications. Read-only: this module never
//! applies for, modifies or cancels a bid.
//!
//! Endpoints (all need the session token):
//! - `GET  v1/tradeipo/getAllIpo`      -> `{ openIpo, upcomingIpo, closedIpo }` with the full issue record each.
//! - `POST v1/tradeipo/fetchIpoOrder`  body `{clientId}` -> `{ data: [application] }`, one row per application.

use crate::app::App;
use crate::error::Result;
use crate::http::Opts;
use crate::util::{self, Row, num, s};
use serde_json::{Value, json};

#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub enum Status {
    Open,
    Upcoming,
    /// Bidding is over, not listed yet.
    Closed,
    Listed,
}

impl Status {
    pub fn label(self) -> &'static str {
        match self {
            Status::Open => "open",
            Status::Upcoming => "upcoming",
            Status::Closed => "closed",
            Status::Listed => "listed",
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct Ipo {
    pub symbol: String,
    pub name: String,
    pub isin: String,
    pub sme: bool,
    pub status: Option<Status>,
    pub lot: u64,
    pub min_qty: u64,
    pub min_price: f64,
    pub max_price: f64,
    pub cut_off: f64,
    pub issue_size: f64,
    pub face_value: f64,
    pub registrar: String,
    /// Dates as the API sends them (`DD-MM-YYYY`), empty when unknown.
    pub bid_start: String,
    pub bid_end: String,
    pub daily_start: String,
    pub daily_end: String,
    pub allotment: String,
    pub refund: String,
    pub demat: String,
    pub listing: String,
    /// Times subscribed overall (0 when not reported).
    pub subscription: f64,
    pub nse_listing_price: f64,
    pub bse_listing_price: f64,
    pub nse: bool,
    pub bse: bool,
    pub applied: bool,
    /// Retail (individual) application limits in rupees.
    pub retail_min: f64,
    pub retail_max: f64,
    pub prospectus: Option<String>,
}

impl Ipo {
    /// Smallest application in rupees: minimum quantity at the upper band.
    pub fn min_amount(&self) -> f64 {
        self.min_qty.max(self.lot) as f64 * self.max_price
    }
    pub fn kind(&self) -> &'static str {
        if self.sme { "SME" } else { "Mainboard" }
    }
}

#[derive(Clone, Debug, Default)]
pub struct Application {
    pub symbol: String,
    pub reference: String,
    /// `DD-MM-YYYY HH:MM:SS` as sent.
    pub time: String,
    pub qty: u64,
    pub price: f64,
    pub amount: f64,
    pub cut_off: bool,
    pub category: String,
    pub depository: String,
    /// Raw fields; `status_text` folds them into one word.
    pub status: String,
    pub mode: String,
    pub reason: String,
    pub allot_status: String,
    pub allot_qty: u64,
    pub allot_price: f64,
    pub amo: bool,
}

impl Application {
    /// One short status: the allotment outcome when there is one, else how the application stands.
    pub fn status_text(&self) -> String {
        for v in [&self.allot_status, &self.mode, &self.status] {
            let v = v.trim();
            if !v.is_empty() {
                return v.to_ascii_lowercase();
            }
        }
        "unknown".into()
    }
}

#[derive(Clone, Debug, Default)]
pub struct IpoData {
    pub ipos: Vec<Ipo>,
    pub apps: Vec<Application>,
    /// Why the applications could not be read (the list may still be fine).
    pub apps_err: Option<String>,
}

/* ------------------------------------------------------------------ dates */

/// `DD-MM-YYYY` (or with a time after a space) to days since 1970-01-01.
pub fn day_number(d: &str) -> Option<i64> {
    let d = d.split([' ', 'T']).next()?;
    let mut it = d.split('-');
    let (a, b, c) = (it.next()?, it.next()?, it.next()?);
    let (dd, mm, yyyy) = (a.parse::<u32>().ok()?, b.parse::<u32>().ok()?, c.parse::<i64>().ok()?);
    if !(1..=12).contains(&mm) || !(1..=31).contains(&dd) || yyyy < 1990 {
        return None;
    }
    Some(util::days_from_civil(yyyy, mm, dd))
}

/// Today in IST as a day number.
pub fn today() -> i64 {
    (util::now_ms() + 19_800_000).div_euclid(86_400_000)
}

const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];

fn parts(d: &str) -> Option<(u32, usize, i64)> {
    day_number(d)?;
    let mut it = d.split([' ', 'T']).next()?.split('-');
    let dd = it.next()?.parse().ok()?;
    let mm = it.next()?.parse::<usize>().ok()?;
    let yy = it.next()?.parse().ok()?;
    Some((dd, mm, yy))
}

/// "28 Dec 2026"; empty when unknown.
pub fn date_long(d: &str) -> String {
    parts(d).map(|(dd, mm, yy)| format!("{dd} {} {yy}", MONTHS[mm - 1])).unwrap_or_default()
}

/// "28 Dec" (month and day).
pub fn date_short(d: &str) -> String {
    parts(d).map(|(dd, mm, _)| format!("{dd} {}", MONTHS[mm - 1])).unwrap_or_default()
}

/// Bidding window as "28-30 Dec", "30 Dec-2 Jan", or "TBA".
pub fn window(start: &str, end: &str) -> String {
    match (parts(start), parts(end)) {
        (Some((d1, m1, y1)), Some((d2, m2, y2))) if m1 == m2 && y1 == y2 && d1 != d2 => format!("{d1}-{d2} {}", MONTHS[m2 - 1]),
        (Some((d1, m1, _)), Some((d2, m2, _))) if d1 == d2 && m1 == m2 => format!("{d1} {}", MONTHS[m1 - 1]),
        (Some((d1, m1, _)), Some((d2, m2, _))) => format!("{d1} {}-{d2} {}", MONTHS[m1 - 1], MONTHS[m2 - 1]),
        (Some((d1, m1, _)), None) => format!("{d1} {}", MONTHS[m1 - 1]),
        _ => "TBA".into(),
    }
}

/* ------------------------------------------------------------------ parsing */

fn clean(v: Option<&Value>) -> String {
    let t = s(v);
    let t = t.trim();
    if t.eq_ignore_ascii_case("n/a") || t == "<nil>" { String::new() } else { t.to_string() }
}

fn ipo_of(r: &Row, status: Status, today: i64) -> Ipo {
    let listing = clean(r.get("listingDate"));
    let status = match status {
        Status::Closed if day_number(&listing).is_some_and(|d| d <= today) => Status::Listed,
        st => st,
    };
    let retail = r
        .get("subCategorySettings")
        .and_then(Value::as_array)
        .and_then(|a| a.iter().find(|c| s(c.get("caCode")) == "INDIV").or_else(|| a.first()))
        .cloned()
        .unwrap_or(Value::Null);
    let prospectus = clean(r.get("prospectusFileUrl")).to_string();
    Ipo {
        symbol: s(r.get("symbol")),
        name: s(r.get("name")),
        isin: s(r.get("isin")),
        sme: s(r.get("subType")).eq_ignore_ascii_case("SME"),
        status: Some(status),
        lot: num(r.get("lotSize")) as u64,
        min_qty: num(r.get("minBidQuantity")) as u64,
        min_price: num(r.get("minPrice")),
        max_price: num(r.get("maxPrice")),
        cut_off: num(r.get("cutOffPrice")),
        issue_size: num(r.get("issueSize")),
        face_value: num(r.get("faceValue")),
        registrar: clean(r.get("registrar")),
        bid_start: clean(r.get("biddingStartDate")),
        bid_end: clean(r.get("biddingEndDate")),
        daily_start: clean(r.get("dailyStartTime")),
        daily_end: clean(r.get("dailyEndTime")),
        allotment: clean(r.get("allotmentDate")),
        refund: clean(r.get("refundDate")),
        demat: clean(r.get("dematTransferDate")),
        listing,
        subscription: num(r.get("totalSubscriptionRate")),
        nse_listing_price: num(r.get("nseListingPrice")),
        bse_listing_price: num(r.get("bseListingPrice")),
        nse: r.get("nseExchangeListed").and_then(Value::as_bool).unwrap_or(false),
        bse: r.get("bseExchangeListed").and_then(Value::as_bool).unwrap_or(false),
        applied: r.get("isApplied").and_then(Value::as_bool).unwrap_or(false),
        retail_min: num(retail.get("minValue")),
        retail_max: num(retail.get("maxValue")),
        prospectus: (prospectus.starts_with("https://") || prospectus.starts_with("http://")).then_some(prospectus),
    }
}

fn rows(v: &Value, key: &str) -> Vec<Row> {
    util::list_of(v, Some(key))
}

/// Sort order inside the list: open (closing soonest first), upcoming (opening soonest first), closed and listed
/// (latest listing first).
fn rank(a: &Ipo) -> (u8, i64) {
    let st = a.status.unwrap_or(Status::Closed);
    match st {
        Status::Open => (0, day_number(&a.bid_end).unwrap_or(i64::MAX)),
        Status::Upcoming => (1, day_number(&a.bid_start).unwrap_or(i64::MAX)),
        Status::Closed => (2, -day_number(&a.listing).unwrap_or(0)),
        Status::Listed => (3, -day_number(&a.listing).unwrap_or(0)),
    }
}

/// `all` is the data of `getAllIpo`, `orders` the data of `fetchIpoOrder`.
pub fn parse(all: &Value, orders: &Value, today: i64) -> IpoData {
    let mut ipos: Vec<Ipo> = vec![];
    for (key, st) in [("openIpo", Status::Open), ("upcomingIpo", Status::Upcoming), ("closedIpo", Status::Closed)] {
        ipos.extend(rows(all, key).iter().map(|r| ipo_of(r, st, today)));
    }
    ipos.sort_by_key(rank);
    let mut apps: Vec<Application> = util::list_of(orders, None).iter().map(application_of).collect();
    apps.sort_by_key(|a| std::cmp::Reverse((day_number(&a.time).unwrap_or(0), a.time.get(11..).unwrap_or_default().to_string())));
    IpoData { ipos, apps, apps_err: None }
}

fn application_of(r: &Row) -> Application {
    let bid = r.get("bids").and_then(Value::as_array).and_then(|a| a.first()).cloned().unwrap_or(Value::Null);
    Application {
        symbol: s(r.get("symbol")),
        reference: s(r.get("applicationNumber")),
        time: s(r.get("timestamp")),
        qty: num(bid.get("quantity")) as u64,
        price: num(bid.get("price")),
        amount: num(bid.get("amount")),
        cut_off: bid.get("atCutOff").and_then(Value::as_bool).unwrap_or(false),
        category: clean(r.get("categoryDisplayName")),
        depository: clean(r.get("depository")),
        status: s(r.get("status")),
        mode: s(r.get("mode")),
        reason: clean(r.get("reason")),
        allot_status: clean(r.get("allotmentStatus")),
        allot_qty: num(r.get("allotmentQuantity")) as u64,
        allot_price: num(r.get("allotmentPrice")),
        amo: r.get("isAmoOrder").and_then(Value::as_bool).unwrap_or(false),
    }
}

/* ------------------------------------------------------------------ fetching */

/// Two plain reads. A failure of the applications call keeps the list and is reported in `apps_err`.
pub fn fetch(app: &mut App) -> Result<IpoData> {
    let client = app.session()?;
    let all = app.api().get("v1/tradeipo/getAllIpo", Opts::default())?;
    let orders = app.api().post("v1/tradeipo/fetchIpoOrder", &json!({ "clientId": client }));
    let (orders, err) = match orders {
        Ok(v) => (v, None),
        Err(e) => (Value::Null, Some(e.to_string())),
    };
    let mut d = parse(&all, &orders, today());
    d.apps_err = err;
    Ok(d)
}

/* ------------------------------------------------------------------ JSON for `pf ipo --json` */

pub fn ipo_json(i: &Ipo) -> Value {
    json!({
        "symbol": i.symbol, "name": i.name, "isin": i.isin, "type": i.kind(),
        "status": i.status.map(Status::label),
        "bidStart": i.bid_start, "bidEnd": i.bid_end, "allotment": i.allotment, "listing": i.listing,
        "minPrice": i.min_price, "maxPrice": i.max_price, "lot": i.lot, "minQty": i.min_qty.max(i.lot),
        "minAmount": i.min_amount(), "issueSize": i.issue_size, "subscription": i.subscription,
        "listingPrice": i.nse_listing_price.max(i.bse_listing_price), "applied": i.applied,
    })
}

pub fn app_json(a: &Application) -> Value {
    json!({
        "symbol": a.symbol, "time": a.time, "qty": a.qty, "price": a.price, "amount": a.amount, "cutOff": a.cut_off,
        "status": a.status_text(), "allotmentQty": a.allot_qty, "allotmentPrice": a.allot_price,
    })
}

/* ------------------------------------------------------------------ pf ipo */

fn status_of(s: crate::cli::IpoStatus) -> Status {
    match s {
        crate::cli::IpoStatus::Open => Status::Open,
        crate::cli::IpoStatus::Upcoming => Status::Upcoming,
        crate::cli::IpoStatus::Closed => Status::Closed,
        crate::cli::IpoStatus::Listed => Status::Listed,
    }
}

/// `pf ipo [--status open|upcoming|closed|listed] [--apps]`.
pub fn command(app: &mut App, a: crate::cli::IpoArgs) -> Result<()> {
    use crate::out::{Style, col, rcol, styled};
    let mut d = fetch(app)?;
    if a.apps {
        if let Some(e) = &d.apps_err {
            return Err(crate::error::Error::other("ApiError", format!("Could not read applications: {e}")));
        }
        if app.g.json {
            app.out.json(&d.apps.iter().map(app_json).collect::<Vec<_>>());
            return Ok(());
        }
        let mut t = crate::out::Table::new(vec![
            col("SYMBOL").p(9),
            col("APPLIED").p(5),
            rcol("QTY").p(6),
            rcol("PRICE").p(6),
            rcol("AMOUNT").p(7),
            col("STATUS").p(9),
        ])
        .empty("No IPO applications.");
        for x in &d.apps {
            let price = if x.cut_off { format!("{} CO", crate::out::money(x.price, 0)) } else { crate::out::money(x.price, 0) };
            t.push(vec![
                x.symbol.clone().into(),
                date_long(&x.time).into(),
                x.qty.to_string().into(),
                price.into(),
                crate::out::money(x.amount, 0).into(),
                x.status_text().into(),
            ]);
        }
        app.out.table(&t);
        return Ok(());
    }
    if let Some(s) = a.status {
        let want = status_of(s);
        d.ipos.retain(|i| i.status == Some(want));
    }
    if app.g.json {
        app.out.json(&d.ipos.iter().map(ipo_json).collect::<Vec<_>>());
        return Ok(());
    }
    let mut t = crate::out::Table::new(vec![
        col("SYMBOL").p(9),
        col("NAME").p(7).max(34),
        col("DATES").p(6),
        rcol("PRICE").p(8),
        rcol("MIN AMT").p(5),
        rcol("LOT").p(3),
        rcol("SUBS").p(2),
        col("LISTING").p(1),
        col("STATUS").p(9),
    ])
    .empty("No IPOs.");
    for i in &d.ipos {
        let price = if i.max_price <= 0.0 {
            String::new()
        } else if i.min_price > 0.0 && (i.min_price - i.max_price).abs() > f64::EPSILON {
            format!("{}-{}", crate::out::money(i.min_price, 0), crate::out::money(i.max_price, 0))
        } else {
            crate::out::money(i.max_price, 0)
        };
        let st = match i.status {
            Some(Status::Open) => Some(Style::Green),
            Some(Status::Upcoming) => Some(Style::Cyan),
            Some(Status::Closed) => Some(Style::Yellow),
            _ => Some(Style::Dim),
        };
        t.push(vec![
            (if i.sme { format!("{} SME", i.symbol) } else { i.symbol.clone() }).into(),
            i.name.clone().into(),
            window(&i.bid_start, &i.bid_end).into(),
            price.into(),
            (if i.max_price > 0.0 { crate::out::money(i.min_amount(), 0) } else { String::new() }).into(),
            (if i.lot > 0 { i.lot.to_string() } else { String::new() }).into(),
            (if i.subscription > 0.0 { format!("{:.2}x", i.subscription) } else { String::new() }).into(),
            date_short(&i.listing).into(),
            styled(i.status.map(Status::label).unwrap_or(""), st),
        ]);
    }
    app.out.table(&t);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = include_str!("ipo_sample.json");

    fn sample() -> IpoData {
        let v: Value = serde_json::from_str(SAMPLE).expect("sample");
        // 2026-12-29
        parse(&v["ipos"], &v["orders"], util::days_from_civil(2026, 12, 29))
    }

    #[test]
    fn parses_the_captured_list() {
        let d = sample();
        let order: Vec<(&str, Status)> = d.ipos.iter().map(|i| (i.symbol.as_str(), i.status.unwrap())).collect();
        assert_eq!(order.first(), Some(&("CONCEPTIA", Status::Open)), "{order:?}");
        let pos = |st| order.iter().position(|o| o.1 == st);
        assert!(
            pos(Status::Open) < pos(Status::Upcoming) && pos(Status::Upcoming) < pos(Status::Closed) && pos(Status::Closed) < pos(Status::Listed),
            "{order:?}"
        );
        let c = d.ipos.iter().find(|i| i.symbol == "CONCEPTIA").expect("conceptia");
        assert!(c.sme);
        assert_eq!((c.lot, c.min_qty, c.min_price, c.max_price), (1600, 3200, 77.0, 81.0));
        assert_eq!(c.min_amount(), 259_200.0);
        assert_eq!(window(&c.bid_start, &c.bid_end), "28-30 Dec");
        assert_eq!(c.retail_min, 246_400.0);
        assert!(c.prospectus.is_none(), "N/A is not a URL");
        let o = d.ipos.iter().find(|i| i.symbol == "OSWALCABLE").expect("oswal");
        assert!(!o.sme && o.min_amount() == 14_946.0, "{}", o.min_amount());
        let u = d.ipos.iter().find(|i| i.status == Some(Status::Upcoming)).expect("upcoming");
        assert_eq!(window(&u.bid_start, &u.bid_end), "TBA");
        let listed = d.ipos.iter().find(|i| i.status == Some(Status::Listed)).expect("listed");
        assert!(listed.nse_listing_price > 0.0 || listed.listing.len() == 10);
        // Listed rows: latest listing first.
        let days: Vec<i64> = d.ipos.iter().filter(|i| i.status == Some(Status::Listed)).filter_map(|i| day_number(&i.listing)).collect();
        assert!(days.windows(2).all(|w| w[0] >= w[1]), "{days:?}");
    }

    #[test]
    fn closed_before_listing_is_not_listed() {
        let v: Value = serde_json::from_str(SAMPLE).expect("sample");
        let d = parse(&v["ipos"], &v["orders"], util::days_from_civil(2026, 12, 20));
        assert!(d.ipos.iter().any(|i| i.status == Some(Status::Closed)));
    }

    #[test]
    fn parses_applications() {
        let d = sample();
        assert_eq!(d.apps.len(), 1);
        let a = &d.apps[0];
        assert_eq!((a.symbol.as_str(), a.qty, a.price, a.amount), ("SAMPLEAPP", 87, 171.0, 14_877.0));
        assert!(a.cut_off && a.amo);
        assert_eq!(a.status_text(), "amo placed");
    }

    #[test]
    fn dates() {
        assert_eq!(window("30-12-2026", "02-01-2027"), "30 Dec-2 Jan");
        assert_eq!(window("28-12-2026", "28-12-2026"), "28 Dec");
        assert_eq!(window("", ""), "TBA");
        assert_eq!(date_long("04-01-2027"), "4 Jan 2027");
        assert_eq!(day_number("30-04-2026 07:00:17"), day_number("30-04-2026"));
        assert_eq!(day_number("N/A"), None);
    }

    #[test]
    fn empty_input_is_fine() {
        let d = parse(&Value::Null, &Value::Null, 0);
        assert!(d.ipos.is_empty() && d.apps.is_empty());
    }
}
