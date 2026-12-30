//! Shared command context: config + profile, the HTTP client, session loading, the write gate (confirm / dry-run /
//! read-only), instrument resolution and prompts.

use crate::cli::GlobalArgs;
use crate::config::{self, Config, DEFAULT_API_BASE, DEFAULT_FEED_HOST, DEFAULT_QR_URL};
use crate::error::{Error, Result};
use crate::http::{Api, Opts};
use crate::instruments::{self, Instrument, index_alias, parse_symbol};
use crate::out::{Out, Style};
use crate::planner::Plan;
use crate::util::{Row, find_array, num, s};
use serde_json::{Value, json};
use std::cell::OnceCell;
use std::io::{BufRead, IsTerminal, Write};
use std::time::Duration;

pub struct App {
    pub out: Out,
    pub g: GlobalArgs,
    pub cfg: Config,
    /// Active profile name.
    pub profile: String,
    api: OnceCell<Api>,
    /// Client id of the loaded session.
    client: OnceCell<String>,
}

fn env(name: &str) -> Option<String> {
    std::env::var(name).ok().map(|v| v.trim().to_string()).filter(|v| !v.is_empty())
}

impl App {
    pub fn new(g: GlobalArgs) -> Result<App> {
        let out = Out::detect(g.json, g.no_color, g.quiet);
        let cfg = Config::load()?;
        let profile = g.profile.clone().unwrap_or_else(|| cfg.current.clone());
        if !config::valid_profile_name(&profile) {
            return Err(Error::usage("Profile names use letters, digits, '-', '_' or '.' (max 32)"));
        }
        Ok(App { out, g, cfg, profile, api: OnceCell::new(), client: OnceCell::new() })
    }

    pub fn api_base(&self) -> String {
        env("POCKETFUL_API_BASE").or_else(|| self.cfg.settings.api_base.clone()).unwrap_or_else(|| DEFAULT_API_BASE.into())
    }
    pub fn feed_host(&self) -> String {
        env("POCKETFUL_FEED_HOST").or_else(|| self.cfg.settings.feed_host.clone()).unwrap_or_else(|| DEFAULT_FEED_HOST.into())
    }
    pub fn qr_url(&self) -> String {
        env("POCKETFUL_QR_URL").or_else(|| self.cfg.settings.qr_url.clone()).unwrap_or_else(|| DEFAULT_QR_URL.into())
    }

    /// Device id of the profile (created and saved on first use).
    fn device_id(&mut self) -> String {
        let name = self.profile.clone();
        let fresh = self.cfg.profiles.get(&name).map(|p| p.device_id.is_empty()).unwrap_or(true);
        let id = self.cfg.profile_mut(&name).device_id.clone();
        if fresh {
            let _ = self.cfg.save();
        }
        id
    }

    pub fn api(&mut self) -> &Api {
        if self.api.get().is_none() {
            let base = self.api_base();
            let dev = self.device_id();
            let api = Api::new(&base, &dev, Duration::from_secs(self.g.timeout.max(1)), self.g.debug);
            api.send_device.set(!self.cfg.profiles.get(&self.profile).map(|p| p.no_device_id).unwrap_or(false));
            let _ = self.api.set(api);
        }
        self.api.get().expect("api")
    }

    /// Load the session (env POCKETFUL_TOKEN + POCKETFUL_CLIENT_ID win over the profile). Returns the client id.
    pub fn session(&mut self) -> Result<String> {
        if let Some(c) = self.client.get() {
            return Ok(c.clone());
        }
        let (token, client) = match (env("POCKETFUL_TOKEN"), env("POCKETFUL_CLIENT_ID")) {
            (Some(t), Some(c)) => (t, c.to_ascii_uppercase()),
            (Some(_), None) => return Err(Error::usage("POCKETFUL_TOKEN needs POCKETFUL_CLIENT_ID")),
            _ => {
                let p = self.cfg.profiles.get(&self.profile).cloned().unwrap_or_default();
                let token = config::read_token(&self.profile, &p);
                match (token, p.client_id.clone()) {
                    (Some(t), Some(c)) if !p.expired => (t, c),
                    (Some(_), Some(_)) => return Err(Error::Session { expired: true, profile: self.profile.clone() }),
                    _ => return Err(Error::Session { expired: false, profile: self.profile.clone() }),
                }
            }
        };
        let t = token.trim();
        let t = t.strip_prefix("Bearer ").unwrap_or(t).to_string();
        self.api().set_session(Some(t), Some(client.clone()));
        let _ = self.client.set(client.clone());
        Ok(client)
    }

    pub fn token(&self) -> Option<String> {
        self.api.get().and_then(|a| a.token.borrow().clone())
    }

    /// After a command: remember a server-side token rejection on the profile.
    pub fn finish(&mut self) {
        if self.api.get().map(|a| a.expired.get()).unwrap_or(false) && env("POCKETFUL_TOKEN").is_none() {
            let name = self.profile.clone();
            if let Some(p) = self.cfg.profiles.get_mut(&name) {
                p.expired = true;
                let _ = self.cfg.save();
            }
        }
    }

    pub fn read_only(&self) -> bool {
        env("POCKETFUL_READONLY").map(|v| v != "0" && !v.eq_ignore_ascii_case("false")).unwrap_or(false)
            || self.cfg.profiles.get(&self.profile).map(|p| p.read_only).unwrap_or(false)
    }

    /* ------------------------------------------------------------ writes */

    /// Gate every write. Prints the plan; returns Ok(true) when the caller should send it.
    /// `value` = order value in rupees (for the confirmAbove guard).
    pub fn confirm(&mut self, summary: &str, plans: &[Plan], value: Option<f64>) -> Result<bool> {
        if self.read_only() && !self.g.dry_run {
            return Err(Error::hinted(
                "ReadOnly",
                format!("Profile '{}' is read-only: nothing was sent", self.profile),
                format!("pf profile set {} --read-only false", self.profile),
            ));
        }
        for p in plans {
            for w in &p.warnings {
                self.out.warn(w);
            }
        }
        if self.g.dry_run {
            if self.g.json {
                self.out.json(&json!({"ok": true, "dryRun": true, "requests": plans.iter().map(|p| self.request_view(p)).collect::<Vec<_>>()}));
            } else {
                self.out.print(&format!("{}  {}", self.out.c(Style::Bold, "DRY RUN"), self.out.c(Style::Dim, "nothing was sent")));
                self.out.print(&self.out.c(Style::Bold, summary));
                for p in plans {
                    self.out.print("");
                    self.out.print(&self.dry_run_text(p));
                }
            }
            return Ok(false);
        }
        let tty = std::io::stdin().is_terminal() && std::io::stderr().is_terminal();
        let above = match (value, self.cfg.settings.confirm_above) {
            (Some(v), Some(limit)) if limit > 0.0 && v > limit => Some(limit),
            _ => None,
        };
        if self.g.yes && above.is_none() {
            return Ok(true);
        }
        if !tty {
            if let Some(limit) = above {
                return Err(Error::hinted(
                    "ConfirmationRequired",
                    format!("Not sent: order value is above the confirm-above limit (Rs {})", crate::out::money(limit, 0)),
                    "confirm on a terminal, or raise it: pf config set confirm-above <rupees>",
                ));
            }
            return Err(Error::hinted("ConfirmationRequired", format!("Not sent: {summary}"), "pass --yes to send, or --dry-run to see the request"));
        }
        if let Some(limit) = above {
            self.out.warn(&format!("order value is above your confirm-above limit (Rs {})", crate::out::money(limit, 0)));
        }
        if prompt_yes_no(&format!("{summary}. Send?"))? { Ok(true) } else { Err(Error::Cancelled) }
    }

    /// Compact human view of one request: "METHOD path" plus the meaningful body fields, aligned.
    fn dry_run_text(&self, p: &Plan) -> String {
        let mut lines = vec![format!("{} {}", self.out.c(Style::Cyan, p.method), p.path)];
        let mut fields: Vec<(String, String)> = p.query.iter().filter(|(k, _)| k != "token").map(|(k, v)| (k.clone(), v.clone())).collect();
        if let Some(b) = &p.body {
            flatten_body("", b, &mut fields);
        }
        let w = fields.iter().map(|(k, _)| k.chars().count()).max().unwrap_or(0);
        for (k, v) in fields {
            lines.push(format!("  {}  {v}", self.out.c(Style::Dim, &format!("{k:<w$}"))));
        }
        lines.join(
            "
",
        )
    }

    fn request_view(&self, p: &Plan) -> Value {
        let mut url = crate::http::join_url(&self.api_base(), &p.path, &p.query);
        if let Some(i) = url.find("token=") {
            url.truncate(i + 6);
            url.push_str("<redacted>");
        }
        let mut v = json!({"method": p.method, "url": url});
        if let Some(b) = &p.body {
            v["body"] = b.clone();
        }
        v
    }

    /// Send a planned request. Failures that may still have been applied are flagged as unknown outcomes.
    pub fn send(&mut self, p: &Plan) -> Result<Value> {
        let opts = Opts { query: p.query.clone(), ..Default::default() };
        let r = self.api().send(p.method, &p.path, p.body.as_ref(), &opts);
        match r {
            Err(e) if e.outcome_unknown() => {
                Err(Error::hinted("OutcomeUnknown", format!("{e}: the request may or may not have been applied"), "check `pf orders` before retrying"))
            }
            r => r,
        }
    }

    /* ------------------------------------------------------------ instruments */

    pub fn scrip_info(&mut self, ex: u8, token: u64, is_index: bool) -> Result<Instrument> {
        self.session()?;
        let body = json!({"exchange": instruments::exchange_name(ex), "info": "scrip", "token": token.to_string()});
        let data = self.api().post("v1/contractdetails/scripInfo", &body)?;
        let raw = match &data {
            Value::Array(a) => a.first().cloned().unwrap_or(Value::Null),
            Value::Object(o) if o.get("data").map(Value::is_object).unwrap_or(false) => o["data"].clone(),
            v => v.clone(),
        };
        let mut row: Row = raw.as_object().cloned().unwrap_or_default();
        row.entry("exchange").or_insert(json!(ex));
        row.entry("token").or_insert(json!(token));
        let mut inst = instruments::normalize(&row, Some(ex), is_index)
            .ok_or_else(|| Error::not_found(format!("Unknown instrument {}:{token}", instruments::exchange_name(ex))))?;
        inst.exchange = ex;
        inst.token = token;
        Ok(inst)
    }

    pub fn search(&mut self, text: &str, exchanges: &str) -> Result<Vec<Instrument>> {
        self.search_class(text, exchanges, None)
    }

    /// searchScrip; `asset_class` = INDEX | STOCK | FUT | CE | PE | ETF | BOND | MF (indices only come back with INDEX).
    pub fn search_class(&mut self, text: &str, exchanges: &str, asset_class: Option<&str>) -> Result<Vec<Instrument>> {
        let key = crate::cache::search_key(text, exchanges, asset_class);
        let path = crate::cache::default_path();
        let now = crate::util::now_ms();
        let use_cache = crate::cache::enabled();
        if use_cache && let Some(rows) = crate::cache::get_search(&path, now, &key) {
            return Ok(rows);
        }
        let rows = self.search_uncached(text, exchanges, asset_class)?;
        if use_cache && !rows.is_empty() {
            crate::cache::put_search(&path, now, &key, &rows);
        }
        Ok(rows)
    }

    fn search_uncached(&mut self, text: &str, exchanges: &str, asset_class: Option<&str>) -> Result<Vec<Instrument>> {
        self.session()?;
        let mut opts = Opts::default().q("searchText", text).q("exchange", exchanges).q("page", 1);
        if let Some(a) = asset_class {
            opts = opts.q("assetClass", a);
        }
        let data = self.api().get("v3/contractdetails/searchScrip", opts)?;
        let rows = find_array(&data, &["data", "result", "results", "scrips", "list"], 3);
        Ok(rows.iter().filter_map(|r| r.as_object()).filter_map(|r| instruments::normalize(r, None, false)).collect())
    }

    /// Resolve a user symbol to a detailed instrument (scripInfo merged over the search row).
    pub fn resolve(&mut self, input: &str) -> Result<Instrument> {
        let key = crate::cache::norm_key(input);
        let path = crate::cache::default_path();
        let now = crate::util::now_ms();
        let use_cache = crate::cache::enabled();
        if use_cache && let Some(i) = crate::cache::get_resolved(&path, now, &key) {
            return Ok(i);
        }
        let (inst, complete) = self.resolve_uncached(input)?;
        // Never cache a partial instrument (no lot / tick / freeze): it would stick until the next 08:00 IST.
        if use_cache && complete {
            crate::cache::put_resolved(&path, now, &key, &inst);
        }
        Ok(inst)
    }

    /// The instrument, and whether it is complete (false = search row only, because contract details failed).
    fn resolve_uncached(&mut self, input: &str) -> Result<(Instrument, bool)> {
        let p = parse_symbol(input);
        if p.trading_symbol.is_empty() && p.token.is_none() {
            return Err(Error::usage(format!("Empty symbol '{input}'")));
        }
        let (ex, want_index) = p.exchange.unwrap_or((instruments::NSE, false));
        if let Some(tok) = p.token {
            return self.scrip_info(ex, tok, want_index).map(|i| (i, true));
        }
        let sym = p.trading_symbol.trim().to_ascii_uppercase();
        let ex_given = p.exchange.is_some();

        // Index nicknames (NIFTY, BANKNIFTY, SENSEX ...).
        if (!ex_given || want_index || instruments::is_equity(ex)) && (want_index || index_alias(&sym).is_some()) {
            let names: Vec<String> = match index_alias(&sym) {
                Some(n) => n.iter().map(|x| x.to_string()).collect(),
                None => vec![sym.clone()],
            };
            let scope = if ex_given { instruments::exchange_name(ex) } else { "NSE,BSE" };
            let norm = |x: &str| x.chars().filter(|c| !c.is_whitespace()).collect::<String>().to_ascii_uppercase();
            let wanted: Vec<String> = names.iter().map(|n| norm(n)).collect();
            // The gateway does not always match a full multi-word name: shorten the query word by word.
            let mut words: Vec<&str> = names[0].split_whitespace().collect();
            while !words.is_empty() {
                let hits = self.search_class(&words.join(" "), scope, Some("INDEX"))?;
                if let Some(i) = hits
                    .into_iter()
                    .find(|i| i.is_index && (wanted.contains(&norm(&i.trading_symbol)) || wanted.contains(&norm(&i.name)) || wanted.contains(&norm(&i.symbol))))
                {
                    return Ok((i, true));
                }
                words.pop();
            }
            if want_index {
                return Err(Error::hinted("NotFound", format!("Index not found: {input}"), format!("try `pf search {sym}`")));
            }
        }

        let scope = if ex_given { instruments::exchange_name(ex).to_string() } else { "NSE,BSE,NFO,BFO,MCX".to_string() };
        let hits = self.search(&sym, &scope)?;
        let exact = |i: &Instrument| {
            let ts = i.trading_symbol.to_ascii_uppercase();
            ts == sym || ts == format!("{sym}-EQ") || ts == format!("{sym}-BE")
        };
        let mut cands: Vec<Instrument> = hits.into_iter().filter(|i| !i.is_index && exact(i) && (!ex_given || i.exchange == ex)).collect();
        // Prefer NSE, then BSE, then the rest; and -EQ over other series.
        cands.sort_by_key(|i| {
            (
                match i.exchange {
                    instruments::NSE => 0,
                    instruments::BSE => 1,
                    _ => 2,
                },
                !i.trading_symbol.to_ascii_uppercase().ends_with("-EQ"),
            )
        });
        if cands.is_empty() && (!ex_given || !instruments::is_equity(ex)) {
            // "MCX:CRUDEOIL", "NFO:BANKNIFTY": the nearest live future of that underlying.
            let today = crate::util::ist_date(crate::util::now_ms());
            let dscope = if ex_given { instruments::exchange_name(ex).to_string() } else { "NFO,BFO,MCX".to_string() };
            let mut futs: Vec<Instrument> = self
                .search_class(&sym, &dscope, Some("FUT"))?
                .into_iter()
                .filter(|i| i.kind() == "future" && i.symbol.eq_ignore_ascii_case(&sym) && i.expiry.as_deref().map(|e| e >= today.as_str()).unwrap_or(true))
                .collect();
            futs.sort_by(|a, b| a.expiry.cmp(&b.expiry));
            if ex_given || futs.first().is_some_and(|f| f.exchange == instruments::MCX) {
                cands.extend(futs.into_iter().take(1));
            }
        }
        let Some(found) = cands.into_iter().next() else {
            // Last try: an index by its full name ("Nifty Pvt Bank", "India VIX").
            if !ex_given || instruments::is_equity(ex) {
                let norm = |x: &str| x.chars().filter(|c| !c.is_whitespace()).collect::<String>().to_ascii_uppercase();
                let want = norm(&sym);
                if let Some(i) = self.search_class(&sym, "NSE,BSE", Some("INDEX"))?.into_iter().find(|i| i.is_index && norm(&i.trading_symbol) == want) {
                    return Ok((i, true));
                }
            }
            return Err(Error::hinted("NotFound", format!("Symbol not found: {input}"), format!("try `pf search {sym}`")));
        };
        match self.scrip_info(found.exchange, found.token, false) {
            Ok(mut d) => {
                if d.isin.is_none() {
                    d.isin = found.isin.clone();
                }
                Ok((d, true))
            }
            Err(e) if matches!(e, Error::Api { status: 0, .. }) => Err(e),
            Err(_) => Ok((found, false)),
        }
    }

    /// lastTradedPrice (rupees; 0 when unavailable).
    pub fn ltp(&mut self, inst: &Instrument) -> Result<f64> {
        self.session()?;
        let body =
            json!({"exchange": instruments::exchange_name(inst.exchange), "segment": instruments::ltp_segment(inst.exchange), "token": inst.token.to_string()});
        let d = self.api().post("v1/orderapis/lastTradedPrice", &body)?;
        Ok(match &d {
            Value::Object(o) => num(o.get("price").or_else(|| o.get("data").and_then(|x| x.get("price")))),
            v => num(Some(v)),
        })
    }

    /// GET v1/info/session rows.
    pub fn session_rows(&mut self) -> Result<Vec<Row>> {
        let d = self.api().get("v1/info/session", Opts::default())?;
        let rows = find_array(&d, &["result", "data"], 3);
        Ok(rows.into_iter().filter_map(|r| r.as_object().cloned()).collect())
    }

    pub fn orders(&mut self, pending: bool) -> Result<Vec<Row>> {
        let c = self.session()?;
        let (path, t) = if pending { ("v1/orderapis/pendingOrder", "pending") } else { ("v1/orderapis/completedOrder", "completed") };
        let d = self.api().post(path, &json!({"clientId": c, "type": t}))?;
        Ok(crate::util::list_of(&d, Some("orders")))
    }

    pub fn positions(&mut self) -> Result<Vec<Row>> {
        let c = self.session()?;
        let d = self.api().post("v1/portfolioapis/getPositions", &json!({"clientId": c, "type": "live"}))?;
        Ok(crate::util::list_of(&d, Some("positions")))
    }

    pub fn holdings_raw(&mut self) -> Result<Vec<Row>> {
        let c = self.session()?;
        let d = self.api().post("v1/portfolioapis/fetchDematHoldings", &json!({"clientId": c}))?;
        Ok(crate::util::list_of(&d, Some("holdings")))
    }

    pub fn funds(&mut self) -> Result<Vec<(String, f64)>> {
        let c = self.session()?;
        let d = self.api().get("v2/funds/view/fetchFunds", Opts::default().q("clientId", &c).q("type", "all"))?;
        Ok(crate::wire::fund_rows(&d))
    }

    pub fn gtts(&mut self) -> Result<Vec<Row>> {
        let c = self.session()?;
        let d = self.api().post("v1/orderapis/fetchGTTOrder", &json!({"clientId": c}))?;
        Ok(find_array(&d, &["fetchGTTOrderData", "data"], 3).into_iter().filter_map(|r| r.as_object().cloned()).collect())
    }

    /// Find an order (pending first, then completed) by OMS id or exchange order id.
    pub fn find_order(&mut self, id: &str) -> Result<(Row, bool)> {
        for pending in [true, false] {
            if let Some(r) = self.orders(pending)?.into_iter().find(|r| s(r.get("omsOrderId")) == id || s(r.get("exchangeOrderId")) == id) {
                return Ok((r, pending));
            }
        }
        Err(Error::hinted("NotFound", format!("No order {id} today"), "see `pf orders`"))
    }

    /// Instrument for an order / position row (scripInfo; falls back to the row's own fields).
    pub fn inst_of_row(&mut self, row: &Row) -> Result<Instrument> {
        let ex = instruments::parse_exchange(row.get("exchange")).map(|e| e.0).ok_or_else(|| Error::other("BadRow", "Row has no exchange"))?;
        let token = num(row.get("instrumentToken").or_else(|| row.get("token"))) as u64;
        match self.scrip_info(ex, token, false) {
            Ok(i) => Ok(i),
            Err(_) => instruments::normalize(row, Some(ex), false).ok_or_else(|| Error::other("BadRow", "Cannot read the instrument of this row")),
        }
    }
}

/// Placeholder values the wire format fills in but that mean "not set".
fn is_placeholder(v: &Value) -> bool {
    match v {
        Value::Null => true,
        Value::Bool(b) => !*b,
        Value::Number(n) => n.as_f64() == Some(0.0),
        Value::String(t) => {
            let t = t.trim();
            t.is_empty() || t.eq_ignore_ascii_case("string") || (t.contains('0') && t.trim_start_matches('-').chars().all(|c| matches!(c, '0' | ',' | '.')))
        }
        Value::Array(a) => a.is_empty(),
        Value::Object(o) => o.is_empty(),
    }
}

fn flatten_body(prefix: &str, v: &Value, out: &mut Vec<(String, String)>) {
    match v {
        Value::Object(o) => {
            for (k, x) in o {
                let key = if prefix.is_empty() { k.clone() } else { format!("{prefix}.{k}") };
                flatten_body(&key, x, out);
            }
        }
        x if is_placeholder(x) => {}
        Value::String(t) => out.push((prefix.to_string(), t.clone())),
        x => out.push((prefix.to_string(), x.to_string())),
    }
}

/* ---------------------------------------------------------------- prompts (stderr + stdin; secrets via the tty) */

pub fn prompt_line(label: &str) -> Result<String> {
    if !std::io::stdin().is_terminal() {
        return Err(Error::usage(format!("{label} needed (stdin is not a terminal)")));
    }
    eprint!("{label}: ");
    let _ = std::io::stderr().flush();
    let mut line = String::new();
    let n = std::io::stdin().lock().read_line(&mut line)?;
    if n == 0 {
        return Err(Error::Cancelled);
    }
    Ok(line.trim().to_string())
}

pub fn prompt_secret(label: &str) -> Result<String> {
    if !std::io::stdin().is_terminal() {
        return Err(Error::usage(format!("{label} needed (stdin is not a terminal)")));
    }
    let v =
        rpassword::prompt_password(format!("{label}: ")).map_err(|e| if e.kind() == std::io::ErrorKind::Interrupted { Error::Cancelled } else { e.into() })?;
    Ok(v.trim().to_string())
}

/// Default No.
pub fn prompt_yes_no(q: &str) -> Result<bool> {
    let a = prompt_line(&format!("{q} [y/N]"))?;
    Ok(matches!(a.to_ascii_lowercase().as_str(), "y" | "yes"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dry_run_skips_placeholders() {
        let body = json!({"exchange": "NSE", "price": 1500, "triggerPrice": 0, "disclosedQuantity": 0, "gttPrice": "-0,0", "gttSlPrice": "0",
            "product": "CNC", "tag": "", "isTrailing": false, "legs": {"a": 0, "b": 2}, "x": "string", "tick": "0.05", "q": "10"});
        let mut out = vec![];
        flatten_body("", &body, &mut out);
        let keys: Vec<&str> = out.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(keys, ["exchange", "price", "product", "legs.b", "tick", "q"]);
    }
}
