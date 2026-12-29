//! Terminal output: colours, Indian number formatting, width-aware tables, key/value blocks, JSON.
//! stdout carries data only (tables, JSON, dry-run plans); notices, hints and progress go to stderr.

use serde::Serialize;
use std::io::{IsTerminal, Write};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Style {
    Bold,
    Dim,
    Red,
    Green,
    Yellow,
    Cyan,
}

impl Style {
    fn codes(self) -> (u8, u8) {
        match self {
            Style::Bold => (1, 22),
            Style::Dim => (2, 22),
            Style::Red => (31, 39),
            Style::Green => (32, 39),
            Style::Yellow => (33, 39),
            Style::Cyan => (36, 39),
        }
    }
}

#[derive(Clone)]
pub struct Out {
    pub json: bool,
    pub color: bool,
    pub err_color: bool,
    pub quiet: bool,
    /// Terminal columns (usize::MAX when stdout is not a TTY).
    pub width: usize,
    pub stdout_tty: bool,
}

impl Out {
    pub fn detect(json: bool, no_color: bool, quiet: bool) -> Out {
        let env_ok = std::env::var_os("NO_COLOR").is_none() && std::env::var("TERM").map(|t| t != "dumb").unwrap_or(true);
        let force = std::env::var("FORCE_COLOR").map(|v| v != "0").unwrap_or(false);
        let stdout_tty = std::io::stdout().is_terminal();
        let width = std::env::var("COLUMNS")
            .ok()
            .and_then(|c| c.parse::<usize>().ok())
            .filter(|c| *c > 20)
            .or_else(|| if stdout_tty { terminal_size::terminal_size().map(|(w, _)| w.0 as usize) } else { None })
            .unwrap_or(if stdout_tty { 120 } else { usize::MAX });
        #[cfg(windows)]
        enable_vt();
        Out {
            json,
            color: !no_color && !json && env_ok && (stdout_tty || force),
            err_color: !no_color && env_ok && (std::io::stderr().is_terminal() || force),
            quiet,
            width,
            stdout_tty,
        }
    }

    pub fn c(&self, st: Style, text: &str) -> String {
        paint(self.color, st, text)
    }
    pub fn ec(&self, st: Style, text: &str) -> String {
        paint(self.err_color, st, text)
    }
    /// Green when > 0, red when < 0.
    pub fn signed(&self, n: f64, text: &str) -> String {
        if n > 0.0 {
            self.c(Style::Green, text)
        } else if n < 0.0 {
            self.c(Style::Red, text)
        } else {
            text.to_string()
        }
    }

    pub fn print(&self, s: &str) {
        let mut o = std::io::stdout().lock();
        let _ = writeln!(o, "{s}");
    }
    pub fn blank(&self) {
        self.print("");
    }
    pub fn json<T: Serialize + ?Sized>(&self, v: &T) {
        let mut o = std::io::stdout().lock();
        let _ = serde_json::to_writer_pretty(&mut o, v);
        let _ = writeln!(o);
    }
    /// One compact JSON line (NDJSON streams); flushed immediately.
    pub fn line<T: Serialize + ?Sized>(&self, v: &T) {
        let mut o = std::io::stdout().lock();
        let _ = serde_json::to_writer(&mut o, v);
        let _ = writeln!(o);
        let _ = o.flush();
    }
    pub fn info(&self, s: &str) {
        if !self.quiet {
            eprintln!("{s}");
        }
    }
    pub fn hint(&self, s: &str) {
        if !self.quiet {
            eprintln!("{}", self.ec(Style::Dim, &format!("hint: {s}")));
        }
    }
    pub fn warn(&self, s: &str) {
        eprintln!("{}", self.ec(Style::Yellow, &format!("warning: {s}")));
    }
    pub fn success(&self, s: &str) {
        if !self.quiet {
            eprintln!("{}{s}", self.ec(Style::Green, "✓ "));
        }
    }

    /// Key / value block; empty values are skipped.
    pub fn kv(&self, rows: &[(&str, String)]) {
        let shown: Vec<_> = rows.iter().filter(|(_, v)| !v.is_empty()).collect();
        let w = shown.iter().map(|(k, _)| k.chars().count()).max().unwrap_or(0);
        for (k, v) in shown {
            self.print(&format!("{}  {v}", self.c(Style::Dim, &format!("{k:<w$}"))));
        }
    }

    pub fn table(&self, t: &Table) {
        if t.rows.is_empty() {
            self.info(t.empty.as_deref().unwrap_or("Nothing to show."));
            return;
        }
        self.print(&t.render(self.width, self.color));
    }
}

fn paint(on: bool, st: Style, text: &str) -> String {
    if !on {
        return text.to_string();
    }
    let (a, b) = st.codes();
    format!("\x1b[{a}m{text}\x1b[{b}m")
}

#[cfg(windows)]
fn enable_vt() {
    // Windows 10+ consoles need ENABLE_VIRTUAL_TERMINAL_PROCESSING for ANSI colours.
    unsafe extern "system" {
        fn GetStdHandle(n: u32) -> *mut core::ffi::c_void;
        fn GetConsoleMode(h: *mut core::ffi::c_void, m: *mut u32) -> i32;
        fn SetConsoleMode(h: *mut core::ffi::c_void, m: u32) -> i32;
    }
    const STD_OUTPUT: u32 = -11i32 as u32;
    const STD_ERROR: u32 = -12i32 as u32;
    for n in [STD_OUTPUT, STD_ERROR] {
        // SAFETY: plain Win32 console calls on the process's own std handles.
        unsafe {
            let h = GetStdHandle(n);
            let mut mode = 0u32;
            if !h.is_null() && GetConsoleMode(h, &mut mode) != 0 {
                SetConsoleMode(h, mode | 0x0004);
            }
        }
    }
}

/// Display width (ANSI stripped).
pub fn visible_len(s: &str) -> usize {
    let mut n = 0;
    let mut esc = false;
    for ch in s.chars() {
        if esc {
            if ch == 'm' {
                esc = false;
            }
            continue;
        }
        if ch == '\x1b' {
            esc = true;
            continue;
        }
        n += 1;
    }
    n
}

/* ---------------------------------------------------------------- tables */

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Align {
    Left,
    Right,
}

pub struct Col {
    pub header: &'static str,
    pub align: Align,
    /// Lower = dropped first on narrow terminals; 9 is never dropped.
    pub priority: u8,
    pub max: Option<usize>,
}

pub fn col(header: &'static str) -> Col {
    Col { header, align: Align::Left, priority: 5, max: None }
}
pub fn rcol(header: &'static str) -> Col {
    Col { header, align: Align::Right, priority: 5, max: None }
}
impl Col {
    pub fn p(mut self, priority: u8) -> Col {
        self.priority = priority;
        self
    }
    pub fn max(mut self, m: usize) -> Col {
        self.max = Some(m);
        self
    }
}

/// A cell: plain text plus an optional colour applied after padding.
#[derive(Clone)]
pub struct Cell {
    pub text: String,
    pub style: Option<Style>,
}
impl From<String> for Cell {
    fn from(text: String) -> Self {
        Cell { text, style: None }
    }
}
impl From<&str> for Cell {
    fn from(text: &str) -> Self {
        Cell { text: text.to_string(), style: None }
    }
}
pub fn styled(text: impl Into<String>, style: Option<Style>) -> Cell {
    Cell { text: text.into(), style }
}
/// Green/red by sign.
pub fn signed_cell(n: f64, text: impl Into<String>) -> Cell {
    let st = if n > 0.0 {
        Some(Style::Green)
    } else if n < 0.0 {
        Some(Style::Red)
    } else {
        None
    };
    styled(text, st)
}

pub struct Table {
    pub cols: Vec<Col>,
    pub rows: Vec<Vec<Cell>>,
    pub empty: Option<String>,
}

impl Table {
    pub fn new(cols: Vec<Col>) -> Table {
        Table { cols, rows: vec![], empty: None }
    }
    pub fn empty(mut self, msg: impl Into<String>) -> Table {
        self.empty = Some(msg.into());
        self
    }
    pub fn push(&mut self, cells: Vec<Cell>) {
        self.rows.push(cells);
    }

    pub fn render(&self, width: usize, color: bool) -> String {
        let cells: Vec<Vec<String>> = self
            .rows
            .iter()
            .map(|r| {
                r.iter()
                    .enumerate()
                    .map(|(i, c)| match self.cols.get(i).and_then(|cc| cc.max) {
                        Some(m) if c.text.chars().count() > m => c.text.chars().take(m - 1).collect::<String>() + "…",
                        _ => c.text.clone(),
                    })
                    .collect()
            })
            .collect();
        let n = self.cols.len();
        let mut widths: Vec<usize> = self.cols.iter().map(|c| c.header.chars().count()).collect();
        for r in &cells {
            for (i, t) in r.iter().enumerate().take(n) {
                widths[i] = widths[i].max(visible_len(t));
            }
        }
        let mut keep = vec![true; n];
        let total = |keep: &[bool]| -> usize { widths.iter().zip(keep).filter(|(_, k)| **k).map(|(w, _)| w + 2).sum::<usize>().saturating_sub(2) };
        while total(&keep) > width {
            let drop = (0..n).filter(|i| keep[*i] && self.cols[*i].priority < 9).min_by_key(|i| self.cols[*i].priority);
            match drop {
                Some(i) => keep[i] = false,
                None => break,
            }
        }
        let pad = |t: &str, w: usize, right: bool| -> String {
            let gap = w.saturating_sub(visible_len(t));
            if right { format!("{}{t}", " ".repeat(gap)) } else { format!("{t}{}", " ".repeat(gap)) }
        };
        let mut lines = Vec::with_capacity(cells.len() + 1);
        let head: Vec<String> =
            (0..n).filter(|i| keep[*i]).map(|i| paint(color, Style::Dim, &pad(self.cols[i].header, widths[i], self.cols[i].align == Align::Right))).collect();
        lines.push(head.join("  ").trim_end().to_string());
        for (ri, r) in cells.iter().enumerate() {
            let line: Vec<String> = (0..n)
                .filter(|i| keep[*i])
                .map(|i| {
                    let t = pad(r.get(i).map(String::as_str).unwrap_or(""), widths[i], self.cols[i].align == Align::Right);
                    match self.rows[ri].get(i).and_then(|c| c.style) {
                        Some(st) => paint(color, st, &t),
                        None => t,
                    }
                })
                .collect();
            lines.push(line.join("  ").trim_end().to_string());
        }
        lines.join("\n")
    }
}

/* ---------------------------------------------------------------- numbers */

/// 1234567.5 -> "12,34,567.50" (Indian grouping).
pub fn money(n: f64, dp: usize) -> String {
    if !n.is_finite() {
        return String::new();
    }
    let neg = n < 0.0;
    let s = format!("{:.*}", dp, n.abs());
    let (int, frac) = match s.split_once('.') {
        Some((a, b)) => (a.to_string(), Some(b.to_string())),
        None => (s.clone(), None),
    };
    let grouped = if int.len() <= 3 {
        int
    } else {
        let (head, last3) = int.split_at(int.len() - 3);
        let mut parts: Vec<String> = Vec::new();
        let hb = head.as_bytes();
        let mut i = hb.len();
        while i > 0 {
            let start = i.saturating_sub(2);
            parts.push(head[start..i].to_string());
            i = start;
        }
        parts.reverse();
        format!("{},{last3}", parts.join(","))
    };
    // No minus sign when the rounded text is all zeros (-0.4 at 0 dp, -0.001 at 2 dp).
    let nonzero = s.chars().any(|c| c.is_ascii_digit() && c != '0');
    let mut out = if neg && nonzero { format!("-{grouped}") } else { grouped };
    if let Some(f) = frac {
        out.push('.');
        out.push_str(&f);
    }
    out
}
pub fn m2(n: f64) -> String {
    money(n, 2)
}
pub fn signed_money(n: f64) -> String {
    if n > 0.0 { format!("+{}", m2(n)) } else { m2(n) }
}
pub fn pct(n: f64) -> String {
    if !n.is_finite() {
        return String::new();
    }
    let body = format!("{n:.2}");
    let body = if body.trim_start_matches('-') == "0.00" { "0.00".to_string() } else { body };
    format!("{}{body}%", if n > 0.0 && body != "0.00" { "+" } else { "" })
}
/// Decimals a tick size needs (min 2).
pub fn tick_dp(tick: f64) -> usize {
    let s = format!("{tick}");
    let d = s.split_once('.').map(|(_, f)| f.trim_end_matches('0').len()).unwrap_or(0);
    d.max(2)
}
pub fn price(n: f64, tick: f64) -> String {
    money(n, tick_dp(tick))
}
/// 1.2 Cr / 34.5 L / 12,345.
pub fn compact(n: f64) -> String {
    let a = n.abs();
    if a >= 1e7 {
        format!("{:.2} Cr", n / 1e7)
    } else if a >= 1e5 {
        format!("{:.2} L", n / 1e5)
    } else {
        money(n, 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn indian_grouping() {
        assert_eq!(money(1234567.5, 2), "12,34,567.50");
        assert_eq!(money(999.0, 0), "999");
        assert_eq!(money(1000.0, 0), "1,000");
        assert_eq!(money(-100000.0, 2), "-1,00,000.00");
        assert_eq!(money(-0.001, 2), "0.00");
        assert_eq!(signed_money(5.0), "+5.00");
        assert_eq!(money(-0.4, 0), "0");
        assert_eq!(money(-0.6, 0), "-1");
        assert_eq!(money(-12.0, 0), "-12");
        assert_eq!(money(0.0, 2), "0.00");
        assert_eq!(money(12345.0, 0), "12,345");
        assert_eq!(money(-1234567.0, 0), "-12,34,567");
    }

    #[test]
    fn pct_has_no_negative_zero() {
        assert_eq!(pct(-0.001), "0.00%");
        assert_eq!(pct(0.001), "0.00%");
        assert_eq!(pct(1.234), "+1.23%");
        assert_eq!(pct(-1.234), "-1.23%");
    }

    #[test]
    fn tick_decimals() {
        assert_eq!(tick_dp(0.05), 2);
        assert_eq!(tick_dp(0.0025), 4);
        assert_eq!(tick_dp(1.0), 2);
    }

    #[test]
    fn table_drops_low_priority_columns() {
        let mut t = Table::new(vec![col("A").p(9), col("LONGCOLUMN").p(1)]);
        t.push(vec!["x".into(), "yyyyyyyyyyyy".into()]);
        let s = t.render(5, false);
        assert!(!s.contains("LONGCOLUMN"));
        assert!(s.contains('x'));
    }
}
