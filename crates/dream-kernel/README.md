# `dream-kernel`

Embeddable, synchronous, in-process editor microkernel (`#![forbid(unsafe_code)]`, zero `cc`, `wasm32`-ready). Most applications should depend on [`dream-sdk`](https://crates.io/crates/dream-sdk), which bundles `dream-kernel` with the runtime-agnostic async GUI bridge.

## Cargo Features
- `core` — buffers, generational handles, edits, undo/redo, marks, UTF-8/UTF-16 coordinates (`wasm32`-ready).
- `workspace` — multi-workspace trust epochs, atomic saves, external disk-change policy, hardlink/symlink guards, crash recovery.
- `extensibility` — `KernelEvent` queue, `ComponentId`-isolated decorations, command registry, and `Send + Sync` `KernelInbox`.

## Stable Public APIs

### 1. Buffer Lifecycle & Editing (`core`)
- `Kernel::new()`, `open_buffer(BufferSource)`, `attach_loaded_buffer(path, buf)`, `close_buffer(id)` — generational `BufferId` handles prevent use-after-close bugs.
- `apply_edit(id, EditOp)` / `undo(id)` / `redo(id)` — O(log N) / O(log P) edits returning `EditReceipt` with monotonic `BufferRev`.
- `read_lines(id, expected_rev, start, count)` / `read_bytes(id, expected_rev, range)` — revision-checked viewport reads (capped safely on `>64 MiB` paged files).
- `buffer_info(id)` / `buffer_editability(id)` / `buffer_rev(id)` — zero-syscall metadata (`buffer_editability` and `buffer_rev` are O(1), zero-allocation for typing hot paths).
- `snapshot_buffer(id)` — O(1) `Send + Sync` `KernelSnapshot` for background workers.
- `find_bytes`, `byte_to_pos`, `pos_to_byte`, `prev_char_boundary`, `next_char_boundary` (strict UTF-8/CRLF step helpers), `create_mark`, `mark_offset`, `kernel_capabilities()`, `KERNEL_API_VERSION`.

### 2. Workspaces, Trust & Disk Safety (`workspace`)
- `open_workspace(root)` / `close_workspace(ws)` / `set_workspace_trusted(ws, bool)` / `mint_trust_token(ws)` / `mint_explicit_command_token(ws, program)` — workspaces start untrusted (Restricted Mode); scoped tokens authorize a single binary without globally trusting the workspace and die immediately on revocation.
- `save_buffer(id)` / `save_buffer_as(id, path)` / `commit_async_save(...)` — atomic saves with `ctime` save-hash protection, parent-directory swap TOCTOU guard, path-normalized same-path symlink-retarget guard, and `(dev, ino)` hardlink conflict detection.
- `apply_workspace_edit(edits)` / `undo_workspace_group(group_id)` — atomic cross-file edits with verbatim rollback.
- `check_disk_change(id)` / `resolve_conflict(id, ConflictResolution)` / `reload_buffer(id)` / `flush_recovery_journal` / `scan_recoveries` / `restore_recovery`.

### 3. Extensibility (`extensibility`)
- `register_component` / `unregister_component` — `ComponentId`-scoped isolation for decorations and commands (panic-safe).
- `inbox()` / `set_waker(cb)` / `pump_inbox()` — bounded `Send + Sync` channel for background workers (LSP, search, watchers) to push updates to the main thread.
- `drain_events()`, `decorations_for(id)`, `dispatch_command(id, args)`.

## License

Licensed under the [MIT License](../../LICENSE).
