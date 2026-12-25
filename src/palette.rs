//! The desktop's color palettes: every theme from rhema-code's
//! `palette.rs`, carried to the window's token vocabulary. The default
//! is the Rhema palette (Jadeite); the others restyle the same slots.
//! Each palette has a dark and a light appearance. The values come from
//! rhema-code so the desktop app and the TUI read as one product.
//!
//! The desktop adds four tokens the TUI derives elsewhere: the prompt
//! bubble, two selection fills, and the row hover. They follow the TUI's
//! own formulas (a lift toward the accent, then translucent accent), so
//! a palette change moves them along with the base tokens.

mod hct;
mod m3;

use rune::Color;
use rune_kit::{Kit, PaletteSeed};

pub use rhema_desktop_backend::config::Appearance;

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

/// The shared palette tokens, one copy of rhema-code's `Theme`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Tokens {
    pub ground: Color,
    pub surface: Color,
    pub elevated: Color,
    pub sunken: Color,
    pub border: Color,
    pub border_strong: Color,
    pub text: Color,
    pub text2: Color,
    pub text3: Color,
    pub accent: Color,
    pub accent_text: Color,
    pub on_accent: Color,
    pub running: Color,
    pub ok: Color,
    pub warn: Color,
    pub error: Color,
    pub info: Color,
}

/// How much of the accent the prompt bubble carries, in percent: the
/// same tint rhema-code's prompt fill uses.
const PROMPT_TINT: u32 = 10;

/// How far the row hover lifts or lowers the surface toward the text
/// ink, in percent.
const ROW_HOVER_TINT: u32 = 6;

/// Mixes `percent` of `tint` into `base` in sRGB bytes, matching
/// rhema-code's own prompt-fill math.
fn mix_srgb(base: Color, tint: Color, percent: u32) -> Color {
    fn byte(linear: f32) -> u8 {
        let c = linear.clamp(0.0, 1.0);
        let encoded = if c <= 0.003_130_8 {
            12.92 * c
        } else {
            1.055 * c.powf(1.0 / 2.4) - 0.055
        };
        (encoded * 255.0).round() as u8
    }
    let channel = |base: u8, tint: u8| {
        ((u32::from(base) * (100 - percent) + u32::from(tint) * percent) / 100) as u8
    };
    Color::srgb_u8(
        channel(byte(base.r), byte(tint.r)),
        channel(byte(base.g), byte(tint.g)),
        channel(byte(base.b), byte(tint.b)),
    )
}

/// Builds the desktop theme from the shared tokens. `extras` carries the
/// Rhema palette's hand-tuned bubble and row hover, kept from the
/// desktop's first port so the default look stays exact; the other
/// palettes derive both from the tokens.
fn finish(tokens: Tokens, kind: Appearance, extras: Option<(Color, Color)>) -> Theme {
    let (bubble, row_hover) = extras.unwrap_or((
        mix_srgb(tokens.elevated, tokens.accent, PROMPT_TINT),
        mix_srgb(tokens.surface, tokens.text, ROW_HOVER_TINT),
    ));
    Theme {
        ground: tokens.ground,
        surface: tokens.surface,
        bubble,
        elevated: tokens.elevated,
        sunken: tokens.sunken,
        border: tokens.border,
        border_strong: tokens.border_strong,
        text: tokens.text,
        text2: tokens.text2,
        text3: tokens.text3,
        accent: tokens.accent,
        accent_text: tokens.accent_text,
        on_accent: tokens.on_accent,
        running: tokens.running,
        ok: tokens.ok,
        warn: tokens.warn,
        error: tokens.error,
        info: tokens.info,
        selection: tokens.accent.alpha(0.14),
        selection_hover: tokens.accent.alpha(0.20),
        row_hover,
        dark: kind == Appearance::Dark,
    }
}

/// The Rhema palette's hand-tuned desktop-only tokens, kept from the
/// desktop's first port so the default look stays exact.
fn rhema_extras(kind: Appearance) -> Option<(Color, Color)> {
    match kind {
        Appearance::Dark => Some((
            Color::srgb_u8(0x1B, 0x39, 0x31),
            Color::srgb_u8(0x26, 0x2F, 0x2C),
        )),
        Appearance::Light => Some((
            Color::srgb_u8(0xE7, 0xF0, 0xED),
            Color::srgb_u8(0xF1, 0xF6, 0xF4),
        )),
    }
}

/// The Rhema palette in `kind`.
fn rhema_theme(kind: Appearance) -> Theme {
    let tokens = match kind {
        Appearance::Dark => rhema_dark(),
        Appearance::Light => rhema_light(),
    };
    finish(tokens, kind, rhema_extras(kind))
}

/// The dark Rhema appearance: the default.
fn rhema_dark() -> Tokens {
    Tokens {
        ground: Color::srgb_u8(0x0F, 0x14, 0x13),
        surface: Color::srgb_u8(0x17, 0x1D, 0x1B),
        elevated: Color::srgb_u8(0x1F, 0x26, 0x24),
        sunken: Color::srgb_u8(0x0A, 0x0F, 0x0E),
        border: Color::srgb_u8(0x28, 0x31, 0x2E),
        border_strong: Color::srgb_u8(0x3D, 0x48, 0x44),
        text: Color::srgb_u8(0xEE, 0xF3, 0xF1),
        text2: Color::srgb_u8(0xB9, 0xC6, 0xC1),
        text3: Color::srgb_u8(0x87, 0x94, 0x8F),
        accent: Color::srgb_u8(0x35, 0xA8, 0x82),
        accent_text: Color::srgb_u8(0x64, 0xC9, 0xA3),
        on_accent: Color::srgb_u8(0x07, 0x11, 0x0D),
        running: Color::srgb_u8(0x64, 0xC9, 0xA3),
        ok: Color::srgb_u8(0x4F, 0xBF, 0x94),
        warn: Color::srgb_u8(0xD9, 0xA6, 0x43),
        error: Color::srgb_u8(0xE4, 0x68, 0x7A),
        info: Color::srgb_u8(0x8F, 0xA6, 0xB8),
    }
}

/// The light Rhema appearance, for light-terminal users.
fn rhema_light() -> Tokens {
    Tokens {
        ground: Color::srgb_u8(0xF8, 0xFA, 0xF9),
        surface: Color::srgb_u8(0xFF, 0xFF, 0xFF),
        elevated: Color::srgb_u8(0xFF, 0xFF, 0xFF),
        sunken: Color::srgb_u8(0xEE, 0xF3, 0xF1),
        border: Color::srgb_u8(0xDC, 0xE5, 0xE2),
        border_strong: Color::srgb_u8(0xC3, 0xD2, 0xCD),
        text: Color::srgb_u8(0x10, 0x18, 0x15),
        text2: Color::srgb_u8(0x43, 0x53, 0x4E),
        text3: Color::srgb_u8(0x5F, 0x6D, 0x68),
        accent: Color::srgb_u8(0x14, 0x6B, 0x4E),
        accent_text: Color::srgb_u8(0x14, 0x6B, 0x4E),
        on_accent: Color::srgb_u8(0xFF, 0xFF, 0xFF),
        running: Color::srgb_u8(0x14, 0x6B, 0x4E),
        ok: Color::srgb_u8(0x14, 0x6B, 0x4E),
        warn: Color::srgb_u8(0x8A, 0x5D, 0x12),
        error: Color::srgb_u8(0xB3, 0x35, 0x4A),
        info: Color::srgb_u8(0x4A, 0x60, 0x70),
    }
}

/// The dark Aquamarine appearance: the jade tint pushed toward the
/// aqua-cyan side of the hue, with the accent a true aquamarine.
fn aquamarine_dark() -> Tokens {
    Tokens {
        ground: Color::srgb_u8(0x0C, 0x15, 0x18),
        surface: Color::srgb_u8(0x12, 0x20, 0x23),
        elevated: Color::srgb_u8(0x19, 0x2A, 0x2E),
        sunken: Color::srgb_u8(0x07, 0x10, 0x13),
        border: Color::srgb_u8(0x23, 0x3A, 0x3F),
        border_strong: Color::srgb_u8(0x38, 0x54, 0x5A),
        text: Color::srgb_u8(0xED, 0xF5, 0xF4),
        text2: Color::srgb_u8(0xB6, 0xCB, 0xCB),
        text3: Color::srgb_u8(0x7F, 0x98, 0x9A),
        accent: Color::srgb_u8(0x2E, 0x9E, 0x96),
        accent_text: Color::srgb_u8(0x7C, 0xD9, 0xCB),
        on_accent: Color::srgb_u8(0x04, 0x12, 0x0F),
        running: Color::srgb_u8(0x7C, 0xD9, 0xCB),
        ok: Color::srgb_u8(0x55, 0xC6, 0x95),
        warn: Color::srgb_u8(0xD9, 0xA6, 0x43),
        error: Color::srgb_u8(0xE4, 0x68, 0x7A),
        info: Color::srgb_u8(0x8F, 0xA6, 0xB8),
    }
}

/// The light Aquamarine appearance.
fn aquamarine_light() -> Tokens {
    Tokens {
        ground: Color::srgb_u8(0xF4, 0xFA, 0xF9),
        surface: Color::srgb_u8(0xFF, 0xFF, 0xFF),
        elevated: Color::srgb_u8(0xFF, 0xFF, 0xFF),
        sunken: Color::srgb_u8(0xE4, 0xF0, 0xEE),
        border: Color::srgb_u8(0xD5, 0xE4, 0xE2),
        border_strong: Color::srgb_u8(0xB7, 0xCF, 0xCC),
        text: Color::srgb_u8(0x0C, 0x19, 0x1B),
        text2: Color::srgb_u8(0x3E, 0x55, 0x58),
        text3: Color::srgb_u8(0x5A, 0x70, 0x73),
        accent: Color::srgb_u8(0x0E, 0x6B, 0x63),
        accent_text: Color::srgb_u8(0x0E, 0x6B, 0x63),
        on_accent: Color::srgb_u8(0xFF, 0xFF, 0xFF),
        running: Color::srgb_u8(0x0E, 0x6B, 0x63),
        ok: Color::srgb_u8(0x14, 0x6B, 0x4E),
        warn: Color::srgb_u8(0x8A, 0x5D, 0x12),
        error: Color::srgb_u8(0xB3, 0x35, 0x4A),
        info: Color::srgb_u8(0x4A, 0x60, 0x70),
    }
}

/// The dark Black-and-white appearance: grayscale only, hue nowhere.
/// The status set carries meaning by luminance alone, a deliberate
/// trade for a palette that promises zero color.
fn black_white_dark() -> Tokens {
    Tokens {
        ground: Color::srgb_u8(0x0A, 0x0A, 0x0A),
        surface: Color::srgb_u8(0x15, 0x15, 0x15),
        elevated: Color::srgb_u8(0x1F, 0x1F, 0x1F),
        sunken: Color::srgb_u8(0x04, 0x04, 0x04),
        border: Color::srgb_u8(0x27, 0x27, 0x27),
        border_strong: Color::srgb_u8(0x41, 0x41, 0x41),
        text: Color::srgb_u8(0xF5, 0xF5, 0xF5),
        text2: Color::srgb_u8(0xB3, 0xB3, 0xB3),
        text3: Color::srgb_u8(0x7A, 0x7A, 0x7A),
        accent: Color::srgb_u8(0xF5, 0xF5, 0xF5),
        accent_text: Color::srgb_u8(0xF5, 0xF5, 0xF5),
        on_accent: Color::srgb_u8(0x0A, 0x0A, 0x0A),
        running: Color::srgb_u8(0xF5, 0xF5, 0xF5),
        ok: Color::srgb_u8(0xC9, 0xC9, 0xC9),
        warn: Color::srgb_u8(0x96, 0x96, 0x96),
        error: Color::srgb_u8(0xFF, 0xFF, 0xFF),
        info: Color::srgb_u8(0xB3, 0xB3, 0xB3),
    }
}

/// The light Black-and-white appearance.
fn black_white_light() -> Tokens {
    Tokens {
        ground: Color::srgb_u8(0xFA, 0xFA, 0xFA),
        surface: Color::srgb_u8(0xFF, 0xFF, 0xFF),
        elevated: Color::srgb_u8(0xFF, 0xFF, 0xFF),
        sunken: Color::srgb_u8(0xEC, 0xEC, 0xEC),
        border: Color::srgb_u8(0xDF, 0xDF, 0xDF),
        border_strong: Color::srgb_u8(0xC4, 0xC4, 0xC4),
        text: Color::srgb_u8(0x0D, 0x0D, 0x0D),
        text2: Color::srgb_u8(0x4A, 0x4A, 0x4A),
        text3: Color::srgb_u8(0x67, 0x67, 0x67),
        accent: Color::srgb_u8(0x0D, 0x0D, 0x0D),
        accent_text: Color::srgb_u8(0x0D, 0x0D, 0x0D),
        on_accent: Color::srgb_u8(0xFF, 0xFF, 0xFF),
        running: Color::srgb_u8(0x0D, 0x0D, 0x0D),
        ok: Color::srgb_u8(0x3D, 0x3D, 0x3D),
        warn: Color::srgb_u8(0x6F, 0x6F, 0x6F),
        error: Color::srgb_u8(0x00, 0x00, 0x00),
        info: Color::srgb_u8(0x4A, 0x4A, 0x4A),
    }
}

/// The dark Dracula appearance: the official palette, mapped onto the
/// token slots (purple accent, pink in flight, cyan notices).
fn dracula_dark() -> Tokens {
    Tokens {
        ground: Color::srgb_u8(0x21, 0x22, 0x2C),
        surface: Color::srgb_u8(0x28, 0x2A, 0x36),
        elevated: Color::srgb_u8(0x34, 0x37, 0x46),
        sunken: Color::srgb_u8(0x19, 0x1A, 0x21),
        border: Color::srgb_u8(0x44, 0x47, 0x5A),
        border_strong: Color::srgb_u8(0x62, 0x72, 0xA4),
        text: Color::srgb_u8(0xF8, 0xF8, 0xF2),
        text2: Color::srgb_u8(0xA3, 0xA9, 0xC9),
        text3: Color::srgb_u8(0x62, 0x72, 0xA4),
        accent: Color::srgb_u8(0xBD, 0x93, 0xF9),
        accent_text: Color::srgb_u8(0xBD, 0x93, 0xF9),
        on_accent: Color::srgb_u8(0x21, 0x22, 0x2C),
        running: Color::srgb_u8(0xFF, 0x79, 0xC6),
        ok: Color::srgb_u8(0x50, 0xFA, 0x7B),
        warn: Color::srgb_u8(0xFF, 0xB8, 0x6C),
        error: Color::srgb_u8(0xFF, 0x55, 0x55),
        info: Color::srgb_u8(0x8B, 0xE9, 0xFD),
    }
}

/// The light Dracula appearance. Dracula ships no official light
/// variant; these keep the official hues, darkened where text-level
/// contrast on a near-white ground demands it.
fn dracula_light() -> Tokens {
    Tokens {
        ground: Color::srgb_u8(0xF7, 0xF7, 0xF1),
        surface: Color::srgb_u8(0xFF, 0xFF, 0xFF),
        elevated: Color::srgb_u8(0xFF, 0xFF, 0xFF),
        sunken: Color::srgb_u8(0xEB, 0xEB, 0xE4),
        border: Color::srgb_u8(0xDB, 0xDC, 0xE5),
        border_strong: Color::srgb_u8(0xB4, 0xB9, 0xD4),
        text: Color::srgb_u8(0x21, 0x22, 0x2C),
        text2: Color::srgb_u8(0x4C, 0x51, 0x70),
        text3: Color::srgb_u8(0x62, 0x72, 0xA4),
        accent: Color::srgb_u8(0x68, 0x42, 0xB8),
        accent_text: Color::srgb_u8(0x68, 0x42, 0xB8),
        on_accent: Color::srgb_u8(0xFF, 0xFF, 0xFF),
        running: Color::srgb_u8(0xC4, 0x2B, 0x93),
        ok: Color::srgb_u8(0x18, 0x99, 0x4E),
        warn: Color::srgb_u8(0xA1, 0x5E, 0x08),
        error: Color::srgb_u8(0xD3, 0x25, 0x41),
        info: Color::srgb_u8(0x0E, 0x7D, 0x95),
    }
}

/// The Catppuccin Frappé appearance: the official flavor hexes in the
/// style guide's roles.
fn catppuccin_frappe() -> Tokens {
    Tokens {
        ground: Color::srgb_u8(0x30, 0x34, 0x46),
        surface: Color::srgb_u8(0x29, 0x2C, 0x3C),
        elevated: Color::srgb_u8(0x41, 0x45, 0x59),
        sunken: Color::srgb_u8(0x23, 0x26, 0x34),
        border: Color::srgb_u8(0x51, 0x57, 0x6D),
        border_strong: Color::srgb_u8(0x73, 0x79, 0x94),
        text: Color::srgb_u8(0xC6, 0xD0, 0xF5),
        text2: Color::srgb_u8(0xA5, 0xAD, 0xCE),
        text3: Color::srgb_u8(0x83, 0x8B, 0xA7),
        accent: Color::srgb_u8(0x8C, 0xAA, 0xEE),
        accent_text: Color::srgb_u8(0x8C, 0xAA, 0xEE),
        on_accent: Color::srgb_u8(0x30, 0x34, 0x46),
        running: Color::srgb_u8(0x8C, 0xAA, 0xEE),
        ok: Color::srgb_u8(0xA6, 0xD1, 0x89),
        warn: Color::srgb_u8(0xE5, 0xC8, 0x90),
        error: Color::srgb_u8(0xE7, 0x82, 0x84),
        info: Color::srgb_u8(0x85, 0xC1, 0xDC),
    }
}

/// The Catppuccin Macchiato appearance: the official flavor hexes in
/// the style guide's roles.
fn catppuccin_macchiato() -> Tokens {
    Tokens {
        ground: Color::srgb_u8(0x24, 0x27, 0x3A),
        surface: Color::srgb_u8(0x1E, 0x20, 0x30),
        elevated: Color::srgb_u8(0x36, 0x3A, 0x4F),
        sunken: Color::srgb_u8(0x18, 0x19, 0x26),
        border: Color::srgb_u8(0x49, 0x4D, 0x64),
        border_strong: Color::srgb_u8(0x6E, 0x73, 0x8D),
        text: Color::srgb_u8(0xCA, 0xD3, 0xF5),
        text2: Color::srgb_u8(0xA5, 0xAD, 0xCB),
        text3: Color::srgb_u8(0x80, 0x87, 0xA2),
        accent: Color::srgb_u8(0x8A, 0xAD, 0xF4),
        accent_text: Color::srgb_u8(0x8A, 0xAD, 0xF4),
        on_accent: Color::srgb_u8(0x24, 0x27, 0x3A),
        running: Color::srgb_u8(0x8A, 0xAD, 0xF4),
        ok: Color::srgb_u8(0xA6, 0xDA, 0x95),
        warn: Color::srgb_u8(0xEE, 0xD4, 0x9F),
        error: Color::srgb_u8(0xED, 0x87, 0x96),
        info: Color::srgb_u8(0x7D, 0xC4, 0xE4),
    }
}

/// The Catppuccin Mocha appearance: the official flavor hexes in the
/// style guide's roles.
fn catppuccin_mocha() -> Tokens {
    Tokens {
        ground: Color::srgb_u8(0x1E, 0x1E, 0x2E),
        surface: Color::srgb_u8(0x18, 0x18, 0x25),
        elevated: Color::srgb_u8(0x31, 0x32, 0x44),
        sunken: Color::srgb_u8(0x11, 0x11, 0x1B),
        border: Color::srgb_u8(0x45, 0x47, 0x5A),
        border_strong: Color::srgb_u8(0x6C, 0x70, 0x86),
        text: Color::srgb_u8(0xCD, 0xD6, 0xF4),
        text2: Color::srgb_u8(0xA6, 0xAD, 0xC8),
        text3: Color::srgb_u8(0x7F, 0x84, 0x9C),
        accent: Color::srgb_u8(0x89, 0xB4, 0xFA),
        accent_text: Color::srgb_u8(0x89, 0xB4, 0xFA),
        on_accent: Color::srgb_u8(0x1E, 0x1E, 0x2E),
        running: Color::srgb_u8(0x89, 0xB4, 0xFA),
        ok: Color::srgb_u8(0xA6, 0xE3, 0xA1),
        warn: Color::srgb_u8(0xF9, 0xE2, 0xAF),
        error: Color::srgb_u8(0xF3, 0x8B, 0xA8),
        info: Color::srgb_u8(0x74, 0xC7, 0xEC),
    }
}

/// The Catppuccin Latte appearance: the light side of every Catppuccin
/// palette here. The style guide's roles apply as on the dark flavors,
/// with three documented deviations where the official Latte hexes sit
/// under the contrast floors this crate enforces ("legibility always
/// comes first", the guide's own escape hatch): hints read overlay2
/// rather than overlay1 (2.8:1 on base), and the green/yellow/sapphire
/// status accents are darkened just past 3:1 (#35911F, #A1720F,
/// #147A8C). The guide's "on accent: base" lands at 4.3:1 on blue, so
/// the label reads white like the other light sides.
fn catppuccin_latte() -> Tokens {
    Tokens {
        ground: Color::srgb_u8(0xEF, 0xF1, 0xF5),
        surface: Color::srgb_u8(0xE6, 0xE9, 0xEF),
        elevated: Color::srgb_u8(0xCC, 0xD0, 0xDA),
        sunken: Color::srgb_u8(0xDC, 0xE0, 0xE8),
        border: Color::srgb_u8(0xBC, 0xC0, 0xCC),
        border_strong: Color::srgb_u8(0x9C, 0xA0, 0xB0),
        text: Color::srgb_u8(0x4C, 0x4F, 0x69),
        text2: Color::srgb_u8(0x6C, 0x6F, 0x85),
        text3: Color::srgb_u8(0x7C, 0x7F, 0x93),
        accent: Color::srgb_u8(0x1E, 0x66, 0xF5),
        accent_text: Color::srgb_u8(0x1E, 0x66, 0xF5),
        on_accent: Color::srgb_u8(0xFF, 0xFF, 0xFF),
        running: Color::srgb_u8(0x1E, 0x66, 0xF5),
        ok: Color::srgb_u8(0x35, 0x91, 0x1F),
        warn: Color::srgb_u8(0xA1, 0x72, 0x0F),
        error: Color::srgb_u8(0xD2, 0x0F, 0x39),
        info: Color::srgb_u8(0x14, 0x7A, 0x8C),
    }
}

/// The Nord appearance: the official sixteen colors in the roles the
/// Nord docs assign, polar night for the grounds, snow storm for the
/// type ladder, frost for the accent, aurora for the status set. The
/// well (#262B38) and the strong divider (#7B88A1, the muted tone from
/// Nord's own site) fill slots the sixteen do not name.
fn nord_dark() -> Tokens {
    Tokens {
        ground: Color::srgb_u8(0x2E, 0x34, 0x40),
        surface: Color::srgb_u8(0x3B, 0x42, 0x52),
        elevated: Color::srgb_u8(0x43, 0x4C, 0x5E),
        sunken: Color::srgb_u8(0x26, 0x2B, 0x38),
        border: Color::srgb_u8(0x4C, 0x56, 0x6A),
        border_strong: Color::srgb_u8(0x7B, 0x88, 0xA1),
        text: Color::srgb_u8(0xEC, 0xEF, 0xF4),
        text2: Color::srgb_u8(0xD8, 0xDE, 0xE9),
        text3: Color::srgb_u8(0x7B, 0x88, 0xA1),
        accent: Color::srgb_u8(0x88, 0xC0, 0xD0),
        accent_text: Color::srgb_u8(0x88, 0xC0, 0xD0),
        on_accent: Color::srgb_u8(0x2E, 0x34, 0x40),
        running: Color::srgb_u8(0x88, 0xC0, 0xD0),
        ok: Color::srgb_u8(0xA3, 0xBE, 0x8C),
        warn: Color::srgb_u8(0xEB, 0xCB, 0x8B),
        error: Color::srgb_u8(0xBF, 0x61, 0x6A),
        info: Color::srgb_u8(0x81, 0xA1, 0xC1),
    }
}

/// The light Nord appearance. Nord ships one dark palette; these keep
/// the hue families, snow storm grounds, a deepened frost accent, and
/// darkened aurora status colors, since the pastels cannot sit on a
/// light ground, and reuse the muted tones (#6D7A96, #F2F4F8) from
/// Nord's own light pages.
fn nord_light() -> Tokens {
    Tokens {
        ground: Color::srgb_u8(0xEC, 0xEF, 0xF4),
        surface: Color::srgb_u8(0xF2, 0xF4, 0xF8),
        elevated: Color::srgb_u8(0xFF, 0xFF, 0xFF),
        sunken: Color::srgb_u8(0xE5, 0xE9, 0xF0),
        border: Color::srgb_u8(0xD8, 0xDE, 0xE9),
        border_strong: Color::srgb_u8(0xB9, 0xC4, 0xD1),
        text: Color::srgb_u8(0x2E, 0x34, 0x40),
        text2: Color::srgb_u8(0x4C, 0x56, 0x6A),
        text3: Color::srgb_u8(0x6D, 0x7A, 0x96),
        accent: Color::srgb_u8(0x4C, 0x6A, 0x94),
        accent_text: Color::srgb_u8(0x4C, 0x6A, 0x94),
        on_accent: Color::srgb_u8(0xFF, 0xFF, 0xFF),
        running: Color::srgb_u8(0x4C, 0x6A, 0x94),
        ok: Color::srgb_u8(0x58, 0x7E, 0x3B),
        warn: Color::srgb_u8(0x9A, 0x6E, 0x1B),
        error: Color::srgb_u8(0xA2, 0x42, 0x4B),
        info: Color::srgb_u8(0x4E, 0x79, 0xA8),
    }
}

/// The Gruvbox dark appearance: the official palette, bg0 through bg2
/// for the grounds (the hard dark bg0_h as the well), fg and its fades
/// for the type ladder, the bright set for accent and status.
fn gruvbox_dark() -> Tokens {
    Tokens {
        ground: Color::srgb_u8(0x28, 0x28, 0x28),
        surface: Color::srgb_u8(0x3C, 0x38, 0x36),
        elevated: Color::srgb_u8(0x50, 0x49, 0x45),
        sunken: Color::srgb_u8(0x1D, 0x20, 0x21),
        border: Color::srgb_u8(0x50, 0x49, 0x45),
        border_strong: Color::srgb_u8(0xA8, 0x99, 0x84),
        text: Color::srgb_u8(0xEB, 0xDB, 0xB2),
        text2: Color::srgb_u8(0xBD, 0xAE, 0x93),
        text3: Color::srgb_u8(0xA8, 0x99, 0x84),
        accent: Color::srgb_u8(0x83, 0xA5, 0x98),
        accent_text: Color::srgb_u8(0x83, 0xA5, 0x98),
        on_accent: Color::srgb_u8(0x28, 0x28, 0x28),
        running: Color::srgb_u8(0x83, 0xA5, 0x98),
        ok: Color::srgb_u8(0xB8, 0xBB, 0x26),
        warn: Color::srgb_u8(0xFA, 0xBD, 0x2F),
        error: Color::srgb_u8(0xFB, 0x49, 0x34),
        info: Color::srgb_u8(0x8E, 0xC0, 0x7C),
    }
}

/// The Gruvbox light appearance: the official light palette, bg0
/// through bg2 for the grounds, the neutral set for the type ladder
/// and status.
fn gruvbox_light() -> Tokens {
    Tokens {
        ground: Color::srgb_u8(0xFB, 0xF1, 0xC7),
        surface: Color::srgb_u8(0xF2, 0xE5, 0xBC),
        elevated: Color::srgb_u8(0xEB, 0xDB, 0xB2),
        sunken: Color::srgb_u8(0xD5, 0xC4, 0xA1),
        border: Color::srgb_u8(0xBD, 0xAE, 0x93),
        border_strong: Color::srgb_u8(0x7C, 0x6F, 0x64),
        text: Color::srgb_u8(0x3C, 0x38, 0x36),
        text2: Color::srgb_u8(0x66, 0x5C, 0x54),
        text3: Color::srgb_u8(0x7C, 0x6F, 0x64),
        accent: Color::srgb_u8(0x07, 0x66, 0x78),
        accent_text: Color::srgb_u8(0x07, 0x66, 0x78),
        on_accent: Color::srgb_u8(0xFB, 0xF1, 0xC7),
        running: Color::srgb_u8(0x07, 0x66, 0x78),
        ok: Color::srgb_u8(0x79, 0x74, 0x0E),
        warn: Color::srgb_u8(0xB5, 0x76, 0x14),
        error: Color::srgb_u8(0x9D, 0x00, 0x06),
        info: Color::srgb_u8(0x42, 0x7B, 0x58),
    }
}

/// The Solarized dark appearance: the official base03-base1 tones in
/// their documented roles. The accent is cyan (the blue misses the
/// on-accent label floor by half a step), info is violet, and the two
/// grounds the eight-color palette does not name (#0B4653 elevated,
/// #001F28 well) are derived between its tones.
fn solarized_dark() -> Tokens {
    Tokens {
        ground: Color::srgb_u8(0x00, 0x2B, 0x36),
        surface: Color::srgb_u8(0x07, 0x36, 0x42),
        elevated: Color::srgb_u8(0x0B, 0x46, 0x53),
        sunken: Color::srgb_u8(0x00, 0x1F, 0x28),
        border: Color::srgb_u8(0x58, 0x6E, 0x75),
        border_strong: Color::srgb_u8(0x65, 0x7B, 0x83),
        text: Color::srgb_u8(0x93, 0xA1, 0xA1),
        text2: Color::srgb_u8(0x83, 0x94, 0x96),
        text3: Color::srgb_u8(0x65, 0x7B, 0x83),
        accent: Color::srgb_u8(0x2A, 0xA1, 0x98),
        accent_text: Color::srgb_u8(0x2A, 0xA1, 0x98),
        on_accent: Color::srgb_u8(0x00, 0x2B, 0x36),
        running: Color::srgb_u8(0x2A, 0xA1, 0x98),
        ok: Color::srgb_u8(0x85, 0x99, 0x00),
        warn: Color::srgb_u8(0xB5, 0x89, 0x00),
        error: Color::srgb_u8(0xDC, 0x32, 0x2F),
        info: Color::srgb_u8(0x6C, 0x71, 0xC4),
    }
}

/// The Solarized light appearance: base3 and base2 grounds, the
/// base01/base00 type pair the official light mode prescribes (its
/// base0 body color reads 2.9:1, under the floor). The accent
/// deepens past the label floor, ok and warn darken past 3:1, and
/// #F5EFDC, #E4DCC6, #7E8C93 fill the ladder slots the palette does
/// not name.
fn solarized_light() -> Tokens {
    Tokens {
        ground: Color::srgb_u8(0xFD, 0xF6, 0xE3),
        surface: Color::srgb_u8(0xF5, 0xEF, 0xDC),
        elevated: Color::srgb_u8(0xE4, 0xDC, 0xC6),
        sunken: Color::srgb_u8(0xEE, 0xE8, 0xD5),
        border: Color::srgb_u8(0x93, 0xA1, 0xA1),
        border_strong: Color::srgb_u8(0x83, 0x94, 0x96),
        text: Color::srgb_u8(0x58, 0x6E, 0x75),
        text2: Color::srgb_u8(0x65, 0x7B, 0x83),
        text3: Color::srgb_u8(0x7E, 0x8C, 0x93),
        accent: Color::srgb_u8(0x1A, 0x63, 0x99),
        accent_text: Color::srgb_u8(0x1A, 0x63, 0x99),
        on_accent: Color::srgb_u8(0xFD, 0xF6, 0xE3),
        running: Color::srgb_u8(0x1A, 0x63, 0x99),
        ok: Color::srgb_u8(0x55, 0x7A, 0x00),
        warn: Color::srgb_u8(0x8C, 0x6A, 0x00),
        error: Color::srgb_u8(0xDC, 0x32, 0x2F),
        info: Color::srgb_u8(0x6C, 0x71, 0xC4),
    }
}

/// The per-startup inputs the generated palettes read. The fixed
/// palettes ignore all of it.
#[derive(Debug, Clone, Copy, Default)]
pub struct PaletteInputs<'a> {
    /// The M3 You seed, `0xRRGGBB`; `None` is its default seed.
    pub m3_source: Option<u32>,
    /// The custom palette's token overrides; `None` reads as rhema.
    pub custom: Option<&'a CustomPalette>,
}

/// The `custom` palette's token overrides, per appearance. A shell
/// process (a wallpaper watcher, a pywal-style generator) writes these
/// to the shared config; the desktop reads them at startup. Any token
/// left out, or written in a form that is not a `#RRGGBB` color, reads
/// as the rhema default for that slot.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CustomPalette {
    dark: Option<CustomTokens>,
    light: Option<CustomTokens>,
}

impl CustomPalette {
    /// Parses the shared config's `custom` object. Unknown keys are
    /// ignored, and a value that is not an object reads as unset.
    pub fn from_config(value: &serde_json::Value) -> Option<Self> {
        let object = value.as_object()?;
        Some(Self {
            dark: object.get("dark").and_then(CustomTokens::from_config),
            light: object.get("light").and_then(CustomTokens::from_config),
        })
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
struct CustomTokens {
    ground: Option<String>,
    surface: Option<String>,
    elevated: Option<String>,
    sunken: Option<String>,
    border: Option<String>,
    border_strong: Option<String>,
    text: Option<String>,
    text2: Option<String>,
    text3: Option<String>,
    accent: Option<String>,
    accent_text: Option<String>,
    on_accent: Option<String>,
    running: Option<String>,
    ok: Option<String>,
    warn: Option<String>,
    error: Option<String>,
    info: Option<String>,
}

impl CustomTokens {
    fn from_config(value: &serde_json::Value) -> Option<Self> {
        let object = value.as_object()?;
        let field = |name: &str| {
            object
                .get(name)
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned)
        };
        Some(Self {
            ground: field("ground"),
            surface: field("surface"),
            elevated: field("elevated"),
            sunken: field("sunken"),
            border: field("border"),
            border_strong: field("border_strong"),
            text: field("text"),
            text2: field("text2"),
            text3: field("text3"),
            accent: field("accent"),
            accent_text: field("accent_text"),
            on_accent: field("on_accent"),
            running: field("running"),
            ok: field("ok"),
            warn: field("warn"),
            error: field("error"),
            info: field("info"),
        })
    }
}

/// A named color palette: one family of tokens, each in a dark and a
/// light appearance. The stored config names one (`colors: rhema`);
/// anything unparseable reads as the default, like the other
/// look-and-feel keys.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Palette {
    /// The Rhema palette (Jadeite): the default.
    #[default]
    Rhema,
    /// The Aquamarine palette.
    Aquamarine,
    /// The monochrome palette.
    BlackWhite,
    /// The Dracula palette.
    Dracula,
    /// The Catppuccin Frappé palette; light reads Latte.
    CatppuccinFrappe,
    /// The Catppuccin Macchiato palette; light reads Latte.
    CatppuccinMacchiato,
    /// The Catppuccin Mocha palette; light reads Latte.
    CatppuccinMocha,
    /// The Nord palette.
    Nord,
    /// The Gruvbox palette.
    Gruvbox,
    /// The Solarized palette.
    Solarized,
    /// The M3 You palette: a Material 3 tonal-spot scheme generated
    /// from a seed color (`m3_source`, defaulting to Material's
    /// baseline purple).
    M3You,
    /// The custom palette: the config's token overrides over the rhema
    /// defaults (`custom` in the config file), the hook a wallpaper
    /// watcher or scheme generator writes. With nothing stored it reads
    /// exactly as rhema.
    Custom,
}

impl Palette {
    /// Every palette, in the settings picker order.
    pub const ALL: &'static [Palette] = &[
        Palette::Rhema,
        Palette::Aquamarine,
        Palette::BlackWhite,
        Palette::Dracula,
        Palette::CatppuccinFrappe,
        Palette::CatppuccinMacchiato,
        Palette::CatppuccinMocha,
        Palette::Nord,
        Palette::Gruvbox,
        Palette::Solarized,
        Palette::M3You,
        Palette::Custom,
    ];

    /// Parses a stored config value; `None` for no value and unknown
    /// spellings alike, the caller decides whether that means the
    /// default palette or an error naming the stored value.
    pub fn from_stored(value: Option<&str>) -> Option<Self> {
        match value {
            Some("rhema") => Some(Self::Rhema),
            Some("aquamarine") => Some(Self::Aquamarine),
            Some("black-and-white") | Some("black_and_white") | Some("blackandwhite") => {
                Some(Self::BlackWhite)
            }
            Some("dracula") => Some(Self::Dracula),
            Some("catppuccin-frappe") | Some("catppuccin_frappe") | Some("catppuccinfrappe") => {
                Some(Self::CatppuccinFrappe)
            }
            Some("catppuccin-macchiato")
            | Some("catppuccin_macchiato")
            | Some("catppuccinmacchiato") => Some(Self::CatppuccinMacchiato),
            Some("catppuccin-mocha") | Some("catppuccin_mocha") | Some("catppuccinmocha") => {
                Some(Self::CatppuccinMocha)
            }
            Some("nord") => Some(Self::Nord),
            Some("gruvbox") => Some(Self::Gruvbox),
            Some("solarized") => Some(Self::Solarized),
            Some("m3-you") | Some("m3_you") | Some("m3you") | Some("material-you")
            | Some("material_you") => Some(Self::M3You),
            Some("custom") => Some(Self::Custom),
            _ => None,
        }
    }

    /// The config value this palette persists as, the inverse of
    /// [`Self::from_stored`] for the canonical spelling.
    pub fn stored_name(self) -> &'static str {
        match self {
            Self::Rhema => "rhema",
            Self::Aquamarine => "aquamarine",
            Self::BlackWhite => "black-and-white",
            Self::Dracula => "dracula",
            Self::CatppuccinFrappe => "catppuccin-frappe",
            Self::CatppuccinMacchiato => "catppuccin-macchiato",
            Self::CatppuccinMocha => "catppuccin-mocha",
            Self::Nord => "nord",
            Self::Gruvbox => "gruvbox",
            Self::Solarized => "solarized",
            Self::M3You => "m3-you",
            Self::Custom => "custom",
        }
    }

    /// The label the appearance settings draw.
    pub fn label(self) -> &'static str {
        match self {
            Self::Rhema => "Rhema",
            Self::Aquamarine => "Aquamarine",
            Self::BlackWhite => "Black and white",
            Self::Dracula => "Dracula",
            Self::CatppuccinFrappe => "Catppuccin Frapp\u{e9}",
            Self::CatppuccinMacchiato => "Catppuccin Macchiato",
            Self::CatppuccinMocha => "Catppuccin Mocha",
            Self::Nord => "Nord",
            Self::Gruvbox => "Gruvbox",
            Self::Solarized => "Solarized",
            Self::M3You => "M3 You",
            Self::Custom => "Custom",
        }
    }

    /// Resolves the palette's tokens for `kind`. `inputs` feeds the
    /// generated palettes alone, the seed for [`Palette::M3You`], the
    /// token overrides for [`Palette::Custom`], and the fixed palettes
    /// ignore it.
    pub fn theme(self, kind: Appearance, inputs: PaletteInputs<'_>) -> Theme {
        let tokens = match self {
            Self::Rhema => return rhema_theme(kind),
            Self::Aquamarine => match kind {
                Appearance::Dark => aquamarine_dark(),
                Appearance::Light => aquamarine_light(),
            },
            Self::BlackWhite => match kind {
                Appearance::Dark => black_white_dark(),
                Appearance::Light => black_white_light(),
            },
            Self::Dracula => match kind {
                Appearance::Dark => dracula_dark(),
                Appearance::Light => dracula_light(),
            },
            Self::CatppuccinFrappe => match kind {
                Appearance::Dark => catppuccin_frappe(),
                Appearance::Light => catppuccin_latte(),
            },
            Self::CatppuccinMacchiato => match kind {
                Appearance::Dark => catppuccin_macchiato(),
                Appearance::Light => catppuccin_latte(),
            },
            Self::CatppuccinMocha => match kind {
                Appearance::Dark => catppuccin_mocha(),
                Appearance::Light => catppuccin_latte(),
            },
            Self::Nord => match kind {
                Appearance::Dark => nord_dark(),
                Appearance::Light => nord_light(),
            },
            Self::Gruvbox => match kind {
                Appearance::Dark => gruvbox_dark(),
                Appearance::Light => gruvbox_light(),
            },
            Self::Solarized => match kind {
                Appearance::Dark => solarized_dark(),
                Appearance::Light => solarized_light(),
            },
            Self::M3You => m3::tokens(inputs.m3_source.unwrap_or(m3::DEFAULT_SOURCE), kind),
            Self::Custom => {
                let Some(custom) = inputs.custom else {
                    return rhema_theme(kind);
                };
                let tokens = custom_tokens(kind, Some(custom));
                let base = match kind {
                    Appearance::Dark => rhema_dark(),
                    Appearance::Light => rhema_light(),
                };
                if tokens == base {
                    return rhema_theme(kind);
                }
                tokens
            }
        };
        finish(tokens, kind, None)
    }
}

/// Resolves the custom palette: the rhema tokens for `kind` with the
/// config's overrides applied. An appearance the config does not give
/// reads as the other one's full resolution, a generator writing only
/// `dark` paints its whole scheme, never a half-light hybrid, and an
/// unparseable value reads as the rhema default for its slot.
fn custom_tokens(kind: Appearance, custom: Option<&CustomPalette>) -> Tokens {
    let (base, other_base) = match kind {
        Appearance::Dark => (rhema_dark(), rhema_light()),
        Appearance::Light => (rhema_light(), rhema_dark()),
    };
    let Some(palette) = custom else {
        return base;
    };
    let (own, other) = match kind {
        Appearance::Dark => (palette.dark.as_ref(), palette.light.as_ref()),
        Appearance::Light => (palette.light.as_ref(), palette.dark.as_ref()),
    };
    match (own, other) {
        (Some(tokens), _) => overlay_custom(tokens, base),
        (None, Some(tokens)) => overlay_custom(tokens, other_base),
        (None, None) => base,
    }
}

fn overlay_custom(tokens: &CustomTokens, base: Tokens) -> Tokens {
    let pick = |value: &Option<String>, fallback: Color| {
        value
            .as_deref()
            .and_then(parse_hex_color)
            .unwrap_or(fallback)
    };
    Tokens {
        ground: pick(&tokens.ground, base.ground),
        surface: pick(&tokens.surface, base.surface),
        elevated: pick(&tokens.elevated, base.elevated),
        sunken: pick(&tokens.sunken, base.sunken),
        border: pick(&tokens.border, base.border),
        border_strong: pick(&tokens.border_strong, base.border_strong),
        text: pick(&tokens.text, base.text),
        text2: pick(&tokens.text2, base.text2),
        text3: pick(&tokens.text3, base.text3),
        accent: pick(&tokens.accent, base.accent),
        accent_text: pick(&tokens.accent_text, base.accent_text),
        on_accent: pick(&tokens.on_accent, base.on_accent),
        running: pick(&tokens.running, base.running),
        ok: pick(&tokens.ok, base.ok),
        warn: pick(&tokens.warn, base.warn),
        error: pick(&tokens.error, base.error),
        info: pick(&tokens.info, base.info),
    }
}

/// Parses a `#RRGGBB` or `RRGGBB` config color as `0xRRGGBB`.
fn parse_hex_u32(text: &str) -> Option<u32> {
    let trimmed = text.trim();
    let hex = trimmed.strip_prefix('#').unwrap_or(trimmed);
    if hex.len() != 6 || !hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    u32::from_str_radix(hex, 16).ok()
}

/// Parses a `#RRGGBB` or `RRGGBB` config color.
pub fn parse_hex_color(text: &str) -> Option<Color> {
    parse_hex_u32(text).map(|value| {
        Color::srgb_u8(
            (value >> 16) as u8,
            ((value >> 8) & 0xFF) as u8,
            (value & 0xFF) as u8,
        )
    })
}

/// The palette the window opens on: its own stored choice first, then
/// the shared config's `colors` key, then the default.
pub fn initial_palette(
    stored: Option<&str>,
    shared: &serde_json::Map<String, serde_json::Value>,
) -> Palette {
    stored
        .and_then(|name| Palette::from_stored(Some(name)))
        .or_else(|| {
            shared
                .get("colors")
                .and_then(serde_json::Value::as_str)
                .and_then(|name| Palette::from_stored(Some(name)))
        })
        .unwrap_or_default()
}

/// Reads the generated palettes' inputs (`m3_source`, `custom`) from the
/// shared config. The returned custom palette is owned so callers can
/// borrow it through [`PaletteInputs`] for the frame.
pub fn config_inputs(
    rest: &serde_json::Map<String, serde_json::Value>,
) -> (Option<u32>, Option<CustomPalette>) {
    let m3_source = rest
        .get("m3_source")
        .and_then(serde_json::Value::as_str)
        .and_then(parse_hex_u32);
    let custom = rest.get("custom").and_then(CustomPalette::from_config);
    (m3_source, custom)
}

/// The kit's tokens, derived from the palette's three seeds and nudged
/// onto the palette's borders and accents.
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

#[cfg(test)]
mod tests {
    use super::*;

    /// WCAG relative luminance from the linear sRGB channels.
    fn luminance(color: Color) -> f64 {
        0.2126 * f64::from(color.r) + 0.7152 * f64::from(color.g) + 0.0722 * f64::from(color.b)
    }

    /// WCAG contrast ratio between two token colors.
    fn contrast(a: Color, b: Color) -> f64 {
        let (la, lb) = (luminance(a), luminance(b));
        let (hi, lo) = if la >= lb { (la, lb) } else { (lb, la) };
        (hi + 0.05) / (lo + 0.05)
    }

    #[test]
    fn stored_spellings_round_trip() {
        for palette in Palette::ALL {
            assert_eq!(
                Palette::from_stored(Some(palette.stored_name())),
                Some(*palette)
            );
        }
        // Alias spellings land on the same palette.
        assert_eq!(
            Palette::from_stored(Some("black_and_white")),
            Some(Palette::BlackWhite)
        );
        assert_eq!(
            Palette::from_stored(Some("material_you")),
            Some(Palette::M3You)
        );
        assert_eq!(
            Palette::from_stored(Some("blackandwhite")),
            Some(Palette::BlackWhite)
        );
        // Nothing stored and a spelling no palette answers to both read
        // as unset: the caller applies the default.
        assert_eq!(Palette::from_stored(None), None);
        assert_eq!(Palette::from_stored(Some("nonsense")), None);
    }

    #[test]
    fn every_palette_resolves_both_appearances() {
        for palette in Palette::ALL {
            for kind in [Appearance::Dark, Appearance::Light] {
                let theme = palette.theme(kind, PaletteInputs::default());
                assert_ne!(theme.ground, theme.text, "{palette:?} {kind:?}");
                assert_eq!(theme.dark, kind == Appearance::Dark, "{palette:?} {kind:?}");
            }
        }
    }

    #[test]
    fn the_palettes_keep_rhema_code_tokens() {
        let dark = Palette::Rhema.theme(Appearance::Dark, PaletteInputs::default());
        assert_eq!(dark.ground, Color::srgb_u8(0x0F, 0x14, 0x13));
        assert_eq!(dark.accent, Color::srgb_u8(0x35, 0xA8, 0x82));
        assert_eq!(dark.bubble, Color::srgb_u8(0x1B, 0x39, 0x31));
        assert_eq!(dark.row_hover, Color::srgb_u8(0x26, 0x2F, 0x2C));
        let light = Palette::Rhema.theme(Appearance::Light, PaletteInputs::default());
        assert_eq!(light.ground, Color::srgb_u8(0xF8, 0xFA, 0xF9));
        assert_eq!(light.accent, Color::srgb_u8(0x14, 0x6B, 0x4E));

        let aqua = Palette::Aquamarine.theme(Appearance::Dark, PaletteInputs::default());
        assert_eq!(aqua.ground, Color::srgb_u8(0x0C, 0x15, 0x18));
        assert_eq!(aqua.accent, Color::srgb_u8(0x2E, 0x9E, 0x96));
        let mono = Palette::BlackWhite.theme(Appearance::Dark, PaletteInputs::default());
        assert_eq!(mono.accent, Color::srgb_u8(0xF5, 0xF5, 0xF5));
        assert_eq!(mono.ok, Color::srgb_u8(0xC9, 0xC9, 0xC9));
        let dracula = Palette::Dracula.theme(Appearance::Dark, PaletteInputs::default());
        assert_eq!(dracula.ground, Color::srgb_u8(0x21, 0x22, 0x2C));
        assert_eq!(dracula.accent, Color::srgb_u8(0xBD, 0x93, 0xF9));
        let frappe = Palette::CatppuccinFrappe.theme(Appearance::Dark, PaletteInputs::default());
        assert_eq!(frappe.ground, Color::srgb_u8(0x30, 0x34, 0x46));
        let macchiato =
            Palette::CatppuccinMacchiato.theme(Appearance::Dark, PaletteInputs::default());
        assert_eq!(macchiato.ground, Color::srgb_u8(0x24, 0x27, 0x3A));
        let mocha = Palette::CatppuccinMocha.theme(Appearance::Dark, PaletteInputs::default());
        assert_eq!(mocha.ground, Color::srgb_u8(0x1E, 0x1E, 0x2E));
        assert_eq!(mocha.accent, Color::srgb_u8(0x89, 0xB4, 0xFA));
        // Every dark Catppuccin flavor resolves its light side to Latte.
        for palette in [
            Palette::CatppuccinFrappe,
            Palette::CatppuccinMacchiato,
            Palette::CatppuccinMocha,
        ] {
            let light = palette.theme(Appearance::Light, PaletteInputs::default());
            assert_eq!(light.ground, Color::srgb_u8(0xEF, 0xF1, 0xF5));
            assert_eq!(light.accent, Color::srgb_u8(0x1E, 0x66, 0xF5));
        }
        let nord = Palette::Nord.theme(Appearance::Dark, PaletteInputs::default());
        assert_eq!(nord.ground, Color::srgb_u8(0x2E, 0x34, 0x40));
        assert_eq!(nord.accent, Color::srgb_u8(0x88, 0xC0, 0xD0));
        let gruvbox = Palette::Gruvbox.theme(Appearance::Dark, PaletteInputs::default());
        assert_eq!(gruvbox.ground, Color::srgb_u8(0x28, 0x28, 0x28));
        assert_eq!(gruvbox.accent, Color::srgb_u8(0x83, 0xA5, 0x98));
        let solarized = Palette::Solarized.theme(Appearance::Dark, PaletteInputs::default());
        assert_eq!(solarized.ground, Color::srgb_u8(0x00, 0x2B, 0x36));
        assert_eq!(solarized.accent, Color::srgb_u8(0x2A, 0xA1, 0x98));
        let solarized_light = Palette::Solarized.theme(Appearance::Light, PaletteInputs::default());
        assert_eq!(solarized_light.ground, Color::srgb_u8(0xFD, 0xF6, 0xE3));
    }

    #[test]
    fn the_m3_seed_moves_the_tokens() {
        let default = Palette::M3You.theme(Appearance::Dark, PaletteInputs::default());
        let blue = Palette::M3You.theme(
            Appearance::Dark,
            PaletteInputs {
                m3_source: Some(0x4285F4),
                ..PaletteInputs::default()
            },
        );
        assert_eq!(
            default.ground,
            m3::tokens(m3::DEFAULT_SOURCE, Appearance::Dark).ground
        );
        assert_ne!(default.accent, blue.accent);
        // The fixed palettes ignore the seed.
        assert_eq!(
            Palette::Dracula.theme(Appearance::Dark, PaletteInputs::default()),
            Palette::Dracula.theme(
                Appearance::Dark,
                PaletteInputs {
                    m3_source: Some(0x4285F4),
                    ..PaletteInputs::default()
                }
            )
        );
    }

    #[test]
    fn the_custom_palette_overlays_the_rhema_defaults() {
        let tokens = CustomTokens {
            accent: Some("#FF8800".into()),
            ground: Some("nothex".into()),
            ..CustomTokens::default()
        };
        let custom = CustomPalette {
            dark: Some(tokens),
            light: None,
        };
        fn inputs(custom: &CustomPalette) -> PaletteInputs<'_> {
            PaletteInputs {
                custom: Some(custom),
                ..PaletteInputs::default()
            }
        }
        let dark = Palette::Custom.theme(Appearance::Dark, inputs(&custom));
        let base = rhema_theme(Appearance::Dark);
        // The given token applies, the bad hex reads as the slot's
        // default, and everything untouched stays rhema.
        assert_eq!(dark.accent, Color::srgb_u8(0xFF, 0x88, 0x00));
        assert_eq!(dark.ground, base.ground);
        assert_eq!(dark.text, base.text);
        // An appearance the config does not give reads as the other one.
        let fallback = Palette::Custom.theme(Appearance::Light, inputs(&custom));
        assert_eq!(dark.ground, fallback.ground);
        assert_eq!(dark.accent, fallback.accent);
        assert_eq!(dark.text, fallback.text);
        assert_eq!(dark.surface, fallback.surface);
        // Nothing stored reads as rhema outright.
        assert_eq!(
            Palette::Custom.theme(Appearance::Dark, PaletteInputs::default()),
            base
        );
    }

    #[test]
    fn an_empty_custom_palette_stays_rhema() {
        let empty = CustomPalette::from_config(&serde_json::json!({})).unwrap();
        let inputs = PaletteInputs {
            custom: Some(&empty),
            ..PaletteInputs::default()
        };
        assert_eq!(
            Palette::Custom.theme(Appearance::Dark, inputs),
            rhema_theme(Appearance::Dark)
        );
        assert_eq!(
            Palette::Custom.theme(Appearance::Light, inputs),
            rhema_theme(Appearance::Light)
        );
        // A dark-only override still paints the light appearance with
        // the dark scheme rather than mixing with light rhema.
        let dark_only = CustomPalette::from_config(
            &serde_json::json!({ "dark": { "accent": "#FF8800" } }),
        )
        .unwrap();
        let inputs = PaletteInputs {
            custom: Some(&dark_only),
            ..PaletteInputs::default()
        };
        let light = Palette::Custom.theme(Appearance::Light, inputs);
        assert_eq!(light.accent, Color::srgb_u8(0xFF, 0x88, 0x00));
        assert_eq!(light.ground, rhema_theme(Appearance::Dark).ground);
    }

    #[test]
    fn tokens_read_on_the_ground_in_every_palette() {
        for palette in Palette::ALL {
            for kind in [Appearance::Dark, Appearance::Light] {
                let theme = palette.theme(kind, PaletteInputs::default());
                let label = format!("{palette:?} {kind:?}");
                assert!(contrast(theme.text, theme.ground) >= 4.5, "{label}");
                assert!(contrast(theme.text, theme.surface) >= 4.5, "{label}");
                assert!(contrast(theme.text2, theme.ground) >= 4.0, "{label}");
                assert!(contrast(theme.text3, theme.ground) >= 3.0, "{label}");
                assert!(contrast(theme.accent_text, theme.ground) >= 3.0, "{label}");
                assert!(contrast(theme.on_accent, theme.accent) >= 4.5, "{label}");
                for status in [theme.ok, theme.warn, theme.error, theme.info] {
                    assert!(contrast(status, theme.ground) >= 3.0, "{label}");
                }
            }
        }
    }

    #[test]
    fn the_config_supplies_the_generated_palettes() {
        let rest: serde_json::Map<String, serde_json::Value> =
            serde_json::from_value(serde_json::json!({
                "colors": "dracula",
                "m3_source": "#4285F4",
                "custom": { "dark": { "accent": "#FF8800" } }
            }))
            .unwrap();
        assert_eq!(initial_palette(None, &rest), Palette::Dracula);
        assert_eq!(initial_palette(Some("nord"), &rest), Palette::Nord);
        assert_eq!(initial_palette(Some("nonsense"), &rest), Palette::Dracula);
        let (m3_source, custom) = config_inputs(&rest);
        assert_eq!(m3_source, Some(0x4285F4));
        let custom = custom.unwrap();
        let theme = Palette::Custom.theme(
            Appearance::Dark,
            PaletteInputs {
                custom: Some(&custom),
                ..PaletteInputs::default()
            },
        );
        assert_eq!(theme.accent, Color::srgb_u8(0xFF, 0x88, 0x00));
        let shared = Palette::M3You.theme(
            Appearance::Dark,
            PaletteInputs {
                m3_source,
                ..PaletteInputs::default()
            },
        );
        assert_eq!(shared.accent, Color::srgb_u8(0xAD, 0xC6, 0xFF));
    }
}
