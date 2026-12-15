# `dream-buffer`

Raw-byte, encoding-safe editing buffer (`#![forbid(unsafe_code)]`, zero `cc`, `wasm32`-ready) backed by a 4 KiB-paged CoW B-tree rope (`ByteRope`) and an O(log P) disk-backed `PieceTree` for `>64 MiB` / multi-GiB files. Most applications should depend on [`dream-sdk`](https://crates.io/crates/dream-sdk).

## Stable Public APIs

### 1. Editing Buffer (`EditBuffer`)
- `EditBuffer::from_bytes(bytes)` / `EditBuffer::load_path(path)` — auto-detects UTF-8 (streaming up to 64 MiB), legacy charsets (Windows-1252, Shift-JIS, EUC-JP) with strict lossless round-trip verification, binary/UTF-16 (`InvalidBytesReadOnlyOrHex`), and `>64 MiB` files (lazy disk-backed `LargeFileReadOnly` opening in ~1–3 ms at ~4 MB RSS).
- `commit_transaction(range, inserted, before, after)` — O(log N) rope / O(log P) PieceTree edit with strict range validation, no-op detection, and a 256 MiB dirty-memory cap (`BufferError::DirtyMemoryLimitExceeded`) on disk-paged files.
- `undo()` / `redo()` / `undo_with_edit()` / `redo_with_edit()` — unified undo/redo tree; deleting 1 GiB from a disk-backed file stores a 24-byte disk piece (O(1) RAM).
- `patch_edited_utf8(new_utf8)` — lossless line-level patching that preserves untouched lines' exact raw bytes and mixed `LF`/`CRLF` line endings.
- `allow_large_file_editing()` — opts a `>64 MiB` file into OOM-safe PieceTree editing.
- `snapshot()` — O(1) immutable `Send + Sync` [`BufferSnapshot`] (`Arc::clone` of B-tree root).
- `find_bytes(start, needle, wrap)` — zero-flatten streaming search across 4 KiB leaves or 64 KiB LRU disk pages.
- `save_to_path(path)` — fused single-pass atomic save + `FastHash128` fingerprinting (or 64 KiB streaming save + rebase on `>64 MiB` files).

### 2. Indexing, Marks & Fingerprinting
- `ByteRope` & `LineIndex` — O(log N) byte ↔ UTF-8/UTF-16 line/column coordinate lookups.
- `MarkStore` / `MarkId` / `Bias` — edit-tracking byte marks.
- `DiskFingerprint` — 128-bit dual-seed XXH64 content fingerprint for fast external-change detection.

### 3. Crash Recovery (`recovery`, native)
- `flush_incremental_journal` / `write_snapshot` / `scan_pending_recoveries` / `clear_snapshot` — compact binary `DRMJRN03` delta journaling (`0600`, `O_NOFOLLOW`, zero-copy `Arc<[u8]>` chunking for `>16 MiB` inserts, base-fingerprint verification, auto-compaction, and orphan cleanup).

## License

Licensed under the [MIT License](../../LICENSE).
