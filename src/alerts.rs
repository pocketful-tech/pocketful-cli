//! Price alerts: list (plain authenticated read) plus the delete / pause request shapes used by the web app.
//!
//! Endpoints (all `POST`, body carries `clientId`): `v1/alerts/getAlerts`, `deleteAlerts`, `pauseAlerts`.
//! Creating or editing an alert needs several fields whose accepted values are not documented, so it is not done here.

use crate::app::App;
use crate::error::Result;
use crate::planner::Plan;
use crate::util::{Row, num, s};
use serde_json::{Value, json};

/// One price alert as the API returns it.
#[derive(Clone, Debug, PartialEq)]
pub struct Alert {
    pub id: String,
    /// The id exactly as received (a number stays a number), for write requests.
    pub raw_id: Value,
    pub symbol: String,
    pub exchange: String,
    pub token: u64,
    /// lesser_than | greater_than | equal (as sent).
    pub condition: String,
    pub value: f64,
    /// running | paused | triggered ... (as sent, lower case).
    pub status: String,
    pub frequency: String,
    /// Expiry, epoch seconds (0 when absent).
    pub expiry: i64,
    pub note: String,
    pub index: bool,
}

impl Alert {
    pub fn from_row(r: &Row) -> Alert {
        let msg = s(r.get("userMessage"));
        let index = msg.ends_with("_index");
        let note = msg.trim_end_matches("_index").trim_end_matches("_nonindex").to_string();
        let value = r.get("userSetValues").and_then(Value::as_array).and_then(|a| a.first()).map(|v| num(Some(v))).unwrap_or(0.0);
        let token = num(r.get("token").or_else(|| r.get("instrumentToken"))) as u64;
        Alert {
            id: s(r.get("id")),
            raw_id: r.get("id").cloned().unwrap_or(Value::Null),
            symbol: s(r.get("tradingSymbol")),
            exchange: s(r.get("exchange")),
            token,
            condition: s(r.get("conditionType")),
            value,
            status: s(r.get("status")).to_ascii_lowercase(),
            frequency: s(r.get("frequency")).to_ascii_lowercase(),
            expiry: num(r.get("expiry")) as i64,
            note,
            index,
        }
    }

    /// Condition as a short operator: "<", "=", ">".
    pub fn op(&self) -> &'static str {
        match self.condition.as_str() {
            "lesser_than" => "<",
            "greater_than" => ">",
            "equal" => "=",
            _ => "?",
        }
    }

    /// Exchange segment code for the live feed.
    pub fn exchange_code(&self) -> Option<u8> {
        crate::instruments::parse_exchange(Some(&Value::String(self.exchange.clone()))).map(|e| e.0)
    }

    pub fn is_paused(&self) -> bool {
        self.status == "paused"
    }
}

/// The alert rows in a `getAlerts` response (accepts the bare list, `{data: [...]}` or `{data: {data: [...]}}`).
pub fn parse(v: &Value) -> Vec<Alert> {
    fn rows(v: &Value, depth: u8) -> Vec<Value> {
        match v {
            Value::Array(a) => a.clone(),
            Value::Object(o) if depth > 0 => o.get("data").map(|d| rows(d, depth - 1)).unwrap_or_default(),
            _ => vec![],
        }
    }
    rows(v, 3).iter().filter_map(Value::as_object).map(Alert::from_row).collect()
}

/// `pf alerts`: list price alerts.
pub fn show(app: &mut App) -> Result<()> {
    use crate::out::{Style, Table, col, money, rcol, styled};
    let alerts = list(app)?;
    if app.g.json {
        let v: Vec<Value> = alerts
            .iter()
            .map(|a| {
                json!({"id": a.raw_id, "symbol": a.symbol, "exchange": a.exchange, "condition": a.condition, "price": a.value, "status": a.status,
                "frequency": a.frequency, "expiry": a.expiry, "note": a.note})
            })
            .collect();
        app.out.json(&v);
        return Ok(());
    }
    let mut t = Table::new(vec![
        col("ID").p(2),
        col("SYMBOL").p(9),
        col("EXCH").p(5),
        col("WHEN").p(8),
        rcol("PRICE").p(8),
        col("STATUS").p(7),
        col("FREQ").p(3),
        col("NOTE").p(1),
    ])
    .empty("No price alerts.");
    for a in &alerts {
        let st = if a.is_paused() { Style::Dim } else { Style::Green };
        t.push(vec![
            a.id.clone().into(),
            a.symbol.clone().into(),
            a.exchange.clone().into(),
            a.op().into(),
            money(a.value, 2).into(),
            styled(a.status.clone(), Some(st)),
            a.frequency.clone().into(),
            a.note.clone().into(),
        ]);
    }
    app.out.table(&t);
    Ok(())
}

/// Read the account's alerts.
pub fn list(app: &mut App) -> Result<Vec<Alert>> {
    let c = app.session()?;
    let d = app.api().post("v1/alerts/getAlerts", &json!({"clientId": c}))?;
    Ok(parse(&d))
}

fn plan(path: &str, kind: &str, body: Value) -> Plan {
    Plan { method: "POST", path: path.into(), query: vec![], body: Some(body), kind: kind.into(), warnings: vec![], slices: 1 }
}

/// Delete request. The id is sent as the API returned it (a number stays a number).
pub fn plan_delete(client_id: &str, id: &Value) -> Plan {
    plan("v1/alerts/deleteAlerts", "alert-delete", json!({"alertId": id, "clientId": client_id}))
}

/// Pause (`running` -> `paused`) or resume request.
pub fn plan_pause(client_id: &str, id: &Value, pause: bool) -> Plan {
    plan("v1/alerts/pauseAlerts", "alert-pause", json!({"alertId": id, "clientId": client_id, "status": if pause { "paused" } else { "running" }}))
}

/// Shape captured from a live read of `v1/alerts/getAlerts` (symbol, ids and client id replaced).
#[cfg(test)]
pub const SAMPLE_FOR_TESTS: &str = r#"{"data":[
    {"waitTime":60,"userSetValues":[292],"userMessage":"_nonindex","tradingSymbol":"ACME","token":"524404","status":"running",
     "stateAfterExpiry":"deleted","id":1001,"frequency":"once","expiry":1828772247,"exchange":"BSE","conditionType":"greater_than","clientId":"X"},
    {"waitTime":60,"userSetValues":[21500.5],"userMessage":"breakout_index","tradingSymbol":"NIFTY 50","token":"26000","status":"paused",
     "stateAfterExpiry":"deleted","id":1002,"frequency":"recurring","expiry":1828772247,"exchange":"NSE","conditionType":"lesser_than","clientId":"X"}]}"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_captured_sample() {
        let v: Value = serde_json::from_str(SAMPLE_FOR_TESTS).unwrap();
        let a = parse(&v);
        assert_eq!(a.len(), 2);
        assert_eq!((a[0].symbol.as_str(), a[0].op(), a[0].value, a[0].status.as_str()), ("ACME", ">", 292.0, "running"));
        assert_eq!((a[0].token, a[0].exchange_code(), a[0].expiry), (524404, Some(crate::instruments::BSE), 1828772247));
        assert_eq!(a[0].raw_id, json!(1001), "a numeric id stays numeric");
        assert!(a[0].note.is_empty() && !a[0].index);
        assert_eq!((a[1].op(), a[1].note.as_str(), a[1].index, a[1].is_paused()), ("<", "breakout", true, true));
        assert_eq!(a[1].frequency, "recurring");
    }

    #[test]
    fn parse_accepts_other_wrappers_and_junk() {
        let row = json!({"id": "7", "tradingSymbol": "X", "userSetValues": [], "conditionType": "weird"});
        assert_eq!(parse(&json!([row.clone()])).len(), 1);
        assert_eq!(parse(&json!({"data": {"data": [row]}})).len(), 1);
        assert!(parse(&json!({"status": true})).is_empty());
        assert!(parse(&Value::Null).is_empty());
        let a = &parse(&json!([{"id": "7"}]))[0];
        assert_eq!((a.value, a.op()), (0.0, "?"));
    }

    #[test]
    fn write_plans_match_the_web_app_shapes() {
        let d = plan_delete("C1", &json!(1001));
        assert_eq!((d.method, d.path.as_str()), ("POST", "v1/alerts/deleteAlerts"));
        assert_eq!(d.body, Some(json!({"alertId": 1001, "clientId": "C1"})));
        let p = plan_pause("C1", &json!(1001), true);
        assert_eq!(p.path, "v1/alerts/pauseAlerts");
        assert_eq!(p.body, Some(json!({"alertId": 1001, "clientId": "C1", "status": "paused"})));
        assert_eq!(plan_pause("C1", &json!(1001), false).body.unwrap()["status"], "running");
    }
}

#[cfg(test)]
mod live {
    /// Read-only check: POCKETFUL_CONFIG_DIR=<dir> POCKETFUL_NO_KEYRING=1 cargo test live_alerts -- --ignored --nocapture
    #[test]
    #[ignore]
    fn live_alerts() {
        crate::http::tls_provider_init();
        let g = crate::cli::GlobalArgs { json: false, profile: None, yes: false, dry_run: false, debug: false, quiet: true, no_color: false, timeout: 20 };
        let mut app = crate::app::App::new(g).unwrap();
        let c = app.session().unwrap();
        let d = app.api().post("v1/alerts/getAlerts", &serde_json::json!({"clientId": c}));
        match d {
            Ok(v) => {
                fn shape(v: &serde_json::Value, d: usize) -> String {
                    match v {
                        serde_json::Value::Object(o) => format!(
                            "{{{}}}",
                            o.iter().map(|(k, x)| format!("{k}: {}", if d > 0 { shape(x, d - 1) } else { "..".into() })).collect::<Vec<_>>().join(", ")
                        ),
                        serde_json::Value::Array(a) => format!("[{} items; first {}]", a.len(), a.first().map(|x| shape(x, d)).unwrap_or_default()),
                        x => match x {
                            serde_json::Value::String(_) => "str".into(),
                            serde_json::Value::Number(_) => "num".into(),
                            o => o.to_string(),
                        },
                    }
                }
                println!("SHAPE {}", shape(&v, 4));
                println!("PARSED {}", super::parse(&v).len());
            }
            Err(e) => println!("ERR {e}"),
        }
        let g = app.gtts();
        println!(
            "GTT {}",
            match g {
                Ok(r) => format!("{} rows", r.len()),
                Err(e) => format!("ERR {e}"),
            }
        );
    }
}
