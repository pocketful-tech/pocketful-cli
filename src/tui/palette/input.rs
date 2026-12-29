//! A one-line text field with a cursor, optional masking, and wiping of secrets. Shared by the palette and sign-in.

use crate::tui::theme::Theme;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::style::{Modifier, Style};
use ratatui::text::Span;

/// Overwrite a string's bytes with zeros before it is freed.
pub fn wipe(s: &mut String) {
    let mut bytes = std::mem::take(s).into_bytes();
    for b in bytes.iter_mut() {
        *b = 0;
    }
    std::hint::black_box(&bytes);
}

#[derive(Default)]
pub struct Input {
    text: String,
    /// Cursor position in characters.
    cur: usize,
    mask: bool,
}

impl Drop for Input {
    fn drop(&mut self) {
        wipe(&mut self.text);
    }
}

impl Input {
    pub fn new() -> Input {
        Input::default()
    }
    pub fn masked() -> Input {
        Input { text: String::new(), cur: 0, mask: true }
    }
    pub fn value(&self) -> &str {
        &self.text
    }
    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }
    pub fn len(&self) -> usize {
        self.text.chars().count()
    }
    pub fn set(&mut self, v: &str) {
        wipe(&mut self.text);
        self.text = v.to_string();
        self.cur = self.len();
    }
    /// Take the value out (the field is left empty). The caller owns the secret and should `wipe` it.
    pub fn take(&mut self) -> String {
        self.cur = 0;
        std::mem::take(&mut self.text)
    }
    pub fn clear(&mut self) {
        wipe(&mut self.text);
        self.cur = 0;
    }
    fn byte(&self, ci: usize) -> usize {
        self.text.char_indices().nth(ci).map(|(b, _)| b).unwrap_or(self.text.len())
    }
    pub fn insert(&mut self, c: char) {
        let b = self.byte(self.cur);
        self.text.insert(b, c);
        self.cur += 1;
    }
    pub fn backspace(&mut self) {
        if self.cur > 0 {
            let b = self.byte(self.cur - 1);
            self.text.remove(b);
            self.cur -= 1;
        }
    }
    pub fn delete(&mut self) {
        if self.cur < self.len() {
            let b = self.byte(self.cur);
            self.text.remove(b);
        }
    }
    pub fn kill_word(&mut self) {
        while self.cur > 0 && self.char_at(self.cur - 1) == Some(' ') {
            self.backspace();
        }
        while self.cur > 0 && self.char_at(self.cur - 1) != Some(' ') {
            self.backspace();
        }
    }
    fn char_at(&self, ci: usize) -> Option<char> {
        self.text.chars().nth(ci)
    }

    /// Edit with a key. Returns true when the key was an editing key.
    pub fn handle(&mut self, key: KeyEvent) -> bool {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        match key.code {
            KeyCode::Char('u') if ctrl => self.clear(),
            KeyCode::Char('w') if ctrl => self.kill_word(),
            KeyCode::Char('a') if ctrl => self.cur = 0,
            KeyCode::Char('e') if ctrl => self.cur = self.len(),
            KeyCode::Char(c) if !ctrl && !alt => self.insert(c),
            KeyCode::Backspace => self.backspace(),
            KeyCode::Delete => self.delete(),
            KeyCode::Left => self.cur = self.cur.saturating_sub(1),
            KeyCode::Right => self.cur = (self.cur + 1).min(self.len()),
            KeyCode::Home => self.cur = 0,
            KeyCode::End => self.cur = self.len(),
            _ => return false,
        }
        true
    }

    /// Spans exactly `width` cells wide: the text (scrolled to keep the cursor visible), a block cursor when focused,
    /// or the placeholder when empty.
    pub fn spans(&self, width: usize, t: &Theme, focused: bool, placeholder: &str) -> Vec<Span<'static>> {
        let width = width.max(1);
        let cursor = Style::new().fg(t.bg).bg(t.accent);
        let text_style = Style::new().fg(t.fg);
        if self.text.is_empty() {
            let mut v = vec![];
            let mut ph = placeholder.chars().take(width);
            let first = ph.next();
            let rest: String = ph.collect();
            let used = first.map(|_| 1).unwrap_or(0) + rest.chars().count();
            if focused {
                v.push(Span::styled(first.map(String::from).unwrap_or_else(|| " ".into()), cursor));
            } else if let Some(f) = first {
                v.push(Span::styled(f.to_string(), t.faint()));
            }
            if !rest.is_empty() {
                v.push(Span::styled(rest, t.faint()));
            }
            v.push(Span::raw(" ".repeat(width.saturating_sub(used.max(1)))));
            return v;
        }
        let chars: Vec<char> = self.text.chars().map(|c| if self.mask { '•' } else { c }).collect();
        let start = if self.cur >= width { self.cur + 1 - width } else { 0 };
        let end = (start + width).min(chars.len());
        let mut v = vec![];
        let shown: Vec<char> = chars[start.min(chars.len())..end].to_vec();
        let at = self.cur.saturating_sub(start);
        let pre: String = shown.iter().take(at).collect();
        if !pre.is_empty() {
            v.push(Span::styled(pre, text_style));
        }
        let mut used = at.min(shown.len());
        if focused {
            let c = shown.get(at).copied().unwrap_or(' ');
            v.push(Span::styled(c.to_string(), cursor.add_modifier(Modifier::BOLD)));
            used += 1;
            if at < shown.len() {
                let post: String = shown.iter().skip(at + 1).collect();
                used += post.chars().count();
                v.push(Span::styled(post, text_style));
            }
        } else {
            let post: String = shown.iter().skip(at).collect();
            used += post.chars().count();
            v.push(Span::styled(post, text_style));
        }
        v.push(Span::raw(" ".repeat(width.saturating_sub(used))));
        v
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(c: KeyCode) -> KeyEvent {
        KeyEvent::new(c, KeyModifiers::NONE)
    }

    #[test]
    fn edits() {
        let mut i = Input::new();
        for c in "nifty".chars() {
            i.handle(key(KeyCode::Char(c)));
        }
        assert_eq!(i.value(), "nifty");
        i.handle(key(KeyCode::Left));
        i.handle(key(KeyCode::Backspace));
        assert_eq!(i.value(), "nify");
        i.handle(key(KeyCode::Char('t')));
        assert_eq!(i.value(), "nifty");
        i.handle(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL));
        assert!(i.is_empty());
        i.set("tata motors");
        i.handle(KeyEvent::new(KeyCode::Char('w'), KeyModifiers::CONTROL));
        assert_eq!(i.value(), "tata ");
    }

    #[test]
    fn masked_and_width() {
        let mut i = Input::masked();
        i.set("secret");
        let s: String = i.spans(10, &Theme::default(), true, "").iter().map(|s| s.content.to_string()).collect();
        assert_eq!(s.chars().count(), 10);
        assert!(!s.contains("secret") && s.starts_with("••••••"));
        let mut long = Input::new();
        long.set(&"x".repeat(50));
        let s: String = long.spans(8, &Theme::default(), true, "").iter().map(|s| s.content.to_string()).collect();
        assert_eq!(s.chars().count(), 8);
    }

    #[test]
    fn wipes() {
        let mut s = String::from("abc");
        wipe(&mut s);
        assert!(s.is_empty());
    }
}
