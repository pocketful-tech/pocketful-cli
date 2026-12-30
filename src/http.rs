//! REST client for the Pocketful gateway (spec: docs/broker/01-auth-and-http.md §2).
//!
//! - Headers mirror the web client: Authorization, ClientId, P-DeviceType / P-Platform ('android' on the login
//!   calls), P-DeviceId (stable per profile), P-ClientVersion.
//! - Envelope `{status, message, data}`: returns `data` (or the whole body with `raw`); HTTP >= 400 or
//!   `status:false` become `Error::Api`.
//! - GETs are retried once on a transport error; writes are never retried.
//! - Only HTTPS to the configured gateway host; `--debug` traces every call with the token redacted.

use crate::error::{Error, Result, Transport};
use serde_json::Value;
use std::cell::{Cell, RefCell};
use std::time::{Duration, Instant};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Default, Clone)]
pub struct Opts {
    pub query: Vec<(String, String)>,
    pub headers: Vec<(String, String)>,
    /// Login endpoints send P-DeviceType / P-Platform = android (the backend expects it).
    pub login: bool,
    /// Return the whole envelope instead of `data`.
    pub raw: bool,
}

impl Opts {
    pub fn q(mut self, k: &str, v: impl ToString) -> Self {
        self.query.push((k.to_string(), v.to_string()));
        self
    }
    pub fn login() -> Self {
        Opts { login: true, ..Default::default() }
    }
}

pub struct Api {
    agent: ureq::Agent,
    pub base: String,
    device_id: String,
    pub token: RefCell<Option<String>>,
    pub client_id: RefCell<Option<String>>,
    debug: bool,
    /// Set when the server rejected our token (the caller marks the profile expired).
    pub expired: Cell<bool>,
    /// Send P-DeviceId (off for QR tokens the server only accepts without one).
    pub send_device: Cell<bool>,
}

pub fn encode(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            o.push(b as char);
        } else {
            o.push_str(&format!("%{b:02X}"));
        }
    }
    o
}

pub fn join_url(base: &str, path: &str, query: &[(String, String)]) -> String {
    let mut url = String::from(base);
    if !url.ends_with('/') {
        url.push('/');
    }
    url.push_str(path.trim_start_matches('/'));
    if !query.is_empty() {
        url.push(if url.contains('?') { '&' } else { '?' });
        url.push_str(&query.iter().map(|(k, v)| format!("{}={}", encode(k), encode(v))).collect::<Vec<_>>().join("&"));
    }
    url
}

fn redact(url: &str) -> String {
    let mut out = String::new();
    for (i, part) in url.split('&').enumerate() {
        if i > 0 {
            out.push('&');
        }
        match part.split_once("token=") {
            Some((pre, _)) if pre.is_empty() || pre.ends_with('?') => out.push_str(&format!("{pre}token=<redacted>")),
            _ => out.push_str(part),
        }
    }
    out
}

#[allow(deprecated)]
pub fn tls_provider_init() {
    let _ = rustls::crypto::ring::default_provider().install_default();
}

impl Api {
    pub fn new(base: &str, device_id: &str, timeout: Duration, debug: bool) -> Api {
        tls_provider_init();
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .timeout_global(Some(timeout))
            .http_status_as_error(false)
            .https_only(true)
            .user_agent(format!("pocketful-cli/{VERSION}"))
            .build()
            .into();
        Api {
            agent,
            base: base.to_string(),
            device_id: device_id.to_string(),
            token: RefCell::new(None),
            client_id: RefCell::new(None),
            debug,
            expired: Cell::new(false),
            send_device: Cell::new(true),
        }
    }

    pub fn set_session(&self, token: Option<String>, client_id: Option<String>) {
        *self.token.borrow_mut() = token;
        *self.client_id.borrow_mut() = client_id;
    }

    pub fn get(&self, path: &str, opts: Opts) -> Result<Value> {
        match self.send("GET", path, None, &opts) {
            Err(Error::Api { transport: Some(Transport::Network), .. }) => {
                std::thread::sleep(Duration::from_millis(400));
                self.send("GET", path, None, &opts)
            }
            r => r,
        }
    }
    pub fn post(&self, path: &str, body: &Value) -> Result<Value> {
        self.send("POST", path, Some(body), &Opts::default())
    }
    pub fn post_with(&self, path: &str, body: &Value, opts: Opts) -> Result<Value> {
        self.send("POST", path, Some(body), &opts)
    }
    pub fn delete_with(&self, path: &str, body: Option<&Value>, opts: Opts) -> Result<Value> {
        self.send("DELETE", path, body, &opts)
    }

    pub fn send(&self, method: &str, path: &str, body: Option<&Value>, opts: &Opts) -> Result<Value> {
        let url = join_url(&self.base, path, &opts.query);
        let platform = if opts.login { "android" } else { "web" };
        let token = self.token.borrow().clone();
        let mut headers: Vec<(String, String)> = vec![
            ("Content-Type".into(), "application/json".into()),
            ("Accept".into(), "application/json".into()),
            ("P-DeviceType".into(), platform.into()),
            ("P-Platform".into(), platform.into()),
            ("P-ClientVersion".into(), VERSION.into()),
        ];
        if self.send_device.get() || opts.login {
            headers.push(("P-DeviceId".into(), self.device_id.clone()));
        }
        if let Some(c) = self.client_id.borrow().as_ref() {
            headers.push(("ClientId".into(), c.clone()));
        }
        if let Some(t) = &token {
            headers.push(("Authorization".into(), format!("Bearer {t}")));
        }
        let explicit_auth = opts.headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("authorization"));
        for (k, v) in &opts.headers {
            headers.retain(|(hk, _)| !hk.eq_ignore_ascii_case(k));
            headers.push((k.clone(), v.clone()));
        }

        let t0 = Instant::now();
        let result = match method {
            "GET" => {
                let mut rb = self.agent.get(&url);
                for (k, v) in &headers {
                    rb = rb.header(k.as_str(), v.as_str());
                }
                rb.call()
            }
            _ => {
                let mut rb = match method {
                    "POST" => self.agent.post(&url),
                    "PUT" => self.agent.put(&url),
                    _ => self.agent.delete(&url).force_send_body(),
                };
                for (k, v) in &headers {
                    rb = rb.header(k.as_str(), v.as_str());
                }
                let text = body.map(|b| b.to_string()).unwrap_or_default();
                rb.send(text.as_bytes())
            }
        };
        let ms = t0.elapsed().as_millis();
        let mut res = match result {
            Ok(r) => r,
            Err(e) => {
                self.trace(&format!("{method} {} -> {e} after {ms} ms", redact(&url)));
                let timeout = matches!(e, ureq::Error::Timeout(_));
                return Err(Error::Api {
                    status: 0,
                    code: None,
                    message: if timeout { "Request timed out".into() } else { format!("Network error ({e})") },
                    body: None,
                    transport: Some(if timeout { Transport::Timeout } else { Transport::Network }),
                });
            }
        };
        let status = res.status().as_u16();
        let text = res.body_mut().with_config().limit(64 * 1024 * 1024).read_to_string().unwrap_or_default();
        self.trace(&format!("{method} {} -> {status} in {ms} ms ({} bytes)", redact(&url), text.len()));

        let parsed: Value = if text.trim().is_empty() { Value::Null } else { serde_json::from_str(&text).unwrap_or(Value::String(text.clone())) };
        let obj = parsed.as_object();
        let failed = status >= 400 || obj.and_then(|o| o.get("status")).and_then(Value::as_bool) == Some(false);
        if failed {
            let html = text.trim_start().starts_with('<');
            let message = obj
                .and_then(|o| o.get("message").or_else(|| o.get("error")))
                .and_then(Value::as_str)
                .map(str::to_string)
                .filter(|m| !m.is_empty())
                .unwrap_or_else(|| {
                    if html {
                        format!("HTTP {status} (non-JSON response, possibly a firewall block)")
                    } else if !text.trim().is_empty() {
                        text.trim().chars().take(300).collect()
                    } else {
                        format!("HTTP {status}")
                    }
                });
            let code = obj.and_then(|o| o.get("errorcode").or_else(|| o.get("errorCode"))).map(|v| crate::util::s(Some(v))).filter(|c| !c.is_empty());
            let err = Error::Api { status, code, message, body: Some(parsed), transport: None };
            if token.is_some() && !explicit_auth && err.session_expired() {
                self.expired.set(true);
            }
            return Err(err);
        }
        if opts.raw {
            return Ok(parsed);
        }
        Ok(match parsed {
            Value::Object(mut o) if o.contains_key("data") => o.remove("data").unwrap_or(Value::Null),
            v => v,
        })
    }

    fn trace(&self, line: &str) {
        if self.debug {
            eprintln!("\x1b[90m[http] {line}\x1b[39m");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        let q = vec![("searchText".to_string(), "NIFTY 50".to_string()), ("page".to_string(), "1".to_string())];
        assert_eq!(join_url("https://x/api/space", "/v3/a", &q), "https://x/api/space/v3/a?searchText=NIFTY%2050&page=1");
    }

    #[test]
    fn redaction() {
        assert_eq!(redact("https://x/v?token=abc&userId=U"), "https://x/v?token=<redacted>&userId=U");
        assert_eq!(redact("https://x/v?a=1&token=abc"), "https://x/v?a=1&token=<redacted>");
    }
}
