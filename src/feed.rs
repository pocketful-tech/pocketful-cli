//! Websockets (rustls + tungstenite, blocking, single thread) and the Pocketful market feed.
//!
//! - `Ws`: TLS websocket with a poll-style `recv(wait)` built on a socket read timeout; no async runtime.
//! - `Feed`: wss://<feedHost>/ws/v1/feeds?login_id=<clientId>&token=<token>; text heartbeat every 5 s, one
//!   subscribe message per [exchange, token], binary big-endian frames (spec: docs/broker/03-market-data.md §1.6).
//!   Reconnects with backoff and re-subscribes.

use crate::error::{Error, Result};
use crate::util::now_ms;
use serde::Serialize;
use serde_json::{Value, json};
use std::io::ErrorKind;
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tungstenite::{Message, WebSocket};

type Tls = rustls::StreamOwned<rustls::ClientConnection, TcpStream>;

pub enum Msg {
    Text(String),
    Binary(Vec<u8>),
}

pub struct Ws {
    sock: WebSocket<Tls>,
}

fn net_err(what: &str, e: impl std::fmt::Display) -> Error {
    Error::Api { status: 0, code: None, message: format!("{what}: {e}"), body: None, transport: Some(crate::error::Transport::Network) }
}

#[allow(deprecated)]
fn tls_config() -> Arc<rustls::ClientConfig> {
    crate::http::tls_provider_init();
    let roots = rustls::RootCertStore::from_iter(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    Arc::new(rustls::ClientConfig::builder().with_root_certificates(roots).with_no_client_auth())
}

impl Ws {
    /// Connect to a `wss://` URL (plain `ws://` is refused).
    pub fn connect(url: &str, timeout: Duration) -> Result<Ws> {
        let rest = url.strip_prefix("wss://").ok_or_else(|| Error::usage(format!("Only wss:// URLs are allowed ({url})")))?;
        let authority = rest.split(['/', '?']).next().unwrap_or(rest);
        let (host, port) = match authority.rsplit_once(':') {
            Some((h, p)) if p.chars().all(|c| c.is_ascii_digit()) => (h, p.parse::<u16>().unwrap_or(443)),
            _ => (authority, 443),
        };
        let addr = (host, port).to_socket_addrs().map_err(|e| net_err("DNS lookup failed", e))?.next().ok_or_else(|| net_err("DNS lookup failed", host))?;
        let tcp = TcpStream::connect_timeout(&addr, timeout).map_err(|e| net_err("Connect failed", e))?;
        tcp.set_nodelay(true).ok();
        tcp.set_read_timeout(Some(timeout)).ok();
        tcp.set_write_timeout(Some(timeout)).ok();
        let name = rustls::pki_types::ServerName::try_from(host.to_string()).map_err(|e| net_err("Bad host", e))?;
        let conn = rustls::ClientConnection::new(tls_config(), name).map_err(|e| net_err("TLS setup failed", e))?;
        let tls = rustls::StreamOwned::new(conn, tcp);
        let req = tungstenite::client::IntoClientRequest::into_client_request(url).map_err(|e| net_err("Bad websocket URL", e))?;
        let (sock, _resp) = tungstenite::client::client(req, tls).map_err(|e| match e {
            tungstenite::HandshakeError::Failure(e) => net_err("Websocket handshake failed", e),
            tungstenite::HandshakeError::Interrupted(_) => net_err("Websocket handshake", "timed out"),
        })?;
        Ok(Ws { sock })
    }

    pub fn send_text(&mut self, s: &str) -> Result<()> {
        self.sock.send(Message::text(s)).map_err(|e| net_err("Websocket send failed", e))
    }

    /// Next data message, or None when `wait` passes without one.
    pub fn recv(&mut self, wait: Duration) -> Result<Option<Msg>> {
        let _ = self.sock.get_ref().sock.set_read_timeout(Some(wait.max(Duration::from_millis(1))));
        loop {
            match self.sock.read() {
                Ok(Message::Text(t)) => return Ok(Some(Msg::Text(t.to_string()))),
                Ok(Message::Binary(b)) => return Ok(Some(Msg::Binary(b.to_vec()))),
                Ok(Message::Close(_)) => return Err(net_err("Websocket closed", "by server")),
                Ok(_) => continue, // ping / pong (pongs are queued automatically)
                Err(tungstenite::Error::Io(e)) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => return Ok(None),
                Err(e) => return Err(net_err("Websocket error", e)),
            }
        }
    }

    pub fn close(&mut self) {
        let _ = self.sock.close(None);
        let _ = self.sock.flush();
    }
}

/* ---------------------------------------------------------------- frame codec */

pub const MODE_MARKETDATA: u8 = 1;
pub const MODE_COMPACT: u8 = 2;
pub const MODE_SNAPQUOTE: u8 = 4;
pub const MODE_GREEK: u8 = 15;
pub const MODE_ORDER: u8 = 50;
pub const MODE_TRADE: u8 = 51;
pub const MODE_POSITION: u8 = 58;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FeedMode {
    Compact,
    MarketData,
    SnapQuote,
    Greek,
}
impl FeedMode {
    pub fn wire(self) -> &'static str {
        match self {
            FeedMode::Compact => "compact_marketdata",
            FeedMode::MarketData => "marketdata",
            FeedMode::SnapQuote => "full_snapquote",
            FeedMode::Greek => "greekdata",
        }
    }
}

#[derive(Serialize, Clone, Copy, Debug, Default, PartialEq)]
pub struct Level {
    pub price: f64,
    pub qty: u32,
    pub orders: u32,
}

#[derive(Serialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase")]
pub struct Tick {
    pub kind: &'static str,
    pub exchange: u8,
    pub token: u32,
    /// Receive / exchange time, UTC ms.
    pub time: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ltp: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub change: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prev_close: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub open: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub high: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub low: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub volume: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_qty: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub avg_price: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bid: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ask: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub total_buy_qty: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub total_sell_qty: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub oi: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub oi_change: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub high52: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub low52: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lower_circuit: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub upper_circuit: Option<f64>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub bids: Vec<Level>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub asks: Vec<Level>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub delta: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gamma: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub theta: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vega: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub iv: Option<f64>,
}

// Frames are short-lived (parsed, then handed on): boxing the tick would add an allocation per message.
#[allow(clippy::large_enum_variant)]
pub enum Frame {
    Tick(Tick),
    /// order | trade | position, JSON payload.
    User(&'static str, Value),
}

pub fn price_divisor(exchange: u8) -> f64 {
    if exchange == crate::instruments::CDS { 1e7 } else { 100.0 }
}

/// The web app's 8-byte `convert()`, faithfully: JS `<<` is 32-bit with the shift count mod 32, so the high four
/// bytes wrap onto the low four (and a byte >= 0x80 at shift 24 goes negative).
pub fn convert8(b: &[u8]) -> f64 {
    let mut val = 0f64;
    let n = b.len();
    for i in 0..n {
        let byte = b[n - 1 - i] as i32;
        val += f64::from(byte.wrapping_shl(((i * 8) % 32) as u32));
    }
    val
}

pub fn parse_frame(buf: &[u8], now: i64) -> Option<Frame> {
    let mode = *buf.first()?;
    let user = |ch: &'static str| -> Option<Frame> {
        if buf.len() <= 5 {
            return None;
        }
        let v: Value = serde_json::from_slice(&buf[5..]).ok()?;
        v.is_object().then_some(Frame::User(ch, v))
    };
    match mode {
        MODE_ORDER => return user("order"),
        MODE_TRADE => return user("trade"),
        MODE_POSITION => return user("position"),
        _ => {}
    }
    if buf.len() < 6 {
        return None;
    }
    let ex = buf[1];
    let u32at = |o: usize| u32::from_be_bytes([buf[o], buf[o + 1], buf[o + 2], buf[o + 3]]);
    let i32at = |o: usize| i32::from_be_bytes([buf[o], buf[o + 1], buf[o + 2], buf[o + 3]]);
    let div = price_divisor(ex);
    let px = |o: usize| f64::from(u32at(o)) / div;
    let c8 = |o: usize| convert8(&buf[o..o + 8]);
    let mut t = Tick { exchange: ex, token: u32at(2), ..Default::default() };
    match mode {
        MODE_COMPACT => {
            if buf.len() < 42 {
                return None;
            }
            let ltp = px(6);
            let change = f64::from(i32at(10)) / div;
            t.kind = "compact";
            t.ltp = Some(ltp);
            t.change = Some(change);
            t.prev_close = Some(crate::util::round(ltp - change, 4));
            t.time = i64::from(u32at(14)) * 1000;
            t.lower_circuit = Some(px(18));
            t.upper_circuit = Some(px(22));
            t.oi = Some(f64::from(u32at(26)));
            t.oi_change = Some(f64::from(u32at(26)) - f64::from(u32at(30)));
            t.bid = Some(px(34));
            t.ask = Some(px(38));
        }
        MODE_MARKETDATA => {
            if buf.len() < 102 {
                return None;
            }
            let ltp = px(6);
            let close = px(74);
            t.kind = "marketdata";
            t.ltp = Some(ltp);
            t.change = Some(crate::util::round(ltp - close, 4));
            t.prev_close = Some(close);
            let ext = u32at(58);
            t.time = i64::from(if ext != 0 { ext } else { u32at(10) }) * 1000;
            t.last_qty = Some(u32at(14));
            t.volume = Some(u32at(18));
            t.bid = Some(px(22));
            t.ask = Some(px(30));
            t.total_buy_qty = Some(c8(38));
            t.total_sell_qty = Some(c8(46));
            t.avg_price = Some(px(54));
            t.open = Some(px(62));
            t.high = Some(px(66));
            t.low = Some(px(70));
            t.high52 = Some(px(78));
            t.low52 = Some(px(82));
            t.lower_circuit = Some(px(86));
            t.upper_circuit = Some(px(90));
            t.oi = Some(f64::from(u32at(94)));
            t.oi_change = Some(f64::from(u32at(94)) - f64::from(u32at(98)));
        }
        MODE_SNAPQUOTE => {
            if buf.len() < 166 {
                return None;
            }
            t.kind = "depth";
            for i in 0..5 {
                t.bids.push(Level { orders: u32at(6 + i * 4), price: px(26 + i * 4), qty: u32at(46 + i * 4) });
                t.asks.push(Level { orders: u32at(66 + i * 4), price: px(86 + i * 4), qty: u32at(106 + i * 4) });
            }
            t.time = now;
            t.bid = t.bids.first().map(|l| l.price);
            t.ask = t.asks.first().map(|l| l.price);
            t.avg_price = Some(px(126));
            t.open = Some(px(130));
            t.high = Some(px(134));
            t.low = Some(px(138));
            t.prev_close = Some(px(142));
            t.total_buy_qty = Some(c8(146));
            t.total_sell_qty = Some(c8(154));
            t.volume = Some(u32at(162));
        }
        MODE_GREEK => {
            if buf.len() < 82 {
                return None;
            }
            t.kind = "greek";
            t.time = now;
            t.delta = Some(c8(14) / 1e6);
            t.gamma = Some(c8(22) / 1e7);
            t.vega = Some(c8(30) / 1e6);
            t.theta = Some(c8(46) / 1e6);
            t.iv = Some(c8(54) / 1e6);
            t.ltp = Some(px(70));
            let (cur, init) = (f64::from(u32at(74)), f64::from(u32at(78)));
            // The greek packet carries OI in lakhs (spec divides by 1e5).
            t.oi = Some(cur / 1e5);
            t.oi_change = Some((cur - init) / 1e5);
        }
        _ => return None,
    }
    Some(Frame::Tick(t))
}

/* ---------------------------------------------------------------- feed */

pub struct Feed {
    url: String,
    client_id: String,
    ws: Option<Ws>,
    subs: Vec<(u8, u32, FeedMode)>,
    user: bool,
    hb_at: Instant,
    backoff: Duration,
    retry_at: Option<Instant>,
    debug: bool,
    pub reconnects: u32,
}

impl Feed {
    pub fn new(host: &str, client_id: &str, token: &str, debug: bool) -> Feed {
        let url = format!("wss://{host}/ws/v1/feeds?login_id={}&token={}", crate::http::encode(client_id), crate::http::encode(token));
        Feed {
            url,
            client_id: client_id.into(),
            ws: None,
            subs: vec![],
            user: false,
            hb_at: Instant::now(),
            backoff: Duration::from_millis(500),
            retry_at: None,
            debug,
            reconnects: 0,
        }
    }

    fn trace(&self, s: &str) {
        if self.debug {
            eprintln!("\x1b[90m[feed] {s}\x1b[39m");
        }
    }

    pub fn connect(&mut self) -> Result<()> {
        let mut ws = Ws::connect(&self.url, Duration::from_secs(10))?;
        self.trace("connected");
        for (ex, tok, mode) in &self.subs {
            ws.send_text(&json!({"a": "subscribe", "v": [[ex, tok]], "m": mode.wire()}).to_string())?;
        }
        if self.user {
            for m in ["updates", "position_updates"] {
                ws.send_text(&json!({"a": "subscribe", "v": [self.client_id, "web"], "m": m}).to_string())?;
            }
        }
        self.ws = Some(ws);
        self.hb_at = Instant::now() + Duration::from_secs(5);
        self.backoff = Duration::from_millis(500);
        Ok(())
    }

    pub fn subscribe(&mut self, ex: u8, token: u32, mode: FeedMode) -> Result<()> {
        if self.subs.contains(&(ex, token, mode)) {
            return Ok(());
        }
        self.subs.push((ex, token, mode));
        if let Some(ws) = self.ws.as_mut() {
            ws.send_text(&json!({"a": "subscribe", "v": [[ex, token]], "m": mode.wire()}).to_string())?;
        }
        Ok(())
    }

    /// Order / trade / position update channels for the signed-in client.
    pub fn subscribe_user(&mut self) -> Result<()> {
        self.user = true;
        if let Some(ws) = self.ws.as_mut() {
            for m in ["updates", "position_updates"] {
                ws.send_text(&json!({"a": "subscribe", "v": [self.client_id, "web"], "m": m}).to_string())?;
            }
        }
        Ok(())
    }

    /// Next frame within `wait`; None on idle. Transport errors trigger a backoff reconnect (never surfaced
    /// unless the very first connect fails, which the caller sees from `connect`).
    /// The websocket is up (false while waiting to reconnect).
    pub fn is_connected(&self) -> bool {
        self.ws.is_some()
    }

    pub fn next(&mut self, wait: Duration) -> Option<Frame> {
        let deadline = Instant::now() + wait;
        loop {
            let now = Instant::now();
            if now >= deadline {
                return None;
            }
            if self.ws.is_none() {
                match self.retry_at {
                    Some(t) if now < t => {
                        std::thread::sleep((t - now).min(deadline - now));
                        continue;
                    }
                    _ => {}
                }
                match self.connect() {
                    Ok(()) => {
                        self.reconnects += 1;
                        self.retry_at = None;
                    }
                    Err(e) => {
                        self.trace(&format!("reconnect failed: {e}"));
                        self.retry_at = Some(Instant::now() + self.backoff);
                        self.backoff = (self.backoff * 2).min(Duration::from_secs(15));
                        continue;
                    }
                }
            }
            let ws = self.ws.as_mut().expect("connected");
            if now >= self.hb_at {
                self.hb_at = now + Duration::from_secs(5);
                if ws.send_text(r#"{"a":"h","v":[],"m":""}"#).is_err() {
                    self.drop_conn("heartbeat failed");
                    continue;
                }
            }
            let slice = deadline.min(self.hb_at).saturating_duration_since(Instant::now());
            match ws.recv(slice) {
                Ok(Some(Msg::Binary(b))) => {
                    if let Some(f) = parse_frame(&b, now_ms()) {
                        return Some(f);
                    }
                }
                Ok(Some(Msg::Text(_))) | Ok(None) => {}
                Err(e) => self.drop_conn(&e.to_string()),
            }
        }
    }

    fn drop_conn(&mut self, why: &str) {
        self.trace(&format!("disconnected: {why}"));
        if let Some(mut ws) = self.ws.take() {
            ws.close();
        }
        self.retry_at = Some(Instant::now() + self.backoff);
        self.backoff = (self.backoff * 2).min(Duration::from_secs(15));
    }

    pub fn close(&mut self) {
        if let Some(mut ws) = self.ws.take() {
            ws.close();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn put32(b: &mut [u8], o: usize, v: u32) {
        b[o..o + 4].copy_from_slice(&v.to_be_bytes());
    }

    #[test]
    fn compact_frame() {
        let mut b = vec![0u8; 42];
        b[0] = MODE_COMPACT;
        b[1] = 1;
        put32(&mut b, 2, 2885);
        put32(&mut b, 6, 150_025);
        b[10..14].copy_from_slice(&(-1_250i32).to_be_bytes());
        put32(&mut b, 14, 1_767_000_000);
        let Some(Frame::Tick(t)) = parse_frame(&b, 0) else { panic!() };
        assert_eq!(t.token, 2885);
        assert_eq!(t.ltp, Some(1500.25));
        assert_eq!(t.change, Some(-12.5));
        assert_eq!(t.prev_close, Some(1512.75));
        assert_eq!(t.time, 1_767_000_000_000);
        assert!(parse_frame(&b[..41], 0).is_none());
    }

    #[test]
    fn cds_divisor_and_depth() {
        let mut b = vec![0u8; 166];
        b[0] = MODE_SNAPQUOTE;
        b[1] = crate::instruments::CDS;
        put32(&mut b, 26, 835_000_000);
        put32(&mut b, 46, 7);
        let Some(Frame::Tick(t)) = parse_frame(&b, 5) else { panic!() };
        assert_eq!(t.bids[0].price, 83.5);
        assert_eq!(t.bids[0].qty, 7);
        assert_eq!(t.time, 5);
    }

    #[test]
    fn convert8_quirk() {
        assert_eq!(convert8(&[0, 0, 0, 0, 0, 0, 1, 0]), 256.0);
        // High bytes wrap onto the low ones (shift 32 == shift 0).
        assert_eq!(convert8(&[0, 0, 0, 1, 0, 0, 0, 1]), 2.0);
        assert_eq!(convert8(&[0, 0, 0, 0, 0x80, 0, 0, 0]), -2_147_483_648.0);
    }

    #[test]
    fn user_frames() {
        let mut b = vec![MODE_ORDER, 0, 0, 0, 0];
        b.extend_from_slice(br#"{"oms_order_id":"X"}"#);
        let Some(Frame::User(ch, v)) = parse_frame(&b, 0) else { panic!() };
        assert_eq!(ch, "order");
        assert_eq!(v["oms_order_id"], "X");
    }
}

#[cfg(test)]
mod live_probe {
    /// PF_PROBE=1: does a second subscription mode replace the first for the same token?
    #[test]
    #[ignore]
    fn modes_on_one_token() {
        use super::*;
        crate::http::tls_provider_init();
        let mut app = crate::app::App::new(crate::cli::GlobalArgs {
            json: false,
            profile: None,
            yes: false,
            dry_run: false,
            debug: false,
            quiet: true,
            no_color: false,
            timeout: 20,
        })
        .unwrap();
        let client = app.session().unwrap();
        let tok = app.token().unwrap();
        let inst = app.resolve(&std::env::var("PF_PROBE").unwrap_or("MCX:CRUDEOIL".into())).unwrap();
        let mut f = Feed::new(&app.feed_host(), &client, &tok, false);
        f.connect().unwrap();
        for (label, modes) in [("marketdata only", vec![FeedMode::MarketData]), ("marketdata then depth", vec![FeedMode::MarketData, FeedMode::SnapQuote])] {
            for m in &modes {
                f.subscribe(inst.exchange, inst.token as u32, *m).unwrap();
            }
            let mut kinds = std::collections::BTreeMap::new();
            let end = Instant::now() + Duration::from_secs(10);
            while Instant::now() < end {
                if let Some(Frame::Tick(t)) = f.next(Duration::from_millis(200)) {
                    *kinds.entry(t.kind).or_insert(0) += 1;
                }
            }
            println!("{label}: {kinds:?}");
        }
    }
}
