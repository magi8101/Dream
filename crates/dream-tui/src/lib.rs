#![forbid(unsafe_code)]

//! Minimal, cross-OS terminal editor built strictly on `dream-kernel`'s public API.

pub mod app;
pub mod ui;

pub use app::{PromptState, TuiApp, ViewMode};
