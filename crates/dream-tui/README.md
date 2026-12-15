# `dream-tui`

Fast, `#![forbid(unsafe_code)]`, zero-`cc` cross-platform terminal editor and folder explorer built strictly on `dream-kernel`'s public API (`ratatui` + `crossterm`).

## Standalone Binary Usage

```bash
cargo install dream-tui
dream-tui path/to/file_or_dir
```

Key CLI flags:
- `--hex` — open directly in Hex view
- `--no-explorer` — hide the folder explorer sidebar
- `--lsp <program> [--lsp-arg <arg>...]` — attach an LSP server with a scoped trust token (does not globally trust the workspace)
- `--update` — self-update to the latest GitHub Release binary over HTTPS with SHA-256 verification and strict SemVer downgrade refusal
- `--no-update-check` / `--disable-update-check` / `--enable-update-check` — control the idle-deferred non-modal update notice (`F8`)

## Stable Embeddable Library APIs

For developers embedding a headless terminal editor inside their own `ratatui` application (also re-exported via `dream_sdk::tui`):

- `TuiApp::open(path, recovery_dir)` — initializes editor state, folder explorer, crash-recovery scan, and Truename symlink handling.
- `TuiApp::handle_key(KeyEvent)` / `handle_paste(&str)` / `can_coalesce_plain_char()` / `insert_coalesced_chars(&str)` — drives editing with bounded input coalescing and zero per-keystroke syscalls.
- `TuiApp::attach_lsp(program, args)` / `sync_lsp_did_change()` — attaches a scoped LSP client and streams live `didChange` notifications.
- `TuiApp::poll_disk_change()` / `flush_recovery_if_needed()` — external-change conflict detection and debounced `DRMJRN03` journal flushing.
- `ui::render(&mut TuiApp, &mut Frame)` & `ui::sanitize_for_terminal(&str)` — renders the explorer sidebar, text/hex viewport, non-modal notices, and status bar while stripping malicious terminal escape sequences (OSC 52/8, CSI).
- `FolderExplorer`, `TreeRow`, `FocusPane`, `ViewMode`, `PromptState` — public UI state types.

## License

Licensed under the [MIT License](../../LICENSE).
