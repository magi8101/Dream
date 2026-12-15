# `dream-sdk` Architecture & Async API Plan (`v0.4.0`–`v0.4.1`, Shipped)

> **Status:** **Shipped & live on crates.io (`v0.4.1`)** — all 6 crates (`dream-platform`, `dream-buffer`, `dream-kernel`, `comp-lsp`, `dream-tui`, `dream-sdk`) verified live with 77/77 tests, 39/39 external SDK probes, 0 OSV advisories, 0 `cc`, `#![forbid(unsafe_code)]`, and two crates.io embedders (`dream-mini` TUI and `dream-egui` GUI).
>
> **Goal:** Provide **one single, curated, `#![forbid(unsafe_code)]`, zero-`cc` Rust crate (`dream-sdk`)** exposing only Dream's stable public APIs — with thorough Rustdoc usage guides and runnable `# Examples` doc-tests — so `dream-ui` (GPUI), `dream-tui`, and third-party Rust embedders can build directly on Dream without touching internal crates (`PieceTree`, `PagedFile`, `SlotArena`, CLI/updater plumbing).

---

## 1. Core Architectural Split: Sync Fast-Path + Async GUI Bridge

Dream intentionally keeps `dream-kernel` **synchronous and zero-runtime** (1.02 ms startup, 3.86 MB RSS, 0 async serialization drift, `wasm32`-ready), while **`dream-sdk`** adds a **runtime-agnostic async GUI bridge** on top for blocking I/O and background notifications so a 60/120 Hz UI thread never drops a frame.

```text
┌─────────────────────────────────────────────────────────────────────────┐
│                   GUI Host (dream-ui / GPUI / custom)                   │
├───────────────────────────────────┬─────────────────────────────────────┤
│   SYNC FAST-PATH (UI Thread, µs)  │   ASYNC BRIDGE (Worker Pool, ms)    │
│   • apply_edit / undo / redo      │   • open_file_async / reload_async  │
│   • read_lines / read_bytes       │   • save_async / save_as_async      │
│   • buffer_info / editability/rev │   • search_async (cancellable)      │
│   • byte_to_pos / pos_to_byte     │   • list_directory_async (coalesced)│
│   • decorations_for / marks       │   • check_disk_change_async         │
│   • trust epochs & scoped tokens  │   • scan_recoveries / flush_journal │
│                                   │   • fs ops (create/rename/delete)   │
│                                   │   • LSP requests + next_event.await │
└─────────────────┬─────────────────┴──────────────────┬──────────────────┘
                  │                                    │
                  ▼                                    ▼
       ┌─────────────────────┐             ┌────────────────────────┐
       │    dream-kernel     │◄────────────│  KernelInbox +         │
       │  (Sync, !Sync core) │ pump_inbox  │  RedrawCoalescer       │
       └─────────────────────┘             │  (1 wake/frame max)    │
                                           └────────────────────────┘
```

### Runtime Strategy (No `tokio` Lock-In, No `io_uring`)
- **Default (`async` feature):** Pure `std::future::Future` + `std::task::Waker` + a two-lane `std::thread` worker pool (reserved durable lane for saves & journal flushes + bounded coalescing general lane). Zero external async runtime dependencies, `#![forbid(unsafe_code)]`, zero `cc`, works natively inside **GPUI**, `winit`, `smol`, `pollster`, `tokio`, or built-in `block_on`.
- **Optional `tokio` feature (`features = ["tokio"]`):** Thin adapter helpers (`tokio::sync::Notify` / `spawn_blocking` bridge) for external Rust apps already running on `tokio`, without forcing `tokio` onto `dream-kernel`, `dream-tui`, or `wasm32`.
- **No `io_uring`:** Preserves `#![forbid(unsafe_code)]`, container/seccomp compatibility, and identical behavior on Linux, macOS, and Windows.

---

## 2. Module Layout & Feature Flags

`crates/dream-sdk` exports **only** curated, semver-tracked APIs:

| Module | Feature Flag | Exposed Stable Surface |
|---|---|---|
| `dream_sdk::prelude` | `default` | `Kernel`, `DreamAsync`, `BufferId`, `WorkspaceId`, `BufferSource`, `BufferInfo`, `EditOp`, `EditReceipt`, `KernelError`, `TrustToken`, `TrustedCommand`, `DecorationItem`, `DreamComponent`, `KernelInbox`, `CancelToken` |
| `dream_sdk::kernel` | `core` / `workspace` / `extensibility` (default) | Full `dream-kernel` public contract (`KERNEL_API_VERSION`, `kernel_capabilities`, handles, transactions, workspaces, events, decorations, inbox) |
| `dream_sdk::buffer` | `core` | `EditBuffer`, `BufferSnapshot`, `ByteRope`, `CharsetId`, `Editability`, `LineEnding`, `DiskFingerprint`, `MarkId`, `Bias`, `recovery::*` |
| `dream_sdk::platform` | `workspace` | `HostOs`, `WorkspacePath`, `PlatformFs`, `MemoryFs`, `NativeFs`, `SaveError`, `atomic_write_bytes`, `atomic_write_chunks`, `TrustToken`, `TrustStatus`, `TrustError`, `TrustedCommand`, `TrustedSpawnError`, `trusted_background_command` |
| `dream_sdk::async_api` | `async` (default on native) | `DreamRuntime`, `AsyncTask<T>`, `CancelToken`, `RedrawCoalescer`, `SdkError`, async file/search/save/explorer/recovery/event APIs |
| `dream_sdk::lsp` | `lsp` *(enabled by default on native)* | `LspClient`, `LspError`, `LspComponent` |
| `dream_sdk::tui` | `tui` *(enabled by default on native)* | Embeddable TUI editor (`TuiApp`, `FocusPane`, `ViewMode`, `PromptState`, `FolderExplorer`, `TreeRow`, `ui::render`) — ready out of the box; GUI / `wasm32` consumers use `default-features = false` to omit terminal deps |

**Explicitly kept private (never re-exported):** `PieceTree`, `PagedFile`, `SlotArena`, `PendingJournalEdit`, `TrustAuthority::take_once`, `dream-tui` CLI argument parsing and `update.rs`.

---

## 3. Complete API Classification: Sync vs Async (and Why)

### A. Sync APIs (UI Thread — µs Latency, Never `.await` on Keystrokes)

| API | Complexity / Typical Cost | Why Synchronous |
|---|---|---|
| `apply_edit` / `apply_workspace_edit` | O(log N) rope / O(log P) PieceTree (~3–7 µs) | Must preserve strict keystroke ordering and instant 120 Hz caret echo with zero channel hops. |
| `undo` / `redo` / `undo_workspace_group` | O(log N) / O(log P) (~4 µs) | Immediate local state transition; undo on 1 GB delete is O(1) via `Piece::Disk`. |
| `read_lines` / `read_bytes` (viewport slice) | O(log N) / 4 MiB LRU (~10–50 µs) | Called synchronously inside the GUI frame `render()` callback for visible lines only. |
| `buffer_info` / `buffer_editability` / `buffer_rev` | O(1), 0 syscalls | Hot-path metadata and typing-coalescing checks (verified 0 syscalls/char via ptrace). |
| `byte_to_pos` / `pos_to_byte` / `line_ending_at` | O(log N) (~0.4–4 µs) | Cursor & selection geometry during input and rendering. |
| `decorations_for` / `create_mark` / `mark_offset` | O(1) / O(visible decorations) | Needed synchronously during gutter & squiggle painting. |
| `allow_large_file_editing` / `resolve_conflict(KeepInMemory)` | O(1) | Pure in-memory flag / stat refresh. |
| `open_workspace` / `close_workspace` / `set_workspace_trusted` / `mint_*_token` | O(1) atomic epoch store | Instant security state transition; revokes `TrustedCommand` & LSP immediately. |

### B. Async APIs (Worker Pool — Non-Blocking GUI Bridge)

| Async API | Typical Cost | Why Async | Cancellation & Coalescing Behavior |
|---|---|---|---|
| `open_file_async(path)` | 1–65 ms (disk read + UTF-8 streaming validation + `FastHash128`) | Disk I/O (especially cold cache or network mounts) would stall UI frames. | **Cancellable:** checks `CancelToken` between 64 KiB read chunks; drops loaded buffer unused if cancelled before commit. |
| `reload_buffer_async(id)` | 1–65 ms | Same disk I/O + validation profile as open. | **Cancellable & keyed per `BufferId`:** superseded reload cancels prior queued reload. |
| `save_async(id)` / `save_as_async(id, path)` | 5–650 ms (1 MB–1 GB atomic write + `sync_all` + `rename` + dir `fsync`) | `fsync` / large streaming writes can block tens to hundreds of milliseconds. | **Detach-to-completion by default (never torn!):** see Section 4.1. |
| `search_async(id, start, needle, wrap)` | 3–650 ms (10 MB–1 GB linear scan) | Full-file search across 100 MB–1 GB must never freeze incremental find typing. | **Cancellable every 64 KiB + auto-superseding:** starting a new search on `id` cancels the previous search immediately. |
| `list_directory_async(dir)` | 0.5–500 ms (huge `node_modules` or NFS/SMB mounts) | Expanding folders in the GUI explorer must stay smooth at 120 Hz. | **Coalesced per `dir`:** rapid expand/collapse deduplicates queued scans and cancels superseded work. |
| `check_disk_change_async(id)` | 0.1–50 ms (`stat` + streaming `FastHash128` on mtime/ctime change) | Periodic external-change polling must not jitter active typing/scrolling. | **Coalesced per `BufferId`:** at most 1 queued/in-flight check per buffer. |
| `flush_recovery_journal_async(id, dir, doc_id)` | 1–30 ms (SHA-256 + `O_NOFOLLOW` append + `sync_data`) | Debounced crash-recovery flush runs in the background without hitching typing. | **Detach-to-completion:** guarantees valid checksummed `DRMJRN03` tail record (never truncated by drop). |
| `scan_recoveries_async(dir)` | 1–100 ms (reads + verifies SHA-256 + `FastHash128` base files) | Startup recovery discovery should not block first-frame GUI render. | **Cancellable** between recovery files. |
| `create_file_async` / `create_dir_async` / `rename_path_async` / `delete_path_async` | 1 ms–seconds (`remove_dir_all` on deep trees!) | Explorer delete/rename on large folders can take seconds on Windows/network drives. | `delete_path_async` checks `CancelToken` before starting; once OS op starts, reports final result cleanly. |
| `lsp` (`attach_lsp_async`, `did_change_async`, `hover_async`, `goto_definition_async`, `completion_async`) | 5–500+ ms (subprocess spawn + JSON-RPC roundtrips) | External language servers are inherently asynchronous and unpredictable. | **Cancellable** (sends LSP `$/cancelRequest` on drop/cancel) and **trust-revocation-aware** (`TrustedCommand`). |
| `next_event().await` / event stream | Event-driven | Lets the GUI react cleanly to `KernelEvent`, LSP diagnostics, disk conflicts, and background update notices. | Backed by bounded `KernelInbox` + `RedrawCoalescer`. |

---

## 4. Safety & Performance Invariants (Three Design Checks)

### 4.1 Cancellation Semantics (Never Leave a Torn File)
- **`CancelToken` (`Arc<AtomicBool>`):** Cooperative cancellation checked every 64 KiB chunk on reads/searches/scans.
- **Save durability contract (`save_async` / `save_as_async`):**
  1. **Default behavior on Future drop = detach-to-completion.** If a UI tab/widget drops the `Future` after the user pressed `Ctrl+S`, the worker finishes the atomic temp-write + `sync_all` + `rename` cleanly and delivers the completion/error event to `KernelInbox`. A dropped UI future can **never** silently discard a user's save or leave a torn file.
  2. **Explicit opt-in pre-commit abort (`SaveHandle::abort_before_rename()`):** Checks `CancelToken` *only* during the temp-file streaming phase (before `rename(2)`). If aborted before `rename(2)`, the worker unlinks the `O_EXCL` sibling temp file and leaves the target file 100% untouched. Once `rename(2)` begins (the atomic commit point), cancellation is ignored so the target is always either the exact old file or the exact new file.
  3. **Snapshot safety & concurrent edits during `>64 MiB` save:**
     - **Small/in-memory `ByteRope` (`<= 64 MiB`):** `save_async` takes an **O(1) `BufferSnapshot`** (`Arc::clone` of root) on the UI thread before dispatching to the worker — subsequent typing never races the write.
     - **Large disk-backed `PagedFile` (`> 64 MiB`):** On the UI thread before dispatch, capture `(saved_rev, pieces_snap = state.pieces.collect_pieces(), expected_stat, saved_len)` (microseconds, zero-copy `Arc::clone` on `Piece::Mem`). The worker streams `pieces_snap` to the sibling `O_EXCL` temp file + `sync_all()` while the user continues typing freely (advancing `rev`). At commit time under a brief write lock:
       - If `cur_rev == saved_rev`: atomic `rename(tmp, target)` → reopen → rebase to single `Piece::Disk(0..saved_len)` → clear `is_dirty`.
       - If `cur_rev != saved_rev`: perform the atomic `rename` + reopen of `saved_rev`, rebase to `Piece::Disk(0..saved_len)`, and **immediately replay all post-`saved_rev` deltas** onto the fresh `PieceTree` while keeping `is_dirty = true`. Zero lost keystrokes, zero torn files, old deleted inode released cleanly.

### 4.2 Bounded Worker Pool, Backpressure & Job Coalescing
- **Fixed thread count:** `num_workers = available_parallelism().clamp(2, 4)` dedicated `std::thread`s (no unbounded `thread::spawn` per request).
- **Bounded queue (`MAX_QUEUED_JOBS = 64`):** Submitting past capacity returns `Err(SdkError::QueueFull)` as a retryable backpressure signal — GUI explorer/read-only callers degrade or retry gracefully rather than showing an error toast, and keyed jobs supersede older queued jobs of the same key before counting against capacity.
- **Keyed coalescing (`CoalesceKey`) + Stale-Result Suppression:**
  - `CoalesceKey::ListDir(PathBuf)` — deduplicates queued scans for the same directory.
  - `CoalesceKey::Search(BufferId)` — assigns a monotonic `search_gen: u64` per buffer and automatically cancels the prior in-flight search; a cancelled or superseded search returns `Err(SdkError::Cancelled)` and **never** publishes partial or stale match results as final.
  - `CoalesceKey::DiskCheck(BufferId)` — ensures at most one pending stat/fingerprint check per buffer.
  - `CoalesceKey::Reload(BufferId)` — cancels superseded reloads.

### 4.3 Coalesced Redraw Waker (Zero Waker Storms)
During an LSP diagnostic flood (10,000 diagnostics) or rapid background completions, firing the GUI wakeup callback on every message causes a waker storm.

`RedrawCoalescer` solves this with one `AtomicBool`:
```rust
pub struct RedrawCoalescer {
    wake_pending: AtomicBool,
    on_wake: Arc<dyn Fn() + Send + Sync>,
}

impl RedrawCoalescer {
    /// Called from any worker thread / KernelInbox push.
    /// Guarantees `on_wake` fires AT MOST ONCE until the UI thread calls `begin_frame()`.
    pub fn notify(&self) {
        if !self.wake_pending.swap(true, Ordering::AcqRel) {
            (self.on_wake)();
        }
    }

    /// Called by the UI thread BEFORE draining `kernel.pump_inbox()`.
    /// Ordering (`store(false)` before `pump_inbox()`) prevents lost wakeups.
    pub fn begin_frame(&self) {
        self.wake_pending.store(false, Ordering::Release);
    }
}
```
- **Zero waker storms:** 10,000 inbox pushes in one frame interval trigger **1** GUI wakeup.
- **Zero lost wakeups:** Clearing `wake_pending` *before* draining `KernelInbox` ensures any message pushed concurrently sets `wake_pending = true` and schedules the next frame.

---

## 5. Implementation Sequence (`v0.4.x` → `v0.5.0` → `v0.6.0+`)

1. **`v0.4.0`–`v0.4.1` (`crates/dream-sdk`) — DONE & LIVE ON CRATES.IO:**
   - Curated re-exports (`prelude`, `kernel`, `buffer`, `platform`, default `tui` & `lsp` on native, slim `default-features = false` for GUI/`wasm32`), `KERNEL_API_VERSION = (0, 2, 0)`, `SDK_API_VERSION = (0, 4, 1)`.
   - `async_api` module (`DreamRuntime` with reserved durable save/journal lane, `shutdown()`/`Drop` drain, `>64 MiB` paged `save_buffer_async` & `search_buffer_async`, `flush_journal_async`, `CancelToken`, `RedrawCoalescer` firing on all terminal handle outcomes, built-in `block_on`).
   - `BufferInfo.line_count_exact` and strict-step `prev_char_boundary` / `next_char_boundary`.
2. **`v0.5.0` — `dream-ui` (GPUI workbench):** Built strictly on top of `dream-sdk`. See [dream-ui-gpui-plan.md](dream-ui-gpui-plan.md).
3. **`v0.6.0+` — `comp-boa` & `comp-vscode`:** See [comp-js-vscode-plan.md](comp-js-vscode-plan.md).
