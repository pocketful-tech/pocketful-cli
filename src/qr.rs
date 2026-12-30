//! QR login (spec: docs/broker/01-auth-and-http.md §3.8): the gateway sends a PNG; we decode it, recover the
//! module grid and draw it in the terminal with half-block characters. The PNG is also saved to a temp file.
//!
//!   server -> {connectionStatus:"CONNECTED"}   client -> {generateQR:true}
//!   server -> {qrCodeBase64}
//!   server -> {authToken:"Bearer ..", clientId, twoFAToken}   (approved in the Pocketful app)

use crate::error::{Error, Result};
use crate::feed::{Msg, Ws};
use serde_json::{Value, json};
use std::time::{Duration, Instant};

pub fn b64_decode(input: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(input.len() * 3 / 4);
    let mut buf = 0u32;
    let mut bits = 0;
    for c in input.bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            b'=' | b'\n' | b'\r' | b' ' => continue,
            _ => return None,
        };
        buf = (buf << 6) | u32::from(v);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((buf >> bits) as u8);
            buf &= (1 << bits) - 1;
        }
    }
    Some(out)
}

/// Client id from a JWT payload, when the approval frame has none.
pub fn client_id_from_jwt(token: &str) -> Option<String> {
    let t = token.trim();
    let t = t.strip_prefix("Bearer ").unwrap_or(t);
    let payload = b64_decode(t.split('.').nth(1)?)?;
    let v: Value = serde_json::from_slice(&payload).ok()?;
    ["clientId", "client_id", "clientCode", "userId", "user_id", "sub", "username", "uid"]
        .iter()
        .find_map(|k| Some(crate::util::s(v.get(*k))).filter(|x| !x.is_empty()))
}

/// Grayscale pixels of a PNG.
fn decode_png(bytes: &[u8]) -> Option<(usize, usize, Vec<bool>)> {
    let mut dec = png::Decoder::new(std::io::Cursor::new(bytes));
    dec.set_transformations(png::Transformations::normalize_to_color8());
    let mut reader = dec.read_info().ok()?;
    let mut buf = vec![0; reader.output_buffer_size()?];
    let info = reader.next_frame(&mut buf).ok()?;
    let (w, h) = (info.width as usize, info.height as usize);
    let ch = match info.color_type {
        png::ColorType::Grayscale => 1,
        png::ColorType::GrayscaleAlpha => 2,
        png::ColorType::Rgb => 3,
        png::ColorType::Rgba => 4,
        png::ColorType::Indexed => return None,
    };
    let stride = info.line_size;
    let mut dark = vec![false; w * h];
    for y in 0..h {
        for x in 0..w {
            let p = &buf[y * stride + x * ch..y * stride + x * ch + ch];
            let lum = if ch >= 3 { (u32::from(p[0]) * 3 + u32::from(p[1]) * 6 + u32::from(p[2])) / 10 } else { u32::from(p[0]) };
            let alpha = if ch == 2 {
                p[1]
            } else if ch == 4 {
                p[3]
            } else {
                255
            };
            dark[y * w + x] = alpha > 127 && lum < 128;
        }
    }
    Some((w, h, dark))
}

/// Recover the module matrix: bounding box of dark pixels, module size from the top-left finder (7 modules wide).
pub fn modules(w: usize, h: usize, dark: &[bool]) -> Option<Vec<Vec<bool>>> {
    let (mut x0, mut y0, mut x1, mut y1) = (usize::MAX, usize::MAX, 0, 0);
    for y in 0..h {
        for x in 0..w {
            if dark[y * w + x] {
                x0 = x0.min(x);
                y0 = y0.min(y);
                x1 = x1.max(x);
                y1 = y1.max(y);
            }
        }
    }
    if x0 == usize::MAX {
        return None;
    }
    let mut run = 0;
    while x0 + run <= x1 && dark[y0 * w + x0 + run] {
        run += 1;
    }
    let m = run as f64 / 7.0;
    if m < 1.0 {
        return None;
    }
    let n = (((x1 - x0 + 1) as f64) / m).round() as usize;
    if !(21..=177).contains(&n) {
        return None;
    }
    let ny = (((y1 - y0 + 1) as f64) / m).round() as usize;
    let mut grid = vec![vec![false; n]; ny];
    for (r, row) in grid.iter_mut().enumerate() {
        for (c, cell) in row.iter_mut().enumerate() {
            let x = x0 + ((c as f64 + 0.5) * m) as usize;
            let y = y0 + ((r as f64 + 0.5) * m) as usize;
            *cell = x < w && y < h && dark[y * w + x];
        }
    }
    Some(grid)
}

/// Half-block rendering with a 2-module quiet zone. `ansi`: force black-on-white colours (scannable on dark themes).
pub fn render(grid: &[Vec<bool>], ansi: bool) -> String {
    let q = 2;
    let n = grid.first().map(Vec::len).unwrap_or(0);
    let size_x = n + 2 * q;
    let size_y = grid.len() + 2 * q;
    let at = |r: isize, c: isize| -> bool {
        let (r, c) = (r - q as isize, c - q as isize);
        r >= 0 && c >= 0 && (r as usize) < grid.len() && (c as usize) < n && grid[r as usize][c as usize]
    };
    let mut out = String::new();
    let mut r = 0;
    while r < size_y {
        for c in 0..size_x {
            let (top, bot) = (at(r as isize, c as isize), at(r as isize + 1, c as isize));
            if ansi {
                let fg = if top { "30" } else { "97" };
                let bg = if bot { "40" } else { "107" };
                out.push_str(&format!("\x1b[{fg};{bg}m▀"));
            } else {
                // Plain: light modules drawn, for terminals with dark text on a light background.
                out.push(match (top, bot) {
                    (true, true) => '█',
                    (true, false) => '▀',
                    (false, true) => '▄',
                    (false, false) => ' ',
                });
            }
        }
        if ansi {
            out.push_str("\x1b[0m");
        }
        out.push('\n');
        r += 2;
    }
    out
}

/// The token without a leading "Bearer " (any letter case) or surrounding space.
pub fn strip_bearer(token: &str) -> String {
    let t = token.trim();
    match t.get(..7) {
        Some(p) if p.eq_ignore_ascii_case("bearer ") => t[7..].trim().to_string(),
        _ => t.to_string(),
    }
}

static LAST_APPROVAL: std::sync::Mutex<Option<Value>> = std::sync::Mutex::new(None);

/// Remember the shape (never the values) of an approval frame, for `qr-debug.json`.
pub fn note_approval(msg: &Value) {
    let Some(o) = msg.as_object() else { return };
    let mut shape = serde_json::Map::new();
    for (k, v) in o {
        let d = match v {
            Value::String(t) => json!({
                "string": t.len(),
                "bearerPrefix": t.starts_with("Bearer "),
                "otherPrefix": t.get(..7).map(|p| p.eq_ignore_ascii_case("bearer ") && p != "Bearer ").unwrap_or(false),
                "dots": t.matches('.').count(),
                "edgeSpace": t.trim() != t,
            }),
            Value::Object(m) => json!({"object": m.keys().collect::<Vec<_>>()}),
            other => json!(match other {
                Value::Null => "null",
                Value::Bool(_) => "bool",
                Value::Number(_) => "number",
                _ => "array",
            }),
        };
        shape.insert(k.clone(), d);
    }
    if let Ok(mut g) = LAST_APPROVAL.lock() {
        *g = Some(Value::Object(shape));
    }
}

pub fn last_approval_shape() -> Value {
    LAST_APPROVAL.lock().ok().and_then(|g| g.clone()).unwrap_or(Value::Null)
}

pub struct Approved {
    pub token: String,
    pub client_id: String,
}

/// Run the QR exchange: `show(terminal_art, png_path)` is called for every fresh code. Returns once approved.
pub fn login(url: &str, ansi: bool, timeout: Duration, mut show: impl FnMut(Option<String>, Option<std::path::PathBuf>)) -> Result<Approved> {
    let started = Instant::now();
    let mut ws = Ws::connect(url, Duration::from_secs(15))?;
    let mut last_qr = Instant::now();
    loop {
        if started.elapsed() > timeout {
            ws.close();
            return Err(Error::hinted("Timeout", "QR login timed out", "run `pf login --qr` again"));
        }
        // Ask for a new code every 60 s (the server's TTL is not documented).
        if last_qr.elapsed() > Duration::from_secs(60) {
            last_qr = Instant::now();
            ws.send_text(r#"{"generateQR":true}"#)?;
        }
        let text = match ws.recv(Duration::from_millis(500))? {
            Some(Msg::Text(t)) => t,
            Some(Msg::Binary(b)) => String::from_utf8_lossy(&b).into_owned(),
            None => continue,
        };
        let Ok(msg) = serde_json::from_str::<Value>(&text) else { continue };
        let token = ["authToken", "token"].iter().map(|k| crate::util::s(msg.get(*k))).find(|t| !t.is_empty());
        let id = ["clientId", "clientCode"]
            .iter()
            .map(|k| crate::util::s(msg.get(*k)))
            .find(|t| !t.is_empty())
            .or_else(|| token.as_deref().and_then(client_id_from_jwt));
        // The approval frame can carry an empty qrCodeBase64: check the token first.
        if let (Some(token), Some(id)) = (token, id) {
            note_approval(&msg);
            ws.close();
            if id.contains('@') {
                return Err(Error::other("GuestAccount", "This QR belongs to a guest account; trading login is not available for it."));
            }
            let token = token.trim();
            let token = crate::qr::strip_bearer(token);
            return Ok(Approved { token, client_id: id.to_ascii_uppercase() });
        }
        if msg.get("connectionStatus").and_then(Value::as_str) == Some("CONNECTED") {
            ws.send_text(r#"{"generateQR":true}"#)?;
            last_qr = Instant::now();
            continue;
        }
        let b64 = crate::util::s(msg.get("qrCodeBase64"));
        if b64.is_empty() {
            continue;
        }
        last_qr = Instant::now();
        let b64 = b64.split_once("base64,").map(|(_, b)| b.to_string()).unwrap_or(b64);
        let Some(bytes) = b64_decode(&b64) else { continue };
        let path = std::env::temp_dir().join("pocketful-login-qr.png");
        let saved = std::fs::write(&path, &bytes).ok().map(|_| path);
        let art = decode_png(&bytes).and_then(|(w, h, d)| modules(w, h, &d)).map(|g| render(&g, ansi));
        show(art, saved);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64() {
        assert_eq!(b64_decode("aGVsbG8=").unwrap(), b"hello");
        assert_eq!(b64_decode("aGVsbG8").unwrap(), b"hello");
        assert!(b64_decode("a*b").is_none());
    }

    #[test]
    fn bearer_and_frame_shape() {
        assert_eq!(strip_bearer(" Bearer abc "), "abc");
        assert_eq!(strip_bearer("bearer abc"), "abc");
        assert_eq!(strip_bearer("abc"), "abc");
        note_approval(&json!({"authToken": "Bearer s3cret.part.two", "clientId": "AB12", "twoFAToken": "zz"}));
        let shape = last_approval_shape().to_string();
        assert!(shape.contains("authToken") && shape.contains("\"bearerPrefix\":true"));
        assert!(!shape.contains("s3cret") && !shape.contains("AB12"));
    }

    #[test]
    fn jwt_client_id() {
        // {"clientId":"AB123"}
        let tok = format!("Bearer x.{}.y", "eyJjbGllbnRJZCI6IkFCMTIzIn0");
        assert_eq!(client_id_from_jwt(&tok).as_deref(), Some("AB123"));
    }

    #[test]
    fn grid_recovery() {
        // 21x21 module code at 3 px per module, finder at top-left (7 dark modules on row 0).
        let (n, m) = (21, 3);
        let w = n * m;
        let mut dark = vec![false; w * w];
        let mut set = |r: usize, c: usize| {
            for y in 0..m {
                for x in 0..m {
                    dark[(r * m + y) * w + c * m + x] = true;
                }
            }
        };
        for c in 0..7 {
            set(0, c);
        }
        set(20, 20);
        set(10, 3);
        let g = modules(w, w, &dark).unwrap();
        assert_eq!(g.len(), 21);
        assert!(g[0][6] && !g[0][7] && g[10][3] && g[20][20]);
        assert_eq!(render(&g, false).lines().count(), 13);
    }
}
