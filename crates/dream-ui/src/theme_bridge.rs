//! Bridge between GUI-agnostic [`dream_workbench::theme::RgbaColor`] tokens and GPUI [`gpui::Rgba`].

use dream_workbench::theme::RgbaColor;
use gpui::{Hsla, Rgba, rgba};

/// Converts a packed `0xRRGGBBAA` [`RgbaColor`] into GPUI [`Rgba`].
#[inline]
#[must_use]
pub fn c(color: RgbaColor) -> Rgba {
    rgba(color.0)
}

/// Converts a packed `0xRRGGBBAA` [`RgbaColor`] into GPUI [`Hsla`] (for `TextRun` / `fill`).
#[inline]
#[must_use]
pub fn hsla_color(color: RgbaColor) -> Hsla {
    rgba(color.0).into()
}
