# `dream-platform`

Cross-OS platform abstractions (`#![forbid(unsafe_code)]`, zero `cc`, `wasm32`-ready) powering the **Dream** editor core. Most applications should depend on [`dream-sdk`](https://crates.io/crates/dream-sdk) instead of using this crate directly.

## Stable Public APIs

### 1. Paths & `file://` URIs (`path_uri`)
- `WorkspacePath::from_path(&Path)` / `WorkspacePath::from_file_url(&str)` / `to_file_url()` — normalized cross-OS workspace paths with lossless `file://` URI round-tripping for LSP.
- `strip_windows_verbatim_prefix(&Path)` — strips `\\?\` and `\\?\UNC\` prefixes cleanly on Windows.

### 2. Crash-Atomic & Positional File I/O (`fs_atomic`)
- `atomic_write_bytes(target, data)` & `atomic_write_chunks(target, chunks)` — streams to a unique `O_EXCL` `0600` sibling temp file, calls `sync_all()`, preserves existing permissions, refuses read-only targets (`SaveError::ReadOnlyTarget`), follows existing symlinks to update the real target, and atomically renames over `target`.
- `open_shared_read(path)` & `read_at_exact_or_eof(file, offset, buf)` — cross-OS shared positional reads (`pread` on Unix, `FILE_SHARE_READ | WRITE | DELETE` + `seek_read` on Windows) without `mmap`.
- `open_append_nofollow(path)` — opens append-only with `O_NOFOLLOW` on Unix to prevent symlink-swap writes.
- `PlatformFs` / `MemoryFs` / `NativeFs` — abstract filesystem trait with an in-memory implementation for `wasm32` and unit tests.

### 3. Revocable Process Execution (`process`, native)
- `TrustToken` & `TrustStatus` — epoch-stamped, revocable workspace trust handles (re-trusting mints a fresh epoch; revoked tokens stay permanently dead).
- `trusted_background_command(&token, program) -> Result<TrustedCommand, TrustError>` — returns a sealed `TrustedCommand` bound to `workspace_root` (no `&mut std::process::Command` escape hatch).
- `TrustedCommand::{spawn, output, status}` — re-verifies `TrustStatus::is_active()` right at spawn time, returning `Err(TrustedSpawnError::Trust(TrustError::TokenRevoked))` if trust was revoked after construction.
- `default_shell()` & `hydrate_macos_login_path()` — OS shell detection and macOS GUI `PATH` hydration.

## License

Licensed under the [MIT License](../../LICENSE).
