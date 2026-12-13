#![forbid(unsafe_code)]

//! Minimal, cross-OS terminal editor & folder explorer built strictly on
//! `dream-kernel`'s public API.

pub mod app;
pub mod explorer;
pub mod ui;
pub mod update;

pub use app::{FocusPane, PromptState, TuiApp, ViewMode};
pub use explorer::{FolderExplorer, TreeRow};
