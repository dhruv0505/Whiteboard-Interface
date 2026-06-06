//! A backend-neutral RGBA color.
//!
//! Frontends convert this into their own representation (e.g. `egui::Color32`);
//! the engine never stores framework-specific color types.

use serde::{Deserialize, Serialize};

/// An 8-bit-per-channel, straight-alpha RGBA color.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Color {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl Color {
    /// Opaque black.
    pub const BLACK: Color = Color::rgb(0, 0, 0);
    /// Opaque white.
    pub const WHITE: Color = Color::rgb(255, 255, 255);
    /// A pleasant blue.
    pub const BLUE: Color = Color::rgb(30, 110, 220);
    /// A warm red.
    pub const RED: Color = Color::rgb(220, 50, 50);
    /// A green.
    pub const GREEN: Color = Color::rgb(40, 160, 70);

    /// Construct from RGBA components.
    #[inline]
    pub const fn rgba(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self { r, g, b, a }
    }

    /// Construct an opaque color from RGB components.
    #[inline]
    pub const fn rgb(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b, a: 255 }
    }
}

impl Default for Color {
    fn default() -> Self {
        Color::BLACK
    }
}
