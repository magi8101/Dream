//! QEmacs-style disk-backed lazy paged Piece-Table storage for large files (`> 64 MiB`).
//!
//! - **O(1) open (~1–3 ms, ~4 MB RSS)** for 100 MiB, 300 MiB, 500 MiB, and 1 GiB+ files.
//! - **Hard 4 MiB LRU read cache** (`64 × 64 KiB` pages) using shared positional reads
//!   (`dream_platform::open_shared_read` + `read_at_exact_or_eof`, `#![forbid(unsafe_code)]`,
//!   zero `mmap` SIGBUS crashes).
//! - **OOM-safe Piece-Table editing (`F5` opt-in):** edits split `Piece::Disk` into
//!   `[Disk, Mem, Disk]` in O(1) extra RAM; `Ctrl+A → Delete → Ctrl+Z` on a 1 GiB file stores
//!   a 24-byte `Piece::Disk` in undo history instead of copying 1 GiB into RAM; live `Piece::Mem`
//!   + undo/redo RAM is strictly capped at `MAX_DIRTY_MEMORY_BYTES` (256 MiB).
//! - **Atomic streaming save + rebase:** verifies `fstat` `(len, mtime, ctime)` before streaming,
//!   streams 64 KiB chunks into a sibling temp file, materializes small (`<= 16 MiB` total)
//!   `Piece::Disk` undo entries (evicting giant ones per Emacs `undo-outer-limit`), closes the
//!   backing handle before `rename` (Windows-safe), reopens & rebases to a single fresh
//!   `Piece::Disk` so old deleted inodes are freed immediately.

use crate::LineEnding;
use crate::history::{ByteEdit, CaretSnapshot};
use crate::piece_tree::{Piece, PieceTree};
use std::fs::File;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::SystemTime;

static PAGED_TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

const PAGE_SIZE: usize = 64 * 1024;
const MAX_CACHED_PAGES: usize = 64; // 64 * 64 KiB = 4 MiB hard LRU read-cache ceiling
const INITIAL_CHECKPOINT_STRIDE: usize = 256;
const MAX_CHECKPOINTS: usize = 65_536; // 65,536 * 8 B = 512 KiB hard line-index ceiling
const MAX_DIRTY_MEMORY_BYTES: usize = 256 * 1024 * 1024; // 256 MiB hard dirty-edit RAM cap
const UNDO_MATERIALIZE_LIMIT: usize = 16 * 1024 * 1024; // 16 MiB Emacs-style undo-outer-limit on save

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct BackingStat {
    len: u64,
    mtime: Option<SystemTime>,
    ctime: Option<(i64, i64)>,
}

fn fstat_file(file: &File) -> io::Result<BackingStat> {
    let meta = file.metadata()?;
    #[cfg(unix)]
    let ctime = {
        use std::os::unix::fs::MetadataExt;
        Some((meta.ctime(), meta.ctime_nsec()))
    };
    #[cfg(not(unix))]
    let ctime = None;
    Ok(BackingStat {
        len: meta.len(),
        mtime: meta.modified().ok(),
        ctime,
    })
}

#[derive(Debug, Clone)]
struct PieceUndo {
    start: usize,
    deleted_pieces: Vec<Piece>,
    inserted_len: usize,
    caret_before: CaretSnapshot,
    caret_after: CaretSnapshot,
}

impl PieceUndo {
    fn mem_bytes(&self) -> usize {
        self.deleted_pieces.iter().map(Piece::mem_bytes).sum()
    }
}

struct PagedState {
    /// Height-balanced B-tree piece table representing the current logical document
    /// (O(log P) sequential and scattered edits, O(1) root length & mem-bytes summaries).
    pieces: PieceTree,
    /// Current logical byte length (`pieces.byte_len()`, kept in sync in O(1)).
    total_len: u64,
    /// Incremental `Piece::Mem` bytes stored inside `undo_stack` (O(1) push/pop).
    undo_mem_bytes: usize,
    /// Incremental `Piece::Mem` bytes stored inside `redo_stack` (O(1) push/pop/clear).
    redo_mem_bytes: usize,
    /// Total `Piece::Mem` bytes across `pieces`, `undo_stack`, and `redo_stack` (O(1)).
    dirty_mem_bytes: usize,
    /// Undo/redo stacks (storing `Piece::Disk` for untouched deletes -> O(1) RAM on 1 GB delete).
    undo_stack: Vec<PieceUndo>,
    redo_stack: Vec<PieceUndo>,
    /// `Some(n)` if clean when `undo_stack.len() == n`; `None` if save point was lost/forced dirty.
    save_point: Option<usize>,
    /// Monotonic state counter for workspace edit-group validation.
    state_id: u64,
    /// Bounded LRU cache of `(disk_page_index, page_bytes)` (back = most recently used).
    cache: Vec<(u64, Arc<[u8]>)>,
    /// Byte offset of line `i * checkpoint_stride` in logical document coordinates.
    checkpoints: Vec<u64>,
    /// Current line stride between consecutive entries in `checkpoints` (doubles on thinning).
    checkpoint_stride: usize,
    /// Number of `\n` bytes seen within `0..scanned_bytes`.
    scanned_lines: usize,
    /// High-water mark of logical bytes scanned for newline checkpoints.
    scanned_bytes: u64,
}

impl PagedState {
    fn record_line(&mut self, next_byte_offset: u64) {
        self.scanned_lines += 1;
        if self.scanned_lines.is_multiple_of(self.checkpoint_stride) {
            if self.checkpoints.len() >= MAX_CHECKPOINTS {
                let mut write = 0usize;
                for read in (0..self.checkpoints.len()).step_by(2) {
                    self.checkpoints[write] = self.checkpoints[read];
                    write += 1;
                }
                self.checkpoints.truncate(write);
                self.checkpoint_stride = self.checkpoint_stride.saturating_mul(2);
                if !self.scanned_lines.is_multiple_of(self.checkpoint_stride) {
                    return;
                }
            }
            self.checkpoints.push(next_byte_offset);
        }
    }

    fn invalidate_checkpoints_from(&mut self, byte_offset: u64) {
        if byte_offset >= self.scanned_bytes {
            return;
        }
        let keep = match self.checkpoints.binary_search(&byte_offset) {
            Ok(i) => i + 1,
            Err(i) => i.max(1),
        };
        self.checkpoints.truncate(keep);
        self.scanned_bytes = self.checkpoints.last().copied().unwrap_or(0);
        self.scanned_lines = (self.checkpoints.len() - 1) * self.checkpoint_stride;
    }

    /// Replaces logical byte range `start..end` with `replacement` in O(log P),
    /// returning the exact removed `Vec<Piece>` (zero disk reads for deleted `Disk` spans).
    fn splice_pieces(&mut self, start: usize, end: usize, replacement: Vec<Piece>) -> Vec<Piece> {
        let deleted = self.pieces.splice(start, end, replacement);
        self.total_len = self.pieces.byte_len();
        self.invalidate_checkpoints_from(start as u64);
        deleted
    }

    #[inline]
    fn sync_dirty_mem_o1(&mut self) {
        self.dirty_mem_bytes = self
            .pieces
            .mem_bytes()
            .saturating_add(self.undo_mem_bytes)
            .saturating_add(self.redo_mem_bytes);
    }

    /// Full recompute of `undo_mem_bytes` / `redo_mem_bytes` (only called after save-time
    /// undo materialization/eviction, never on the per-edit hot path).
    fn recompute_dirty_mem_full(&mut self) {
        self.undo_mem_bytes = self.undo_stack.iter().map(PieceUndo::mem_bytes).sum();
        self.redo_mem_bytes = self.redo_stack.iter().map(PieceUndo::mem_bytes).sum();
        self.sync_dirty_mem_o1();
    }
}

/// Read/write disk-backed lazy paged Piece-Table storage with a hard 4 MiB LRU read cache
/// and a 256 MiB dirty-edit RAM ceiling.
#[derive(Debug)]
pub(crate) struct PagedFile {
    /// Backing OS file wrapped in `RwLock<Option<File>>` (read-locked per 64 KiB chunk only,
    /// write-locked briefly during Windows close-rename-reopen save).
    file: RwLock<Option<File>>,
    opened_stat: RwLock<BackingStat>,
    disk_len: RwLock<u64>,
    line_ending: LineEnding,
    state: Mutex<PagedState>,
}

impl std::fmt::Debug for PagedState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PagedState")
            .field("pieces", &self.pieces.piece_count())
            .field("total_len", &self.total_len)
            .field("dirty_mem_bytes", &self.dirty_mem_bytes)
            .field("cached_pages", &self.cache.len())
            .field("checkpoints", &self.checkpoints.len())
            .field("scanned_lines", &self.scanned_lines)
            .finish()
    }
}

impl PagedFile {
    /// Opens a regular file on disk in O(1) time by reading only its first 64 KiB page.
    pub(crate) fn open(path: &Path) -> io::Result<Self> {
        let meta = std::fs::metadata(path)?;
        if !meta.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("not a regular file: {}", path.display()),
            ));
        }
        let file = dream_platform::open_shared_read(path)?;
        let stat = fstat_file(&file)?;
        let len = stat.len;

        let initial_pieces = if len > 0 {
            PieceTree::from_pieces(vec![Piece::Disk {
                offset: 0,
                len: usize::try_from(len).unwrap_or(usize::MAX),
            }])
        } else {
            PieceTree::default()
        };

        let mut state = PagedState {
            pieces: initial_pieces,
            total_len: len,
            undo_mem_bytes: 0,
            redo_mem_bytes: 0,
            dirty_mem_bytes: 0,
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            save_point: Some(0),
            state_id: 0,
            cache: Vec::with_capacity(MAX_CACHED_PAGES),
            checkpoints: vec![0],
            checkpoint_stride: INITIAL_CHECKPOINT_STRIDE,
            scanned_lines: 0,
            scanned_bytes: 0,
        };

        // Read page 0 (up to 64 KiB) to sniff line endings and seed initial line checkpoints.
        let first_len = (len as usize).min(PAGE_SIZE);
        let mut first_page = vec![0u8; first_len];
        let filled = dream_platform::read_at_exact_or_eof(&file, 0, &mut first_page)?;
        first_page.truncate(filled);

        let mut lf = 0usize;
        let mut crlf = 0usize;
        for (i, &b) in first_page.iter().enumerate() {
            if b == b'\n' {
                if i > 0 && first_page[i - 1] == b'\r' {
                    crlf += 1;
                } else {
                    lf += 1;
                }
                state.record_line((i + 1) as u64);
            }
        }
        state.scanned_bytes = first_page.len() as u64;
        if !first_page.is_empty() {
            state.cache.push((0, Arc::from(first_page)));
        }

        let line_ending = match (lf, crlf) {
            (0, 0) => LineEnding::Lf,
            (_, 0) => LineEnding::Lf,
            (0, _) => LineEnding::CrLf,
            _ => LineEnding::Mixed,
        };

        Ok(Self {
            file: RwLock::new(Some(file)),
            opened_stat: RwLock::new(stat),
            disk_len: RwLock::new(len),
            line_ending,
            state: Mutex::new(state),
        })
    }

    #[inline]
    pub(crate) fn len(&self) -> usize {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        usize::try_from(state.total_len).unwrap_or(usize::MAX)
    }

    #[inline]
    pub(crate) fn is_empty(&self) -> bool {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.total_len == 0
    }

    #[inline]
    pub(crate) fn line_ending(&self) -> LineEnding {
        self.line_ending
    }

    pub(crate) fn is_dirty(&self) -> bool {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.save_point != Some(state.undo_stack.len())
    }

    pub(crate) fn current_state_id(&self) -> u64 {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.state_id
    }

    pub(crate) fn force_dirty(&self) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.save_point = None;
    }

    /// Reads disk page `page_idx` from the 4 MiB LRU cache or via a short per-chunk
    /// `RwLock` read on `self.file`.
    fn get_disk_page_locked(&self, state: &mut PagedState, page_idx: u64) -> Arc<[u8]> {
        if let Some(pos) = state.cache.iter().position(|(idx, _)| *idx == page_idx) {
            let entry = state.cache.remove(pos);
            let arc = Arc::clone(&entry.1);
            state.cache.push(entry);
            return arc;
        }
        let disk_len = *self.disk_len.read().unwrap_or_else(|e| e.into_inner());
        let offset = page_idx.saturating_mul(PAGE_SIZE as u64);
        if offset >= disk_len {
            return Arc::from(&[][..]);
        }
        let to_read = ((disk_len - offset) as usize).min(PAGE_SIZE);
        let mut buf = vec![0u8; to_read];
        let filled = {
            let guard = self.file.read().unwrap_or_else(|e| e.into_inner());
            match guard.as_ref() {
                Some(f) => dream_platform::read_at_exact_or_eof(f, offset, &mut buf).unwrap_or(0),
                None => 0,
            }
        };
        buf.truncate(filled);
        let arc: Arc<[u8]> = Arc::from(buf);
        if state.cache.len() >= MAX_CACHED_PAGES {
            state.cache.remove(0);
        }
        state.cache.push((page_idx, Arc::clone(&arc)));
        arc
    }

    /// Reads a slice directly from the backing disk file at `disk_offset` using the LRU cache.
    fn read_disk_range_into(&self, state: &mut PagedState, disk_offset: u64, dst: &mut [u8]) -> usize {
        let mut copied = 0usize;
        while copied < dst.len() {
            let cur = disk_offset + copied as u64;
            let page_idx = cur / PAGE_SIZE as u64;
            let in_page = (cur % PAGE_SIZE as u64) as usize;
            let page = self.get_disk_page_locked(state, page_idx);
            if in_page >= page.len() {
                break;
            }
            let take = (page.len() - in_page).min(dst.len() - copied);
            dst[copied..copied + take].copy_from_slice(&page[in_page..in_page + take]);
            copied += take;
        }
        copied
    }

    /// Reads up to `dst.len()` bytes starting at `logical_offset` across `state.pieces` in O(log P).
    fn read_logical_into(&self, state: &mut PagedState, logical_offset: u64, dst: &mut [u8]) -> usize {
        if logical_offset >= state.total_len || dst.is_empty() {
            return 0;
        }
        let spans = state.pieces.read_spans(logical_offset, dst.len());
        let mut copied = 0usize;
        for sp in spans {
            match sp {
                Piece::Mem(bytes) => {
                    let take = bytes.len().min(dst.len() - copied);
                    dst[copied..copied + take].copy_from_slice(&bytes[..take]);
                    copied += take;
                }
                Piece::Disk { offset, len } => {
                    let take = len.min(dst.len() - copied);
                    let n = self.read_disk_range_into(state, offset, &mut dst[copied..copied + take]);
                    copied += n;
                    if n < take {
                        break;
                    }
                }
            }
        }
        copied
    }

    /// Commits a piece-table edit in O(pieces + inserted.len()), atomically enforcing
    /// the 256 MiB dirty-memory ceiling across live `Piece::Mem` + undo/redo stacks.
    ///
    /// Returns both the event-safe [`ByteEdit`] and the shared `Arc<[u8]>` backing
    /// `Piece::Mem` so crash-recovery journaling shares the same bytes with zero extra copy.
    pub(crate) fn commit_edit(
        &self,
        range: std::ops::Range<usize>,
        inserted: &[u8],
        caret_before: CaretSnapshot,
        caret_after: CaretSnapshot,
    ) -> Result<(ByteEdit, Arc<[u8]>), crate::BufferError> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let len = usize::try_from(state.total_len).unwrap_or(usize::MAX);
        if range.start > range.end || range.end > len {
            return Err(crate::BufferError::InvalidRange {
                start: range.start,
                end: range.end,
                len,
            });
        }
        if state.dirty_mem_bytes.saturating_add(inserted.len()) > MAX_DIRTY_MEMORY_BYTES {
            return Err(crate::BufferError::DirtyMemoryLimitExceeded {
                limit_bytes: MAX_DIRTY_MEMORY_BYTES,
            });
        }

        let inserted_arc: Arc<[u8]> = if inserted.is_empty() {
            Arc::from(&[][..])
        } else {
            Arc::from(inserted)
        };
        let replacement = if inserted_arc.is_empty() {
            Vec::new()
        } else {
            vec![Piece::Mem(Arc::clone(&inserted_arc))]
        };
        let deleted_pieces = state.splice_pieces(range.start, range.end, replacement);

        state.redo_stack.clear();
        state.redo_mem_bytes = 0;
        if let Some(sp) = state.save_point
            && state.undo_stack.len() < sp
        {
            state.save_point = None;
        }
        let undo_entry = PieceUndo {
            start: range.start,
            deleted_pieces,
            inserted_len: inserted.len(),
            caret_before,
            caret_after,
        };
        state.undo_mem_bytes = state.undo_mem_bytes.saturating_add(undo_entry.mem_bytes());
        state.undo_stack.push(undo_entry);
        state.state_id = state.state_id.wrapping_add(1);
        state.sync_dirty_mem_o1();

        Ok((
            ByteEdit {
                deleted_range: range,
                deleted_bytes: Vec::new(), // Avoid materializing multi-MiB deletes in event payloads
                // Cap event-payload copy to 4 KiB so multi-MiB paged inserts don't double RSS
                // inside `KernelEvent::BufferEdited` alongside `Piece::Mem`.
                inserted_bytes: if inserted.len() <= 4096 {
                    inserted.to_vec()
                } else {
                    Vec::new()
                },
            },
            inserted_arc,
        ))
    }

    pub(crate) fn undo(&self) -> Option<(CaretSnapshot, ByteEdit)> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let entry = state.undo_stack.pop()?;
        state.undo_mem_bytes = state.undo_mem_bytes.saturating_sub(entry.mem_bytes());
        let cur_end = entry.start + entry.inserted_len;
        let restored_len: usize = entry.deleted_pieces.iter().map(Piece::len).sum();
        let removed_inserted = state.splice_pieces(entry.start, cur_end, entry.deleted_pieces);
        let restored_bytes = if restored_len > 0 && restored_len <= 1024 * 1024 {
            let mut buf = vec![0u8; restored_len];
            let n = self.read_logical_into(&mut state, entry.start as u64, &mut buf);
            buf.truncate(n);
            buf
        } else {
            Vec::new()
        };
        let redo_entry = PieceUndo {
            start: entry.start,
            deleted_pieces: removed_inserted,
            inserted_len: restored_len,
            caret_before: entry.caret_before,
            caret_after: entry.caret_after,
        };
        state.redo_mem_bytes = state.redo_mem_bytes.saturating_add(redo_entry.mem_bytes());
        state.redo_stack.push(redo_entry);
        state.state_id = state.state_id.wrapping_add(1);
        state.sync_dirty_mem_o1();
        Some((
            entry.caret_before,
            ByteEdit {
                deleted_range: entry.start..cur_end,
                deleted_bytes: Vec::new(),
                inserted_bytes: restored_bytes,
            },
        ))
    }

    /// Pops and reverts the most recent paged transaction WITHOUT pushing to `redo_stack`,
    /// used by atomic multi-buffer workspace edit rollback.
    pub(crate) fn rollback_last_transaction(&self) -> Option<ByteEdit> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let entry = state.undo_stack.pop()?;
        state.undo_mem_bytes = state.undo_mem_bytes.saturating_sub(entry.mem_bytes());
        let cur_end = entry.start + entry.inserted_len;
        let restored_len: usize = entry.deleted_pieces.iter().map(Piece::len).sum();
        let _removed_inserted = state.splice_pieces(entry.start, cur_end, entry.deleted_pieces);
        let restored_bytes = if restored_len > 0 && restored_len <= 1024 * 1024 {
            let mut buf = vec![0u8; restored_len];
            let n = self.read_logical_into(&mut state, entry.start as u64, &mut buf);
            buf.truncate(n);
            buf
        } else {
            Vec::new()
        };
        state.state_id = state.state_id.wrapping_add(1);
        state.sync_dirty_mem_o1();
        Some(ByteEdit {
            deleted_range: entry.start..cur_end,
            deleted_bytes: Vec::new(),
            inserted_bytes: restored_bytes,
        })
    }

    pub(crate) fn redo(&self) -> Option<(CaretSnapshot, ByteEdit)> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let entry = state.redo_stack.pop()?;
        state.redo_mem_bytes = state.redo_mem_bytes.saturating_sub(entry.mem_bytes());
        let cur_end = entry.start + entry.inserted_len;
        let restored_len: usize = entry.deleted_pieces.iter().map(Piece::len).sum();
        let removed_old = state.splice_pieces(entry.start, cur_end, entry.deleted_pieces);
        let restored_bytes = if restored_len > 0 && restored_len <= 1024 * 1024 {
            let mut buf = vec![0u8; restored_len];
            let n = self.read_logical_into(&mut state, entry.start as u64, &mut buf);
            buf.truncate(n);
            buf
        } else {
            Vec::new()
        };
        let undo_entry = PieceUndo {
            start: entry.start,
            deleted_pieces: removed_old,
            inserted_len: restored_len,
            caret_before: entry.caret_before,
            caret_after: entry.caret_after,
        };
        state.undo_mem_bytes = state.undo_mem_bytes.saturating_add(undo_entry.mem_bytes());
        state.undo_stack.push(undo_entry);
        state.state_id = state.state_id.wrapping_add(1);
        state.sync_dirty_mem_o1();
        Some((
            entry.caret_after,
            ByteEdit {
                deleted_range: entry.start..cur_end,
                deleted_bytes: Vec::new(),
                inserted_bytes: restored_bytes,
            },
        ))
    }

    /// Refreshes `opened_stat` from the currently open backing handle (used after
    /// `ConflictResolution::KeepInMemory` so metadata-only touches never trap edits).
    pub(crate) fn refresh_opened_stat(&self) {
        let guard = self.file.read().unwrap_or_else(|e| e.into_inner());
        if let Some(f) = guard.as_ref()
            && let Ok(stat) = fstat_file(f)
            && stat.len == *self.disk_len.read().unwrap_or_else(|e| e.into_inner())
        {
            *self.opened_stat.write().unwrap_or_else(|e| e.into_inner()) = stat;
        }
    }

    /// Atomically streams `[Piece::Disk + Piece::Mem]` to a sibling temp file, verifies
    /// `fstat` pre-save integrity, closes the old backing handle (Windows-safe), renames
    /// over `target`, reopens, and rebases to a single fresh `Piece::Disk`.
    ///
    /// When `allow_metadata_change` is `true` (Save-As to a fresh path), only verifies
    /// that the backing handle's byte length is intact so metadata-only touches (`touch`,
    /// `chmod`, hardlink) never trap unsaved edits.
    pub(crate) fn save_to_path(&self, target: &Path, allow_metadata_change: bool) -> io::Result<()> {
        // 1. Pre-save fstat integrity check on the open backing handle
        let expected_stat = *self.opened_stat.read().unwrap_or_else(|e| e.into_inner());
        {
            let guard = self.file.read().unwrap_or_else(|e| e.into_inner());
            let f = guard
                .as_ref()
                .ok_or_else(|| io::Error::other("backing file handle unavailable"))?;
            let cur_stat = fstat_file(f)?;
            if cur_stat.len != expected_stat.len
                || (!allow_metadata_change && cur_stat != expected_stat)
            {
                return Err(io::Error::other(
                    "backing file was modified or truncated externally before save",
                ));
            }
        }

        // 2. Snapshot pieces + materialize small undo/redo Disk pieces (<= 16 MiB total)
        //    BEFORE closing the old backing file so undo across save still works without
        //    pinning the old deleted inode!
        let (pieces_snap, new_len) = {
            let mut state_guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let state = &mut *state_guard;
            let mut materialized = 0usize;
            for stack in [&mut state.undo_stack, &mut state.redo_stack] {
                let mut kept = Vec::with_capacity(stack.len());
                for mut u in stack.drain(..) {
                    let disk_bytes: usize = u
                        .deleted_pieces
                        .iter()
                        .map(|p| match p {
                            Piece::Disk { len, .. } => *len,
                            Piece::Mem(_) => 0,
                        })
                        .sum();
                    if disk_bytes == 0 {
                        kept.push(u);
                    } else if materialized.saturating_add(disk_bytes) <= UNDO_MATERIALIZE_LIMIT {
                        let mut new_del = Vec::with_capacity(u.deleted_pieces.len());
                        let mut ok = true;
                        for p in u.deleted_pieces {
                            match p {
                                Piece::Mem(b) => new_del.push(Piece::Mem(b)),
                                Piece::Disk { offset, len } => {
                                    let mut buf = vec![0u8; len];
                                    let n = {
                                        let guard =
                                            self.file.read().unwrap_or_else(|e| e.into_inner());
                                        guard
                                            .as_ref()
                                            .and_then(|f| {
                                                dream_platform::read_at_exact_or_eof(
                                                    f, offset, &mut buf,
                                                )
                                                .ok()
                                            })
                                            .unwrap_or(0)
                                    };
                                    if n == len {
                                        materialized += len;
                                        new_del.push(Piece::Mem(Arc::from(buf)));
                                    } else {
                                        ok = false;
                                        break;
                                    }
                                }
                            }
                        }
                        if ok {
                            u.deleted_pieces = new_del;
                            kept.push(u);
                        }
                    }
                    // Giant Disk undo entries (>16 MiB) are evicted per Emacs undo-outer-limit
                }
                *stack = kept;
            }
            (state.pieces.collect_pieces(), state.total_len)
        };

        // 3. Resolve symlinks so DiskRef atomic save updates the real target rather than
        //    silently forking a symlink into a detached regular file, then stream pieces in
        //    64 KiB chunks to an O_EXCL sibling temp file (constant ~64 KiB RAM).
        let resolved_target = if std::fs::symlink_metadata(target)
            .map(|m| m.file_type().is_symlink())
            .unwrap_or(false)
        {
            std::fs::canonicalize(target)?
        } else {
            target.to_path_buf()
        };
        let existing_perms = std::fs::metadata(&resolved_target).ok().map(|m| m.permissions());
        if existing_perms.as_ref().is_some_and(|p| p.readonly()) {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("target file is read-only: {}", resolved_target.display()),
            ));
        }
        let parent = resolved_target
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let file_name = resolved_target
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("dream");
        let pid = std::process::id();
        let (mut out, tmp_path) = {
            let mut created = None;
            let mut last_err = None;
            for attempt in 0u64..64 {
                let nanos = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_nanos() as u64)
                    .unwrap_or(0);
                let candidate =
                    parent.join(format!(".{file_name}.dream-paged-tmp-{pid}-{nanos:x}-{attempt}"));
                let mut opts = std::fs::OpenOptions::new();
                opts.write(true).create_new(true);
                #[cfg(unix)]
                {
                    use std::os::unix::fs::OpenOptionsExt;
                    opts.mode(0o600);
                }
                match opts.open(&candidate) {
                    Ok(f) => {
                        created = Some((f, candidate));
                        break;
                    }
                    Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                        last_err = Some(e);
                    }
                    Err(e) => return Err(e),
                }
            }
            created.ok_or_else(|| {
                last_err.unwrap_or_else(|| io::Error::other("could not create paged temp file"))
            })?
        };
        let stream_res = (|| -> io::Result<()> {
            let mut scratch = vec![0u8; PAGE_SIZE];
            for p in &pieces_snap {
                match p {
                    Piece::Mem(bytes) => out.write_all(bytes)?,
                    Piece::Disk { offset, len } => {
                        let mut rem = *len;
                        let mut cur = *offset;
                        while rem > 0 {
                            let take = rem.min(PAGE_SIZE);
                            let n = {
                                let guard = self.file.read().unwrap_or_else(|e| e.into_inner());
                                let f = guard
                                    .as_ref()
                                    .ok_or_else(|| io::Error::other("backing file closed"))?;
                                dream_platform::read_at_exact_or_eof(f, cur, &mut scratch[..take])?
                            };
                            if n != take {
                                return Err(io::Error::new(
                                    io::ErrorKind::UnexpectedEof,
                                    "backing file truncated during save",
                                ));
                            }
                            out.write_all(&scratch[..n])?;
                            cur += n as u64;
                            rem -= n;
                        }
                    }
                }
            }
            out.sync_all()?;
            drop(out);
            if let Some(perms) = existing_perms {
                let _ = std::fs::set_permissions(&tmp_path, perms);
            }
            Ok(())
        })();
        if let Err(e) = stream_res {
            let _ = std::fs::remove_file(&tmp_path);
            return Err(e);
        }

        // 4. Close old backing handle (Windows rename-over-open-file safety + immediate
        //    Unix inode release), atomically rename tmp -> resolved_target, then reopen & rebase.
        {
            let mut file_guard = self.file.write().unwrap_or_else(|e| e.into_inner());
            let _old_handle = file_guard.take();
            drop(_old_handle);

            if let Err(rename_err) = std::fs::rename(&tmp_path, &resolved_target) {
                let _ = std::fs::remove_file(&tmp_path);
                // Reopen original target and verify fstat matches pre-close stat
                if let Ok(reopened) = dream_platform::open_shared_read(&resolved_target)
                    && fstat_file(&reopened).ok() == Some(expected_stat)
                {
                    *file_guard = Some(reopened);
                }
                return Err(rename_err);
            }

            let fresh = dream_platform::open_shared_read(&resolved_target)?;
            let fresh_stat = fstat_file(&fresh)?;
            *file_guard = Some(fresh);
            *self.opened_stat.write().unwrap_or_else(|e| e.into_inner()) = fresh_stat;
            *self.disk_len.write().unwrap_or_else(|e| e.into_inner()) = fresh_stat.len;
        }

        // 5. Rebase piece table to a single fresh Piece::Disk(0..new_len) and clear stale LRU
        {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            state.pieces = if new_len > 0 {
                PieceTree::from_pieces(vec![Piece::Disk {
                    offset: 0,
                    len: usize::try_from(new_len).unwrap_or(usize::MAX),
                }])
            } else {
                PieceTree::default()
            };
            state.total_len = new_len;
            state.cache.clear();
            state.invalidate_checkpoints_from(0);
            state.save_point = Some(state.undo_stack.len());
            state.recompute_dirty_mem_full();
        }
        Ok(())
    }

    /// Copies bytes in `start..end` using the bounded LRU page cache (hard-capped at
    /// 16 MiB per call so a single range read on a multi-GiB file can never OOM).
    pub(crate) fn slice_bytes(&self, start: usize, end: usize) -> Vec<u8> {
        const MAX_SINGLE_SLICE: u64 = 16 * 1024 * 1024;
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let clamped_start = (start as u64).min(state.total_len);
        let clamped_end = (end as u64)
            .min(state.total_len)
            .min(clamped_start.saturating_add(MAX_SINGLE_SLICE))
            .max(clamped_start);
        let total = (clamped_end - clamped_start) as usize;
        if total == 0 {
            return Vec::new();
        }
        let mut out = vec![0u8; total];
        let filled = self.read_logical_into(&mut state, clamped_start, &mut out);
        out.truncate(filled);
        out
    }

    /// Streams forward from `state.scanned_bytes` in 64 KiB logical chunks (constant 64 KiB RAM).
    fn scan_until_locked(
        &self,
        state: &mut PagedState,
        target_line: Option<usize>,
        target_byte: Option<u64>,
        max_scan_bytes: Option<u64>,
    ) {
        if state.scanned_bytes >= state.total_len {
            return;
        }
        let mut scratch = vec![0u8; PAGE_SIZE];
        let mut scanned_this_call = 0u64;
        while state.scanned_bytes < state.total_len {
            if let Some(limit) = max_scan_bytes
                && scanned_this_call >= limit
            {
                break;
            }
            if let Some(tl) = target_line
                && state.scanned_lines >= tl
            {
                break;
            }
            if let Some(tb) = target_byte
                && state.scanned_bytes >= tb
            {
                break;
            }
            let to_read = ((state.total_len - state.scanned_bytes) as usize).min(PAGE_SIZE);
            let filled = self.read_logical_into(state, state.scanned_bytes, &mut scratch[..to_read]);
            if filled == 0 {
                state.scanned_bytes = state.total_len;
                break;
            }
            let base = state.scanned_bytes;
            for (i, &b) in scratch[..filled].iter().enumerate() {
                if b == b'\n' {
                    state.record_line(base + i as u64 + 1);
                }
            }
            state.scanned_bytes += filled as u64;
            scanned_this_call += filled as u64;
        }
    }

    /// Reads at most `max_bytes` of `line` (stopping at `\n`) and returns
    /// `(line_bytes, ended_with_newline)`.
    pub(crate) fn read_line_capped(&self, line: usize, max_bytes: usize) -> Option<(Vec<u8>, bool)> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let start = if line == 0 {
            0
        } else {
            self.scan_until_locked(&mut state, Some(line), None, None);
            if line > state.scanned_lines {
                return None;
            }
            self.line_start_locked(&mut state, line)
        };
        if start >= state.total_len {
            return None;
        }
        let end = start.saturating_add(max_bytes as u64).min(state.total_len);
        let mut out = Vec::with_capacity(((end - start) as usize).min(4096));
        let mut buf = [0u8; 4096];
        let mut cursor = start;
        let mut ended_with_newline = false;
        while cursor < end {
            let take = ((end - cursor) as usize).min(buf.len());
            let filled = self.read_logical_into(&mut state, cursor, &mut buf[..take]);
            if filled == 0 {
                break;
            }
            if let Some(nl) = buf[..filled].iter().position(|&b| b == b'\n') {
                out.extend_from_slice(&buf[..=nl]);
                ended_with_newline = true;
                break;
            }
            out.extend_from_slice(&buf[..filled]);
            cursor += filled as u64;
        }
        Some((out, ended_with_newline))
    }

    /// Returns the number of known lines (plus 1 sentinel line if unscanned bytes remain).
    pub(crate) fn line_count(&self) -> usize {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.scanned_bytes < state.total_len {
            state.scanned_lines.saturating_add(2)
        } else {
            state.scanned_lines.saturating_add(1)
        }
    }

    /// Returns `true` only once the entire logical document has been scanned for newlines
    /// (`scanned_bytes >= total_len`). Flips back to `false` on edits that invalidate
    /// checkpoints until rescanned.
    pub(crate) fn is_line_count_exact(&self) -> bool {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.scanned_bytes >= state.total_len
    }

    fn line_start_locked(&self, state: &mut PagedState, line: usize) -> u64 {
        if line == 0 {
            return 0;
        }
        self.scan_until_locked(state, Some(line), None, None);
        if line > state.scanned_lines {
            return state.total_len;
        }
        let stride = state.checkpoint_stride;
        let cp_idx = (line / stride).min(state.checkpoints.len() - 1);
        let mut cur_line = cp_idx * stride;
        let mut cursor = state.checkpoints[cp_idx];
        let mut buf = [0u8; 4096];
        while cur_line < line && cursor < state.total_len {
            let take = ((state.total_len - cursor) as usize).min(buf.len());
            let filled = self.read_logical_into(state, cursor, &mut buf[..take]);
            if filled == 0 {
                break;
            }
            for (rel, &b) in buf[..filled].iter().enumerate() {
                if b == b'\n' {
                    cur_line += 1;
                    if cur_line == line {
                        return cursor + rel as u64 + 1;
                    }
                }
            }
            cursor += filled as u64;
        }
        cursor.min(state.total_len)
    }

    pub(crate) fn line_col_to_byte(&self, line: usize, col: usize) -> usize {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let start = self.line_start_locked(&mut state, line);
        let next = self.line_start_locked(&mut state, line + 1);
        let line_len = next.saturating_sub(start) as usize;
        let total = usize::try_from(state.total_len).unwrap_or(usize::MAX);
        (start as usize).saturating_add(col.min(line_len)).min(total)
    }

    pub(crate) fn byte_to_line_col(&self, byte: usize) -> (usize, usize) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let target = (byte as u64).min(state.total_len);
        self.scan_until_locked(&mut state, None, Some(target), None);

        let stride = state.checkpoint_stride;
        let cp_idx = match state.checkpoints.binary_search(&target) {
            Ok(i) => return (i * stride, 0),
            Err(i) => i.saturating_sub(1),
        };
        let mut cur_line = cp_idx * stride;
        let mut line_start = state.checkpoints[cp_idx];
        let mut cursor = line_start;
        let mut buf = [0u8; 4096];
        while cursor < target {
            let take = ((target - cursor) as usize).min(buf.len());
            let filled = self.read_logical_into(&mut state, cursor, &mut buf[..take]);
            if filled == 0 {
                break;
            }
            for (rel, &b) in buf[..filled].iter().enumerate() {
                if b == b'\n' {
                    cur_line += 1;
                    line_start = cursor + rel as u64 + 1;
                }
            }
            cursor += filled as u64;
        }
        (cur_line, (target - line_start) as usize)
    }

    pub(crate) fn byte_to_utf16_pos(&self, byte: usize) -> (u32, u32) {
        let (line, col_bytes) = self.byte_to_line_col(byte);
        let start = self.line_col_to_byte(line, 0);
        let slice = self.slice_bytes(start, start.saturating_add(col_bytes));
        let text = String::from_utf8_lossy(&slice);
        let utf16_col: usize = text.chars().map(char::len_utf16).sum();
        (line as u32, utf16_col as u32)
    }

    pub(crate) fn utf16_pos_to_byte(&self, line: u32, col_utf16: u32) -> usize {
        let start = self.line_col_to_byte(line as usize, 0);
        let end = self.line_col_to_byte(line as usize + 1, 0);
        let capped_end = end.min(start.saturating_add(1024 * 1024));
        let slice = self.slice_bytes(start, capped_end);
        let text = String::from_utf8_lossy(&slice);
        let mut acc = 0u32;
        for (byte_idx, ch) in text.char_indices() {
            if acc >= col_utf16 {
                return start + byte_idx;
            }
            acc += ch.len_utf16() as u32;
        }
        start + slice.len()
    }

    /// Streams 64 KiB logical chunks across `[Piece::Disk + Piece::Mem]` (constant ~64 KiB RAM).
    pub(crate) fn find_bytes(&self, start_offset: usize, needle: &[u8], wrap: bool) -> Option<usize> {
        let total_len = {
            let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            state.total_len
        };
        if needle.is_empty() || needle.len() as u64 > total_len {
            return None;
        }
        let start = (start_offset as u64).min(total_len);
        if let Some(pos) = self.scan_find_range(start, total_len, needle) {
            return Some(pos);
        }
        if wrap && start > 0 {
            let wrap_end = start
                .saturating_add(needle.len().saturating_sub(1) as u64)
                .min(total_len);
            return self.scan_find_range(0, wrap_end, needle);
        }
        None
    }

    fn scan_find_range(&self, start: u64, end: u64, needle: &[u8]) -> Option<usize> {
        let nlen = needle.len();
        if end.saturating_sub(start) < nlen as u64 {
            return None;
        }
        let overlap = nlen.saturating_sub(1);
        let chunk_cap = PAGE_SIZE.max(nlen);
        let mut buf = vec![0u8; overlap + chunk_cap];
        let mut carry = 0usize;
        let mut cursor = start;
        let first = needle[0];

        while cursor < end {
            let to_read = ((end - cursor) as usize).min(chunk_cap);
            let filled = {
                let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
                self.read_logical_into(&mut state, cursor, &mut buf[carry..carry + to_read])
            };
            if filled == 0 {
                break;
            }
            let total = carry + filled;
            let hay = &buf[..total];
            let base_offset = cursor - carry as u64;
            let mut pos = 0usize;
            while pos + nlen <= hay.len() {
                let Some(rel) = hay[pos..=hay.len() - nlen].iter().position(|&b| b == first) else {
                    break;
                };
                let idx = pos + rel;
                if &hay[idx..idx + nlen] == needle {
                    return usize::try_from(base_offset + idx as u64).ok();
                }
                pos = idx + 1;
            }
            cursor += filled as u64;
            if overlap > 0 {
                let keep = overlap.min(total);
                buf.copy_within(total - keep..total, 0);
                carry = keep;
            }
        }
        None
    }

    /// Captures a lightweight, zero-copy snapshot of `[Piece::Disk + Piece::Mem]` for
    /// off-thread atomic streaming save (`dream-sdk::async_api`).
    ///
    /// Verifies `fstat` immediately so external truncation/modification is rejected
    /// before any background worker starts.
    pub(crate) fn capture_async_save(
        this: &Arc<Self>,
        allow_metadata_change: bool,
    ) -> Result<PagedAsyncSave, PagedSaveError> {
        let expected_stat = *this.opened_stat.read().unwrap_or_else(|e| e.into_inner());
        {
            let guard = this.file.read().unwrap_or_else(|e| e.into_inner());
            let f = guard
                .as_ref()
                .ok_or_else(|| PagedSaveError::Io(io::Error::other("backing file handle unavailable")))?;
            let cur_stat = fstat_file(f).map_err(PagedSaveError::Io)?;
            if cur_stat.len != expected_stat.len
                || (!allow_metadata_change && cur_stat != expected_stat)
            {
                return Err(PagedSaveError::Conflict);
            }
        }
        let (pieces, total_len) = {
            let state = this.state.lock().unwrap_or_else(|e| e.into_inner());
            (state.pieces.collect_pieces(), state.total_len)
        };
        Ok(PagedAsyncSave {
            paged: Arc::clone(this),
            pieces,
            total_len,
            expected_stat,
            allow_metadata_change,
        })
    }

    /// Rebases this `PagedFile` onto the freshly saved file at `resolved_target` once
    /// an off-thread async save commits with `exact_rev_match == true`.
    ///
    /// Materializes small (`<= 16 MiB`) `Piece::Disk` undo entries from the still-open
    /// old handle before swapping handles so old unlinked inodes are freed immediately
    /// while undo across save keeps working.
    pub(crate) fn rebase_after_async_save(
        &self,
        resolved_target: &Path,
        new_len: u64,
    ) -> io::Result<()> {
        // 1. Materialize small undo/redo Disk pieces while the old handle is still open
        {
            let mut state_guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let state = &mut *state_guard;
            let mut materialized = 0usize;
            for stack in [&mut state.undo_stack, &mut state.redo_stack] {
                let mut kept = Vec::with_capacity(stack.len());
                for mut u in stack.drain(..) {
                    let disk_bytes: usize = u
                        .deleted_pieces
                        .iter()
                        .map(|p| match p {
                            Piece::Disk { len, .. } => *len,
                            Piece::Mem(_) => 0,
                        })
                        .sum();
                    if disk_bytes == 0 {
                        kept.push(u);
                    } else if materialized.saturating_add(disk_bytes) <= UNDO_MATERIALIZE_LIMIT {
                        let mut new_del = Vec::with_capacity(u.deleted_pieces.len());
                        let mut ok = true;
                        for p in u.deleted_pieces {
                            match p {
                                Piece::Mem(b) => new_del.push(Piece::Mem(b)),
                                Piece::Disk { offset, len } => {
                                    let mut buf = vec![0u8; len];
                                    let n = {
                                        let guard =
                                            self.file.read().unwrap_or_else(|e| e.into_inner());
                                        guard
                                            .as_ref()
                                            .and_then(|f| {
                                                dream_platform::read_at_exact_or_eof(
                                                    f, offset, &mut buf,
                                                )
                                                .ok()
                                            })
                                            .unwrap_or(0)
                                    };
                                    if n == len {
                                        materialized += len;
                                        new_del.push(Piece::Mem(Arc::from(buf)));
                                    } else {
                                        ok = false;
                                        break;
                                    }
                                }
                            }
                        }
                        if ok {
                            u.deleted_pieces = new_del;
                            kept.push(u);
                        }
                    }
                }
                *stack = kept;
            }
        }

        // 2. Open fresh backing handle and release old unlinked inode
        let fresh = dream_platform::open_shared_read(resolved_target)?;
        let fresh_stat = fstat_file(&fresh)?;
        {
            let mut file_guard = self.file.write().unwrap_or_else(|e| e.into_inner());
            *file_guard = Some(fresh);
            *self.opened_stat.write().unwrap_or_else(|e| e.into_inner()) = fresh_stat;
            *self.disk_len.write().unwrap_or_else(|e| e.into_inner()) = fresh_stat.len;
        }

        // 3. Rebase PieceTree to a single fresh Piece::Disk(0..new_len) and clear stale LRU
        {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            state.pieces = if new_len > 0 {
                PieceTree::from_pieces(vec![Piece::Disk {
                    offset: 0,
                    len: usize::try_from(new_len).unwrap_or(usize::MAX),
                }])
            } else {
                PieceTree::default()
            };
            state.total_len = new_len;
            state.cache.clear();
            state.invalidate_checkpoints_from(0);
            state.save_point = Some(state.undo_stack.len());
            state.recompute_dirty_mem_full();
        }
        Ok(())
    }

    /// Marks the paged buffer dirty after an async save completed for an older revision
    /// (user edits arrived while the background save was streaming).
    ///
    /// On Unix, our own atomic `rename(2)` over the target decrements `nlink` of the
    /// still-open old backing inode from 1 to 0, which bumps its `ctime` even though its
    /// bytes and `mtime` are untouched. Refresh `opened_stat` if `(len, mtime)` still
    /// match so the follow-up save for the newer revision doesn't trip a false `DiskConflict`
    /// (while external edits to the path on disk remain caught by `last_disk_meta`).
    pub(crate) fn mark_dirty_after_concurrent_async_save(&self) {
        {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            state.save_point = None;
        }
        let prev = *self.opened_stat.read().unwrap_or_else(|e| e.into_inner());
        let guard = self.file.read().unwrap_or_else(|e| e.into_inner());
        if let Some(f) = guard.as_ref()
            && let Ok(cur) = fstat_file(f)
            && cur.len == prev.len
            && cur.mtime == prev.mtime
        {
            *self.opened_stat.write().unwrap_or_else(|e| e.into_inner()) = cur;
        }
    }

    /// Captures a lightweight, zero-copy `PieceTree` snapshot for off-thread cancellable
    /// streaming search (`dream-sdk::async_api`).
    pub(crate) fn capture_async_search(this: &Arc<Self>) -> PagedAsyncSearch {
        let (pieces, total_len) = {
            let state = this.state.lock().unwrap_or_else(|e| e.into_inner());
            (state.pieces.clone(), state.total_len)
        };
        PagedAsyncSearch {
            paged: Arc::clone(this),
            pieces,
            total_len,
        }
    }
}

/// Errors produced by an off-thread disk-paged atomic save.
#[doc(hidden)]
#[derive(Debug)]
pub enum PagedSaveError {
    Cancelled,
    Conflict,
    Io(io::Error),
}

/// Output of a completed off-thread disk-paged atomic save.
#[doc(hidden)]
#[derive(Debug, Clone)]
pub struct PagedSaveResult {
    pub fingerprint: crate::DiskFingerprint,
    pub resolved_target: PathBuf,
    pub new_len: u64,
}

/// Opaque zero-copy snapshot for streaming an atomic save of a `>64 MiB` disk-paged buffer
/// on a background worker thread without blocking the UI thread or materializing the file.
#[doc(hidden)]
pub struct PagedAsyncSave {
    paged: Arc<PagedFile>,
    pieces: Vec<Piece>,
    total_len: u64,
    expected_stat: BackingStat,
    allow_metadata_change: bool,
}

impl std::fmt::Debug for PagedAsyncSave {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PagedAsyncSave")
            .field("piece_count", &self.pieces.len())
            .field("total_len", &self.total_len)
            .finish()
    }
}

impl PagedAsyncSave {
    /// Streams `[Piece::Disk + Piece::Mem]` in 64 KiB chunks into an `O_EXCL` `0600` sibling
    /// temp file (checking `cancel` every 64 KiB BEFORE `rename(2)`), preserves symlinks
    /// (`truename` routing), re-checks `fstat`, and atomically renames over the target.
    pub fn execute_cancellable(
        &self,
        target: &Path,
        cancel: &AtomicBool,
    ) -> Result<PagedSaveResult, PagedSaveError> {
        if cancel.load(Ordering::Acquire) {
            return Err(PagedSaveError::Cancelled);
        }

        // Resolve symlinks (truename routing) so saving preserves the symlink itself
        let resolved_target = if std::fs::symlink_metadata(target)
            .map(|m| m.file_type().is_symlink())
            .unwrap_or(false)
        {
            std::fs::canonicalize(target).map_err(PagedSaveError::Io)?
        } else {
            target.to_path_buf()
        };

        let existing_perms = std::fs::metadata(&resolved_target)
            .ok()
            .map(|m| m.permissions());
        if existing_perms.as_ref().is_some_and(|p| p.readonly()) {
            return Err(PagedSaveError::Io(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("target file is read-only: {}", resolved_target.display()),
            )));
        }

        let parent = resolved_target
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let file_name = resolved_target
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("dream");
        let pid = std::process::id();

        let (mut out, tmp_path) = {
            let mut created = None;
            let mut last_err = None;
            for attempt in 0u64..64 {
                let seq = PAGED_TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
                let nanos = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_nanos() as u64)
                    .unwrap_or(0);
                let candidate = parent.join(format!(
                    ".{file_name}.dream-paged-tmp-{pid}-{nanos:x}-{seq}-{attempt}"
                ));
                let mut opts = std::fs::OpenOptions::new();
                opts.write(true).create_new(true);
                #[cfg(unix)]
                {
                    use std::os::unix::fs::OpenOptionsExt;
                    opts.mode(0o600);
                }
                match opts.open(&candidate) {
                    Ok(f) => {
                        created = Some((f, candidate));
                        break;
                    }
                    Err(e) if e.kind() == io::ErrorKind::AlreadyExists => last_err = Some(e),
                    Err(e) => return Err(PagedSaveError::Io(e)),
                }
            }
            created.ok_or_else(|| {
                PagedSaveError::Io(
                    last_err.unwrap_or_else(|| io::Error::other("could not create paged temp file")),
                )
            })?
        };

        // Phase A (cancellable): stream 64 KiB chunks + compute FastHash128 in one pass
        let mut hasher = crate::hash::FastHash128::new();
        let stream_res = (|| -> Result<(), PagedSaveError> {
            let mut scratch = vec![0u8; PAGE_SIZE];
            for p in &self.pieces {
                match p {
                    Piece::Mem(bytes) => {
                        for chunk in bytes.chunks(PAGE_SIZE) {
                            if cancel.load(Ordering::Acquire) {
                                return Err(PagedSaveError::Cancelled);
                            }
                            out.write_all(chunk).map_err(PagedSaveError::Io)?;
                            hasher.update(chunk);
                        }
                    }
                    Piece::Disk { offset, len } => {
                        let mut rem = *len;
                        let mut cur = *offset;
                        while rem > 0 {
                            if cancel.load(Ordering::Acquire) {
                                return Err(PagedSaveError::Cancelled);
                            }
                            let take = rem.min(PAGE_SIZE);
                            let n = {
                                let guard =
                                    self.paged.file.read().unwrap_or_else(|e| e.into_inner());
                                let f = guard.as_ref().ok_or_else(|| {
                                    PagedSaveError::Io(io::Error::other("backing file closed"))
                                })?;
                                dream_platform::read_at_exact_or_eof(f, cur, &mut scratch[..take])
                                    .map_err(PagedSaveError::Io)?
                            };
                            if n != take {
                                return Err(PagedSaveError::Conflict);
                            }
                            out.write_all(&scratch[..n]).map_err(PagedSaveError::Io)?;
                            hasher.update(&scratch[..n]);
                            cur += n as u64;
                            rem -= n;
                        }
                    }
                }
            }
            if cancel.load(Ordering::Acquire) {
                return Err(PagedSaveError::Cancelled);
            }
            out.sync_all().map_err(PagedSaveError::Io)?;
            Ok(())
        })();
        drop(out);

        if let Err(err) = stream_res {
            let _ = std::fs::remove_file(&tmp_path);
            return Err(err);
        }

        if let Some(perms) = existing_perms {
            let _ = std::fs::set_permissions(&tmp_path, perms);
        }

        // Re-verify backing handle fstat right before atomic rename(2)
        {
            let guard = self.paged.file.read().unwrap_or_else(|e| e.into_inner());
            let cur_stat = guard
                .as_ref()
                .ok_or_else(|| PagedSaveError::Io(io::Error::other("backing file closed")))
                .and_then(|f| fstat_file(f).map_err(PagedSaveError::Io));
            match cur_stat {
                Ok(stat)
                    if stat.len == self.expected_stat.len
                        && (self.allow_metadata_change || stat == self.expected_stat) => {}
                Ok(_) => {
                    let _ = std::fs::remove_file(&tmp_path);
                    return Err(PagedSaveError::Conflict);
                }
                Err(e) => {
                    let _ = std::fs::remove_file(&tmp_path);
                    return Err(e);
                }
            }
        }

        // Final pre-commit cancel check right before atomic rename(2)
        if cancel.load(Ordering::Acquire) {
            let _ = std::fs::remove_file(&tmp_path);
            return Err(PagedSaveError::Cancelled);
        }

        // Phase B (point of no return): atomic rename(2)
        #[cfg(unix)]
        {
            if let Err(e) = std::fs::rename(&tmp_path, &resolved_target) {
                let _ = std::fs::remove_file(&tmp_path);
                return Err(PagedSaveError::Io(e));
            }
        }
        #[cfg(not(unix))]
        {
            let mut file_guard = self.paged.file.write().unwrap_or_else(|e| e.into_inner());
            let _old_handle = file_guard.take();
            drop(_old_handle);
            if let Err(rename_err) = std::fs::rename(&tmp_path, &resolved_target) {
                let _ = std::fs::remove_file(&tmp_path);
                if let Ok(reopened) = dream_platform::open_shared_read(&resolved_target)
                    && fstat_file(&reopened).ok() == Some(self.expected_stat)
                {
                    *file_guard = Some(reopened);
                }
                return Err(PagedSaveError::Io(rename_err));
            }
            if let Ok(fresh) = dream_platform::open_shared_read(&resolved_target) {
                if let Ok(fresh_stat) = fstat_file(&fresh) {
                    *self
                        .paged
                        .opened_stat
                        .write()
                        .unwrap_or_else(|e| e.into_inner()) = fresh_stat;
                }
                *file_guard = Some(fresh);
            }
        }

        Ok(PagedSaveResult {
            fingerprint: crate::DiskFingerprint {
                len: self.total_len,
                hash128: hasher.finalize(),
            },
            resolved_target,
            new_len: self.total_len,
        })
    }
}

/// Marker error returned when a cancellable paged search is cancelled or superseded.
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SearchCancelled;

/// Opaque zero-copy `PieceTree` snapshot for streaming cancellable off-thread search on
/// `>64 MiB` disk-paged buffers (constant ~128 KiB RAM, zero UI lock contention).
#[doc(hidden)]
pub struct PagedAsyncSearch {
    paged: Arc<PagedFile>,
    pieces: PieceTree,
    total_len: u64,
}

impl std::fmt::Debug for PagedAsyncSearch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PagedAsyncSearch")
            .field("total_len", &self.total_len)
            .finish()
    }
}

impl PagedAsyncSearch {
    /// Streams logical bytes in 64 KiB chunks checking `is_stale()` every chunk.
    /// Returns `Err(SearchCancelled)` when cancelled/stale, or `Ok(Some(offset))` / `Ok(None)`.
    pub fn search_cancellable(
        &self,
        start_offset: usize,
        needle: &[u8],
        wrap: bool,
        is_stale: &dyn Fn() -> bool,
    ) -> Result<Option<usize>, SearchCancelled> {
        if is_stale() {
            return Err(SearchCancelled);
        }
        if needle.is_empty() || needle.len() as u64 > self.total_len {
            return Ok(None);
        }
        let start = (start_offset as u64).min(self.total_len);
        if let Some(pos) = self.scan_range(start, self.total_len, needle, is_stale)? {
            return Ok(Some(pos));
        }
        if wrap && start > 0 {
            let wrap_end = start
                .saturating_add(needle.len().saturating_sub(1) as u64)
                .min(self.total_len);
            if let Some(pos) = self.scan_range(0, wrap_end, needle, is_stale)? {
                return Ok(Some(pos));
            }
        }
        Ok(None)
    }

    fn read_logical_direct(&self, logical_offset: u64, dst: &mut [u8]) -> usize {
        if dst.is_empty() || logical_offset >= self.total_len {
            return 0;
        }
        let spans = self.pieces.read_spans(logical_offset, dst.len());
        let mut written = 0usize;
        for sp in spans {
            if written >= dst.len() {
                break;
            }
            match sp {
                Piece::Mem(bytes) => {
                    let take = bytes.len().min(dst.len() - written);
                    dst[written..written + take].copy_from_slice(&bytes[..take]);
                    written += take;
                }
                Piece::Disk { offset, len } => {
                    let take = len.min(dst.len() - written);
                    let n = {
                        let guard = self.paged.file.read().unwrap_or_else(|e| e.into_inner());
                        guard
                            .as_ref()
                            .and_then(|f| {
                                dream_platform::read_at_exact_or_eof(
                                    f,
                                    offset,
                                    &mut dst[written..written + take],
                                )
                                .ok()
                            })
                            .unwrap_or(0)
                    };
                    written += n;
                    if n < take {
                        break;
                    }
                }
            }
        }
        written
    }

    fn scan_range(
        &self,
        start: u64,
        end: u64,
        needle: &[u8],
        is_stale: &dyn Fn() -> bool,
    ) -> Result<Option<usize>, SearchCancelled> {
        let nlen = needle.len();
        if end.saturating_sub(start) < nlen as u64 {
            return Ok(None);
        }
        let overlap = nlen.saturating_sub(1);
        let chunk_cap = PAGE_SIZE.max(nlen);
        let mut buf = vec![0u8; overlap + chunk_cap];
        let mut carry = 0usize;
        let mut cursor = start;
        let first = needle[0];

        while cursor < end {
            if is_stale() {
                return Err(SearchCancelled);
            }
            let to_read = ((end - cursor) as usize).min(chunk_cap);
            let filled = self.read_logical_direct(cursor, &mut buf[carry..carry + to_read]);
            if filled == 0 {
                break;
            }
            let total = carry + filled;
            let hay = &buf[..total];
            let base_offset = cursor - carry as u64;
            let mut pos = 0usize;
            while pos + nlen <= hay.len() {
                let Some(rel) = hay[pos..=hay.len() - nlen].iter().position(|&b| b == first) else {
                    break;
                };
                let idx = pos + rel;
                if &hay[idx..idx + nlen] == needle {
                    return Ok(usize::try_from(base_offset + idx as u64).ok());
                }
                pos = idx + 1;
            }
            cursor += filled as u64;
            if overlap > 0 {
                let keep = overlap.min(total);
                buf.copy_within(total - keep..total, 0);
                carry = keep;
            }
        }
        Ok(None)
    }
}
