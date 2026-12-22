#![forbid(unsafe_code)]

//! # `dream-sdk` — Unified Pure-Rust SDK for the Dream Editor Core
//!
//! `dream-sdk` is the single, curated, `#![forbid(unsafe_code)]`, zero-`cc` entry point
//! for embedding **Dream** into terminal editors, cross-platform GUI workbenches, and
//! custom developer tools.
//!
//! ## Architecture at a Glance
//!
//! - **Sync fast-path ([`kernel`], [`buffer`]):** Keystrokes, undo/redo, viewport
//!   `read_lines`, `buffer_editability`, and trust epochs run synchronously on the UI
//!   thread in microseconds (zero `.await` overhead, zero syscalls per keystroke).
//! - **Async GUI bridge ([`async_api`]):** Disk I/O, large-file search, directory listing,
//!   atomic saves, and recovery scanning run off-thread on a bounded coalescing worker pool
//!   returning runtime-agnostic [`std::future::Future`]s (compatible with Rune, `smol`,
//!   `pollster`, `tokio`, or [`async_api::block_on`]).
//! - **Components & Embeddable TUI ([`lsp`], [`tui`]):** Trust-gated background LSP client
//!   and headless TUI editor widgets enabled by default on native targets (use
//!   `default-features = false` for slim GUI or `wasm32` builds).
//!
//! ## Quick Start: Sync Editing
//!
//! ```rust
//! use dream_sdk::prelude::*;
//!
//! let mut kernel = Kernel::new();
//! let id = kernel.open_buffer(BufferSource::from_bytes("hello.rs", b"fn main() {}\n"))?;
//!
//! // O(log N) edit + undo/redo
//! kernel.apply_edit(id, EditOp::ReplaceBytes {
//!     range: 10..11,
//!     bytes: b" println!(\"hi\"); ".to_vec(),
//! })?;
//! assert!(kernel.buffer_info(id)?.is_dirty);
//!
//! kernel.undo(id)?;
//! assert!(!kernel.buffer_info(id)?.is_dirty);
//! # Ok::<(), KernelError>(())
//! ```
//!
//! ## Quick Start: Async GUI Open + Search + Atomic Save
//!
//! ```rust
//! # #[cfg(all(feature = "async", not(target_arch = "wasm32")))]
//! # fn main() -> Result<(), Box<dyn std::error::Error>> {
//! use dream_sdk::prelude::*;
//!
//! let dir = tempfile::tempdir()?;
//! let path = dir.path().join("notes.txt");
//! std::fs::write(&path, "alpha\nbeta\ngamma\n")?;
//!
//! let mut kernel = Kernel::new();
//! let runtime = DreamRuntime::new(None);
//!
//! // 1. Open off-thread (never blocks GUI frame)
//! let loaded = block_on(runtime.open_file_async(path.clone())?)?;
//! let id = loaded.attach(&mut kernel);
//!
//! // 2. Edit synchronously on UI thread
//! kernel.apply_edit(id, EditOp::ReplaceBytes {
//!     range: 0..5,
//!     bytes: b"ALPHA".to_vec(),
//! })?;
//!
//! // 3. Atomic save off-thread (detach-to-completion; never leaves a torn file)
//! let outcome = block_on(runtime.save_buffer_async(&mut kernel, id)?)?;
//! let clean = outcome.commit(&mut kernel)?;
//! assert!(clean);
//! assert_eq!(std::fs::read_to_string(&path)?, "ALPHA\nbeta\ngamma\n");
//! # Ok(())
//! # }
//! # #[cfg(not(all(feature = "async", not(target_arch = "wasm32"))))]
//! # fn main() {}
//! ```

/// Curated stable microkernel APIs (`Kernel`, handles, edits, workspaces, decorations, inbox).
pub mod kernel {
    pub use dream_kernel::{
        BufferId, BufferInfo, BufferSource, EditOp, EditReceipt, KERNEL_API_VERSION,
        Kernel, KernelCapabilities, KernelError, KernelErrorCode, KernelSnapshot, LineText,
        PositionEncoding, TextPosition, kernel_capabilities,
    };

    #[cfg(feature = "workspace")]
    pub use dream_kernel::{
        ConflictResolution, ExternalChangeOutcome, FsEntry, FsEntryKind, WorkspaceEditGroupId,
        WorkspaceEditReceipt, WorkspaceId,
    };

    #[cfg(feature = "extensibility")]
    pub use dream_kernel::{
        CommandDescriptor, ComponentContext, ComponentId, DecorationItem, DecorationKind,
        DreamComponent, InboxMessage, KernelEvent, KernelInbox,
    };
}

/// Curated stable raw-byte buffer, rope, encoding, fingerprinting, and crash-recovery APIs.
pub mod buffer {
    pub use dream_buffer::{
        Bias, BufferError, BufferRev, BufferSnapshot, ByteEdit, ByteRope, CaretSnapshot,
        CharsetId, ChunkIter, DiskFingerprint, EditBuffer, Editability, LineEnding, LineIndex,
        MarkId, MarkStore, SOFT_HEAP_WARN_BYTES, TIER_A_MAX_BYTES, decode_bytes_lossless,
        detect_charset_and_editability, detect_line_ending, encode_str_lossless,
        validate_utf8_and_line_ending_chunks,
    };

    /// Crash-recovery snapshots and `DRMJRN03` delta journaling (native targets).
    #[cfg(not(target_arch = "wasm32"))]
    pub mod recovery {
        pub use dream_buffer::recovery::{
            MAX_RECOVERY_JOURNAL_BYTES, MAX_RECOVERY_SNAPSHOT_BYTES, MAX_TOTAL_RECOVERY_BYTES,
            PendingRecovery, clear_snapshot, flush_incremental_journal, scan_pending_recoveries,
            write_snapshot,
        };
    }
}

/// Curated cross-OS filesystem, path/URI, and revocable `TrustedCommand` APIs.
///
/// Note: `TrustAuthority` is intentionally withheld from the SDK so components cannot
/// forge workspace trust tokens.
#[cfg(feature = "workspace")]
pub mod platform {
    pub use dream_platform::{
        HostArch, HostOs, MemoryFs, PathError, PlatformFs, WorkspacePath,
        strip_windows_verbatim_prefix,
    };

    #[cfg(not(target_arch = "wasm32"))]
    pub use dream_platform::{
        DesktopAppSpec, DesktopInstallReport, DisplayState, DreamDirs, NativeFs, SaveError,
        TrustError, TrustStatus, TrustToken, TrustedCommand, TrustedSpawnError, atomic_write_bytes,
        atomic_write_chunks, default_shell, ensure_private_dir, hydrate_macos_login_path,
        install_desktop_integration, open_append_nofollow, open_shared_read, probe_display,
        read_at_exact_or_eof, resolve_executable_in_path, trusted_background_command,
        uninstall_desktop_integration,
    };
}

/// Runtime-agnostic async GUI bridge (bounded coalescing worker pool + redraw coalescer).
#[cfg(all(feature = "async", not(target_arch = "wasm32")))]
pub mod async_api;

/// Trust-gated, OOM-safe background Language Server Protocol (LSP) component.
#[cfg(all(feature = "lsp", not(target_arch = "wasm32")))]
pub mod lsp {
    pub use comp_lsp::{
        LspClient, LspComponent, LspError, MAX_LSP_DIAGNOSTICS, MAX_LSP_SEMANTIC_TOKENS,
    };
}

/// Embeddable TUI editor state, folder explorer, `ratatui` renderer, and terminal CLI runner.
///
/// Use [`tui::TuiApp`], [`tui::FolderExplorer`], and [`tui::render`] for custom headless/embedded
/// TUI integration, or [`tui::run_cli`] / [`tui::run_cli_with_config`] to launch the full
/// interactive terminal editor directly (as used by the unified `dream -nw` / `dream --tui` binary).
///
/// # Example
///
/// ```rust
/// use dream_sdk::tui::{FocusPane, TuiApp, ViewMode};
///
/// let dir = tempfile::tempdir().unwrap();
/// let rec = dir.path().join("rec");
/// let app = TuiApp::open(None, rec).unwrap();
/// assert_eq!(app.view_mode, ViewMode::Text);
/// assert_eq!(app.focus, FocusPane::Editor);
/// ```
#[cfg(all(feature = "tui", not(target_arch = "wasm32")))]
pub mod tui {
    pub use dream_tui::cli::{CliRunConfig, default_recovery_dir, run_cli, run_cli_with_config};
    pub use dream_tui::ui::{render, sanitize_for_terminal};
    pub use dream_tui::{FocusPane, FolderExplorer, PromptState, TreeRow, TuiApp, ViewMode};
}

/// Pure-Rust, zero-`cc`, `#![forbid(unsafe_code)]` document & data readers.
///
/// Opt-in via `features = ["readers"]`. Exposes Markdown (`comp-markdown`), streaming CSV/TSV
/// (`comp-csv`), and JSON/TOML/Hex inspection (`comp-data`) on both native and `wasm32`,
/// plus PDF text extraction (`comp-pdf`) on native targets.
#[cfg(feature = "readers")]
pub mod readers {
    pub use comp_csv as csv;
    pub use comp_data as data;
    pub use comp_markdown as markdown;
    #[cfg(not(target_arch = "wasm32"))]
    pub use comp_pdf as pdf;
}

/// Semantic version of the `dream-sdk` API `(major, minor, patch)`.
pub const SDK_API_VERSION: (u32, u32, u32) = (0, 5, 6);

/// Everyday imports for building editors, GUIs, and developer tools with `dream-sdk`.
pub mod prelude {
    pub use crate::SDK_API_VERSION;
    pub use crate::buffer::{
        BufferError, BufferRev, BufferSnapshot, ByteEdit, CaretSnapshot, CharsetId,
        DiskFingerprint, EditBuffer, Editability, LineEnding, MarkId,
    };
    pub use crate::kernel::{
        BufferId, BufferInfo, BufferSource, EditOp, EditReceipt, KERNEL_API_VERSION, Kernel,
        KernelCapabilities, KernelError, KernelErrorCode, KernelSnapshot, LineText,
        PositionEncoding, TextPosition, kernel_capabilities,
    };

    #[cfg(feature = "workspace")]
    pub use crate::kernel::{
        ConflictResolution, ExternalChangeOutcome, FsEntry, FsEntryKind, WorkspaceEditGroupId,
        WorkspaceEditReceipt, WorkspaceId,
    };

    #[cfg(feature = "extensibility")]
    pub use crate::kernel::{
        CommandDescriptor, ComponentContext, ComponentId, DecorationItem, DecorationKind,
        DreamComponent, InboxMessage, KernelEvent, KernelInbox,
    };

    #[cfg(feature = "workspace")]
    pub use crate::platform::{HostArch, HostOs, WorkspacePath};

    #[cfg(all(feature = "workspace", not(target_arch = "wasm32")))]
    pub use crate::platform::{
        DisplayState, DreamDirs, TrustError, TrustStatus, TrustToken, TrustedCommand,
        TrustedSpawnError, ensure_private_dir, probe_display, trusted_background_command,
    };

    #[cfg(all(feature = "async", not(target_arch = "wasm32")))]
    pub use crate::async_api::{
        AsyncTask, CancelToken, CoalesceKey, DiskCheckResult, DreamRuntime, LoadedFile,
        RedrawCoalescer, SaveHandle, SaveOutcome, SdkError, block_on,
    };

    #[cfg(all(feature = "lsp", not(target_arch = "wasm32")))]
    pub use crate::lsp::{LspClient, LspError};

    #[cfg(all(feature = "tui", not(target_arch = "wasm32")))]
    pub use crate::tui::{FocusPane, FolderExplorer, PromptState, TreeRow, TuiApp, ViewMode};
}
