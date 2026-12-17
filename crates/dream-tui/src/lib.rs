#![forbid(unsafe_code)]

//! Minimal, cross-OS terminal editor & folder explorer built strictly on
//! `dream-kernel`'s public API.

pub mod app;
pub mod cli;
pub mod explorer;
pub mod ui;
pub mod update;

pub use app::{FocusPane, PromptState, TuiApp, ViewMode};
pub use cli::{CliRunConfig, run_cli, run_cli_with_config};
pub use explorer::{FolderExplorer, TreeRow};
