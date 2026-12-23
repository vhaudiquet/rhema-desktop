//! The Jadeite palette, ported verbatim from rhema-code's `palette.rs`
//! so the desktop app and the TUI read as one product. The kit's tokens
//! are derived from the same three seeds (ground, text, accent), so
//! kit controls land on the palette too.

use rune::Color;
use rune_kit::{Kit, PaletteSeed};

/// The surface vocabulary, one copy of the TUI's tokens.
#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub struct Theme {
    /// Page canvas.
    pub ground: Color,
    /// Panels and cards.
    pub surface: Color,
    /// The user's chat bubble: surface lifted toward the accent.
    pub bubble: Color,
    /// Popovers, hovered rows.
    pub elevated: Color,
    /// Code blocks, the transcript well.
    pub sunken: Color,
    /// Hairlines.
    pub border: Color,
    /// Dividers that must read.
    pub border_strong: Color,
    /// Body text.
    pub text: Color,
    /// Secondary text.
    pub text2: Color,
    /// Hints only.
    pub text3: Color,
    /// Fills, rules, the mark.
    pub accent: Color,
    /// Accent as text or icon.
    pub accent_text: Color,
    /// Labels ON an accent fill.
    pub on_accent: Color,
    /// A call in flight.
    pub running: Color,
    /// Success.
    pub ok: Color,
    /// Caution.
    pub warn: Color,
    /// A real failure.
    pub error: Color,
    /// Queued, idle, neutral notice.
    pub info: Color,
    /// Selected row or rail fill: accent mixed into the surface.
    pub selection: Color,
    /// Hover over a selected row.
    pub selection_hover: Color,
    /// Hover over an unselected row inside a grouped surface.
    pub row_hover: Color,
    /// Whether this is the dark appearance.
    pub dark: bool,
}

/// The dark Jadeite appearance.
pub fn dark() -> Theme {
    let accent = Color::srgb_u8(0x35, 0xA8, 0x82);
    Theme {
        ground: Color::srgb_u8(0x0F, 0x14, 0x13),
        surface: Color::srgb_u8(0x17, 0x1D, 0x1B),
        bubble: Color::srgb_u8(0x1B, 0x39, 0x31),
        elevated: Color::srgb_u8(0x1F, 0x26, 0x24),
        sunken: Color::srgb_u8(0x0A, 0x0F, 0x0E),
        border: Color::srgb_u8(0x28, 0x31, 0x2E),
        border_strong: Color::srgb_u8(0x3D, 0x48, 0x44),
        text: Color::srgb_u8(0xEE, 0xF3, 0xF1),
        text2: Color::srgb_u8(0xB9, 0xC6, 0xC1),
        text3: Color::srgb_u8(0x87, 0x94, 0x8F),
        accent,
        accent_text: Color::srgb_u8(0x64, 0xC9, 0xA3),
        on_accent: Color::srgb_u8(0x07, 0x11, 0x0D),
        running: Color::srgb_u8(0x64, 0xC9, 0xA3),
        ok: Color::srgb_u8(0x4F, 0xBF, 0x94),
        warn: Color::srgb_u8(0xD9, 0xA6, 0x43),
        error: Color::srgb_u8(0xE4, 0x68, 0x7A),
        info: Color::srgb_u8(0x8F, 0xA6, 0xB8),
        selection: accent.alpha(0.14),
        selection_hover: accent.alpha(0.20),
        row_hover: Color::srgb_u8(0x26, 0x2F, 0x2C),
        dark: true,
    }
}

/// The light Jadeite appearance.
pub fn light() -> Theme {
    let accent = Color::srgb_u8(0x14, 0x6B, 0x4E);
    Theme {
        ground: Color::srgb_u8(0xF8, 0xFA, 0xF9),
        surface: Color::srgb_u8(0xFF, 0xFF, 0xFF),
        bubble: Color::srgb_u8(0xE7, 0xF0, 0xED),
        elevated: Color::srgb_u8(0xFF, 0xFF, 0xFF),
        sunken: Color::srgb_u8(0xEE, 0xF3, 0xF1),
        border: Color::srgb_u8(0xDC, 0xE5, 0xE2),
        border_strong: Color::srgb_u8(0xC3, 0xD2, 0xCD),
        text: Color::srgb_u8(0x10, 0x18, 0x15),
        text2: Color::srgb_u8(0x43, 0x53, 0x4E),
        text3: Color::srgb_u8(0x5F, 0x6D, 0x68),
        accent,
        accent_text: Color::srgb_u8(0x14, 0x6B, 0x4E),
        on_accent: Color::srgb_u8(0xFF, 0xFF, 0xFF),
        running: Color::srgb_u8(0x14, 0x6B, 0x4E),
        ok: Color::srgb_u8(0x14, 0x6B, 0x4E),
        warn: Color::srgb_u8(0x8A, 0x5D, 0x12),
        error: Color::srgb_u8(0xB3, 0x35, 0x4A),
        info: Color::srgb_u8(0x4A, 0x60, 0x70),
        selection: accent.alpha(0.14),
        selection_hover: accent.alpha(0.20),
        row_hover: Color::srgb_u8(0xF1, 0xF6, 0xF4),
        dark: false,
    }
}

pub use rhema_desktop_backend::config::Appearance;

/// The kit's tokens, derived from the palette's three seeds and nudged
/// onto the Jadeite borders and accents.
pub fn kit(theme: Theme) -> Kit {
    let mut k = Kit::from_palette(PaletteSeed {
        bg: theme.ground,
        fg: theme.text,
        accent: theme.accent_text,
    });
    k.c.bg_accent = theme.accent;
    k.c.border_focus = theme.accent_text;
    k
}
