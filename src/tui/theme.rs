//! Colour themes. Every screen styles itself through `Theme`; never hard-code colours in a view.
//! Truecolor RGB values; terminals without truecolor get the nearest 256-colour match from crossterm.

use ratatui::style::{Color, Modifier, Style};

#[derive(Clone, Debug)]
pub struct Theme {
    pub name: &'static str,
    /// Screen background.
    pub bg: Color,
    /// Raised surfaces: panels, modals, header bar.
    pub surface: Color,
    /// Slightly stronger surface: table header rows, input fields.
    pub surface2: Color,
    pub fg: Color,
    /// Secondary text: labels, units, timestamps.
    pub muted: Color,
    /// Tertiary text: separators, disabled.
    pub faint: Color,
    pub border: Color,
    pub border_focus: Color,
    /// Brand accent: active tab, focused title, cursor.
    pub accent: Color,
    /// Text on an accent background.
    pub on_accent: Color,
    /// Selected row background.
    pub selection: Color,
    pub up: Color,
    pub down: Color,
    /// Buy button / buy side (usually = up but may differ).
    pub buy: Color,
    pub sell: Color,
    pub warn: Color,
    pub info: Color,
    /// Background tint for a price that just ticked up / down.
    pub flash_up: Color,
    pub flash_down: Color,
    /// Chart extras: volume bars, grid, indicator lines (cycled).
    pub grid: Color,
    pub series: [Color; 6],
}

const fn rgb(hex: u32) -> Color {
    Color::Rgb((hex >> 16) as u8, (hex >> 8) as u8, hex as u8)
}

impl Theme {
    pub fn base(&self) -> Style {
        Style::new().fg(self.fg).bg(self.bg)
    }
    pub fn muted(&self) -> Style {
        Style::new().fg(self.muted)
    }
    pub fn faint(&self) -> Style {
        Style::new().fg(self.faint)
    }
    pub fn accent(&self) -> Style {
        Style::new().fg(self.accent)
    }
    pub fn bold(&self) -> Style {
        Style::new().fg(self.fg).add_modifier(Modifier::BOLD)
    }
    pub fn up(&self) -> Style {
        Style::new().fg(self.up)
    }
    pub fn down(&self) -> Style {
        Style::new().fg(self.down)
    }
    /// Green for > 0, red for < 0, muted for 0.
    pub fn signed(&self, n: f64) -> Style {
        if n > 0.0 {
            self.up()
        } else if n < 0.0 {
            self.down()
        } else {
            self.muted()
        }
    }
    pub fn side(&self, side: i8) -> Style {
        Style::new().fg(if side > 0 { self.buy } else { self.sell })
    }
    pub fn selected(&self) -> Style {
        Style::new().bg(self.selection).fg(self.fg)
    }
    pub fn header(&self) -> Style {
        Style::new().fg(self.muted).bg(self.surface2).add_modifier(Modifier::BOLD)
    }
    pub fn border(&self, focused: bool) -> Style {
        Style::new().fg(if focused { self.border_focus } else { self.border })
    }
    pub fn is_light(&self) -> bool {
        matches!(self.bg, Color::Rgb(r, g, b) if (r as u32 + g as u32 + b as u32) > 384)
    }

    /// Pocketful brand, dark (default).
    pub fn photon_dark() -> Theme {
        Theme {
            name: "photon-dark",
            bg: rgb(0x0E0F14),
            surface: rgb(0x15161D),
            surface2: rgb(0x1C1E27),
            fg: rgb(0xE6E6EC),
            muted: rgb(0x8E8E9A),
            faint: rgb(0x4A4B57),
            border: rgb(0x2A2C38),
            border_focus: rgb(0x5266EB),
            accent: rgb(0x6E80F5),
            on_accent: rgb(0xFFFFFF),
            selection: rgb(0x232845),
            up: rgb(0x22C55E),
            down: rgb(0xF1414B),
            buy: rgb(0x1BA843),
            sell: rgb(0xE5404A),
            warn: rgb(0xF5A524),
            info: rgb(0x5BA8F5),
            flash_up: rgb(0x0F3320),
            flash_down: rgb(0x3D1418),
            grid: rgb(0x1F2029),
            series: [rgb(0x6E80F5), rgb(0xF5A524), rgb(0x22D3EE), rgb(0xE879F9), rgb(0xA3E635), rgb(0xFB7185)],
        }
    }
    /// Pocketful brand, light (the web app's look).
    pub fn photon_light() -> Theme {
        Theme {
            name: "photon-light",
            bg: rgb(0xFFFFFE),
            surface: rgb(0xF8F8F8),
            surface2: rgb(0xF3F3F5),
            fg: rgb(0x231F20),
            muted: rgb(0x6F6D6E),
            faint: rgb(0xBBBABA),
            border: rgb(0xE3E3EA),
            border_focus: rgb(0x5266EB),
            accent: rgb(0x5266EB),
            on_accent: rgb(0xFFFFFE),
            selection: rgb(0xE8EBFD),
            up: rgb(0x1BA843),
            down: rgb(0xDB3B44),
            buy: rgb(0x1BA843),
            sell: rgb(0xF1414B),
            warn: rgb(0xB7791F),
            info: rgb(0x2563EB),
            flash_up: rgb(0xDDF5E4),
            flash_down: rgb(0xFCE1E3),
            grid: rgb(0xEFEFF3),
            series: [rgb(0x5266EB), rgb(0xF56E28), rgb(0x0891B2), rgb(0xA21CAF), rgb(0x65A30D), rgb(0xE11D48)],
        }
    }
    pub fn midnight() -> Theme {
        Theme {
            name: "midnight",
            bg: rgb(0x000000),
            surface: rgb(0x0A0A0A),
            surface2: rgb(0x141414),
            fg: rgb(0xEDEDED),
            muted: rgb(0x8A8A8A),
            faint: rgb(0x3A3A3A),
            border: rgb(0x262626),
            border_focus: rgb(0xFFB020),
            accent: rgb(0xFFB020),
            on_accent: rgb(0x000000),
            selection: rgb(0x1F1A0D),
            up: rgb(0x00D26A),
            down: rgb(0xFF4D4F),
            buy: rgb(0x00B35A),
            sell: rgb(0xE5383B),
            warn: rgb(0xFFB020),
            info: rgb(0x4DA3FF),
            flash_up: rgb(0x00331A),
            flash_down: rgb(0x3A0D0E),
            grid: rgb(0x141414),
            series: [rgb(0xFFB020), rgb(0x4DA3FF), rgb(0x00D2D3), rgb(0xFF6AD5), rgb(0xB8F35A), rgb(0xFF8A65)],
        }
    }
    pub fn ocean() -> Theme {
        Theme {
            name: "ocean",
            bg: rgb(0x0B1622),
            surface: rgb(0x0F1D2C),
            surface2: rgb(0x142638),
            fg: rgb(0xDCE7F2),
            muted: rgb(0x7F97AD),
            faint: rgb(0x3A5068),
            border: rgb(0x1E3348),
            border_focus: rgb(0x38BDF8),
            accent: rgb(0x38BDF8),
            on_accent: rgb(0x0B1622),
            selection: rgb(0x16334D),
            up: rgb(0x34D399),
            down: rgb(0xF87171),
            buy: rgb(0x10B981),
            sell: rgb(0xEF4444),
            warn: rgb(0xFBBF24),
            info: rgb(0x38BDF8),
            flash_up: rgb(0x0B3328),
            flash_down: rgb(0x3B1620),
            grid: rgb(0x122233),
            series: [rgb(0x38BDF8), rgb(0xFBBF24), rgb(0xA78BFA), rgb(0xF472B6), rgb(0x4ADE80), rgb(0xFB923C)],
        }
    }
    pub fn forest() -> Theme {
        Theme {
            name: "forest",
            bg: rgb(0x0F1410),
            surface: rgb(0x151B16),
            surface2: rgb(0x1B231C),
            fg: rgb(0xE3EBE1),
            muted: rgb(0x8C9A8A),
            faint: rgb(0x435042),
            border: rgb(0x263026),
            border_focus: rgb(0x84CC16),
            accent: rgb(0xA3D977),
            on_accent: rgb(0x0F1410),
            selection: rgb(0x223322),
            up: rgb(0x4ADE80),
            down: rgb(0xF97066),
            buy: rgb(0x22C55E),
            sell: rgb(0xEF4444),
            warn: rgb(0xEAB308),
            info: rgb(0x60A5FA),
            flash_up: rgb(0x123A1E),
            flash_down: rgb(0x3D1715),
            grid: rgb(0x1A211B),
            series: [rgb(0xA3D977), rgb(0xEAB308), rgb(0x60A5FA), rgb(0xF0ABFC), rgb(0x2DD4BF), rgb(0xFB923C)],
        }
    }
    /// No colour beyond bold / reverse: for NO_COLOR, screen readers and monochrome terminals.
    pub fn mono() -> Theme {
        Theme {
            name: "mono",
            bg: Color::Reset,
            surface: Color::Reset,
            surface2: Color::Reset,
            fg: Color::Reset,
            muted: Color::Reset,
            faint: Color::Reset,
            border: Color::Reset,
            border_focus: Color::Reset,
            accent: Color::Reset,
            on_accent: Color::Reset,
            selection: Color::Reset,
            up: Color::Reset,
            down: Color::Reset,
            buy: Color::Reset,
            sell: Color::Reset,
            warn: Color::Reset,
            info: Color::Reset,
            flash_up: Color::Reset,
            flash_down: Color::Reset,
            grid: Color::Reset,
            series: [Color::Reset; 6],
        }
    }

    pub fn all() -> Vec<Theme> {
        vec![Theme::photon_dark(), Theme::photon_light(), Theme::midnight(), Theme::ocean(), Theme::forest(), Theme::mono()]
    }
    pub fn by_name(name: &str) -> Option<Theme> {
        Theme::all().into_iter().find(|t| t.name.eq_ignore_ascii_case(name))
    }
}

impl Default for Theme {
    fn default() -> Self {
        Theme::photon_dark()
    }
}
