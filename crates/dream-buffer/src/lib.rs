#![forbid(unsafe_code)]

//! Raw-byte, encoding-aware editing buffer backed by a persistent Copy-on-Write
//! B-tree byte rope (`ByteRope`) with lossless line patching, O(log N) UTF-8/UTF-16
//! indexing, tracked marks, O(1) snapshot creation, undo/redo tree, and
//! checksummed crash-recovery snapshots.

pub mod charset;
pub mod hash;
pub mod history;
pub mod line_index;
pub mod marks;
#[cfg(not(target_arch = "wasm32"))]
mod paged_file;
#[cfg(not(target_arch = "wasm32"))]
mod piece_tree;
#[cfg(not(target_arch = "wasm32"))]
pub mod recovery;
pub mod rope;

pub use charset::{
    BufferError, CharsetId, Editability, LineEnding, SOFT_HEAP_WARN_BYTES, TIER_A_MAX_BYTES,
    decode_bytes_lossless, detect_charset_and_editability, detect_line_ending, encode_str_lossless,
    validate_utf8_and_line_ending_chunks,
};
pub use history::{BufferRev, ByteEdit, CaretSnapshot, History};
pub use line_index::LineIndex;
pub use marks::{Bias, MarkId, MarkStore};
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)]
pub use paged_file::{PagedAsyncSave, PagedAsyncSearch, PagedSaveError, PagedSaveResult};
pub use rope::{ByteRope, ChunkIter};

use serde::{Deserialize, Serialize};
use std::ops::Range;
use std::sync::Arc;

#[cfg(not(target_arch = "wasm32"))]
use std::io;
#[cfg(not(target_arch = "wasm32"))]
use std::path::Path;

/// Unflushed crash-recovery journal delta sharing `Arc<[u8]>` with `Piece::Mem`
/// so large inserts never double RAM before flush.
#[derive(Debug, Clone)]
pub struct PendingJournalEdit {
    pub deleted_range: Range<usize>,
    pub inserted: Arc<[u8]>,
}

/// Non-cryptographic 128-bit content fingerprint (dual-seed XXH64 + byte length)
/// used to detect accidental or concurrent external disk modifications (~10× faster
/// than software SHA-256). Not an adversarial MAC.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct DiskFingerprint {
    pub len: u64,
    pub hash128: [u8; 16],
}

impl DiskFingerprint {
    #[must_use]
    pub fn from_bytes(bytes: &[u8]) -> Self {
        Self {
            len: bytes.len() as u64,
            hash128: hash::fast_hash128(bytes),
        }
    }

    #[must_use]
    pub fn from_rope(rope: &ByteRope) -> Self {
        let mut hasher = hash::FastHash128::new();
        for chunk in rope.chunks() {
            hasher.update(chunk);
        }
        Self {
            len: rope.len() as u64,
            hash128: hasher.finalize(),
        }
    }

    /// Streams `path` in 64 KiB chunks to compute its 128-bit fingerprint without
    /// allocating a full-file buffer in memory.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn from_path(path: &Path) -> io::Result<Self> {
        use std::io::Read;
        let file = std::fs::File::open(path)?;
        let mut reader = io::BufReader::with_capacity(64 * 1024, file);
        let mut hasher = hash::FastHash128::new();
        let mut buf = [0u8; 64 * 1024];
        let mut total = 0u64;
        loop {
            let n = reader.read(&mut buf)?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
            total += n as u64;
        }
        Ok(Self {
            len: total,
            hash128: hasher.finalize(),
        })
    }
}

/// Immutable, thread-safe (`Send + Sync`) snapshot of buffer bytes at a specific revision.
///
/// Created in **O(1)** via `Arc::clone` of the B-tree root; subsequent edits to
/// the source [`EditBuffer`] share all untouched pages via copy-on-write on only
/// the O(log N) modified path.
#[derive(Debug, Clone)]
pub struct BufferSnapshot {
    rope: ByteRope,
    rev: BufferRev,
}

impl BufferSnapshot {
    #[must_use]
    pub fn slice_bytes(&self, range: Range<usize>) -> Vec<u8> {
        self.rope.slice_bytes(range)
    }

    #[must_use]
    pub fn to_bytes(&self) -> Vec<u8> {
        self.rope.to_bytes()
    }

    #[must_use]
    pub fn chunks(&self) -> ChunkIter<'_> {
        self.rope.chunks()
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.rope.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.rope.is_empty()
    }

    #[must_use]
    pub const fn rev(&self) -> BufferRev {
        self.rev
    }

    /// Returns the underlying root `Arc` pointer for verifying O(1) snapshot sharing.
    #[must_use]
    pub fn root_ptr(&self) -> *const () {
        self.rope.root_ptr()
    }
}

/// Raw-byte, encoding-aware editing buffer backed by a 4 KiB-paged CoW B-tree [`ByteRope`].
#[derive(Debug, Clone)]
pub struct EditBuffer {
    rope: ByteRope,
    #[cfg(not(target_arch = "wasm32"))]
    paged_file: Option<Arc<paged_file::PagedFile>>,
    charset: CharsetId,
    line_ending: LineEnding,
    editability: Editability,
    marks: MarkStore,
    history: History,
    rev: BufferRev,
    disk_fingerprint: Option<DiskFingerprint>,
    /// Unflushed byte-edit deltas awaiting incremental crash-recovery journal append.
    pending_journal_edits: Vec<PendingJournalEdit>,
    /// True if an unrecorded raw edit or reload requires a full snapshot/journal reset.
    journal_needs_reset: bool,
    /// True when the on-disk base diverged (e.g. `KeepInMemory` conflict resolution),
    /// forcing full-snapshot fallback until the next clean save.
    journal_force_snapshot: bool,
}

impl EditBuffer {
    /// Creates an in-memory buffer from `raw` bytes, auto-detecting charset,
    /// editability, and line endings.
    #[must_use]
    pub fn from_bytes(raw: &[u8]) -> Self {
        let (charset, editability) = detect_charset_and_editability(raw);
        let line_ending = if editability == Editability::EditableText {
            decode_bytes_lossless(charset, raw)
                .map(|s| detect_line_ending(&s))
                .unwrap_or(LineEnding::Lf)
        } else {
            LineEnding::Lf
        };
        Self {
            rope: ByteRope::from_bytes(raw),
            #[cfg(not(target_arch = "wasm32"))]
            paged_file: None,
            charset,
            line_ending,
            editability,
            marks: MarkStore::default(),
            history: History::new(),
            rev: BufferRev(0),
            disk_fingerprint: None,
            pending_journal_edits: Vec::new(),
            journal_needs_reset: true,
            journal_force_snapshot: false,
        }
    }

    /// Maximum file size loaded into heap memory by [`Self::load_path`] (256 MiB).
    /// Larger regular files automatically use the disk-backed lazy paged tier (4 MiB LRU).
    pub const MAX_LOAD_BYTES: u64 = 256 * 1024 * 1024;

    /// Maximum single byte-range slice read from a file-backed `>256 MiB` buffer (16 MiB).
    pub const MAX_PAGED_SLICE_BYTES: usize = 16 * 1024 * 1024;

    /// Loads a regular file from disk and records its [`DiskFingerprint`].
    ///
    /// - Rejects special files (`/dev/zero`, FIFOs, sockets, devices) and files
    ///   exceeding [`Self::MAX_LOAD_BYTES`] with `InvalidInput` so they cannot OOM
    ///   or hang the process.
    /// - Files larger than [`TIER_A_MAX_BYTES`] stream directly into 4 KiB `ByteRope`
    ///   leaves via a 64 KiB `BufReader` without allocating a contiguous full-file `Vec<u8>`.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn load_path(path: &Path) -> io::Result<Self> {
        let meta = std::fs::metadata(path)?;
        if !meta.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("not a regular file: {}", path.display()),
            ));
        }
        if meta.len() > SOFT_HEAP_WARN_BYTES as u64 {
            // QEmacs-style disk-backed lazy Piece-Table tier for all files > 64 MiB
            // (100 MiB, 300 MiB, 500 MiB, 1 GiB+): O(1) open (~1-3 ms, ~4 MB RSS),
            // hard 4 MiB LRU read cache, and OOM-safe F5 Piece-Table editing.
            let pf = Arc::new(paged_file::PagedFile::open(path)?);
            let line_ending = pf.line_ending();
            return Ok(Self {
                rope: ByteRope::new(),
                paged_file: Some(pf),
                charset: CharsetId::RawBinary,
                line_ending,
                editability: Editability::LargeFileReadOnly,
                marks: MarkStore::default(),
                history: History::new(),
                rev: BufferRev(0),
                disk_fingerprint: None,
                pending_journal_edits: Vec::new(),
                journal_needs_reset: true,
                journal_force_snapshot: false,
            });
        }
        if meta.len() as usize > TIER_A_MAX_BYTES {
            let file = std::fs::File::open(path)?;
            let reader = io::BufReader::with_capacity(64 * 1024, file);
            let (rope, len, hash128) = ByteRope::from_reader(reader)?;
            // Files up to SOFT_HEAP_WARN_BYTES (64 MiB) stream-validate UTF-8 with
            // zero full-file allocation so large UTF-8 text files are directly editable
            // in O(log N) backed by incremental crash-recovery journaling.
            let (charset, line_ending, editability) =
                match validate_utf8_and_line_ending_chunks(rope.chunks()) {
                    Some(eol) => (CharsetId::Utf8, eol, Editability::EditableText),
                    None => (
                        CharsetId::RawBinary,
                        LineEnding::Lf,
                        Editability::InvalidBytesReadOnlyOrHex,
                    ),
                };
            return Ok(Self {
                rope,
                paged_file: None,
                charset,
                line_ending,
                editability,
                marks: MarkStore::default(),
                history: History::new(),
                rev: BufferRev(0),
                disk_fingerprint: Some(DiskFingerprint { len, hash128 }),
                pending_journal_edits: Vec::new(),
                journal_needs_reset: true,
                journal_force_snapshot: false,
            });
        }
        let raw = std::fs::read(path)?;
        let fp = DiskFingerprint::from_bytes(&raw);
        let mut buf = Self::from_bytes(&raw);
        buf.disk_fingerprint = Some(fp);
        Ok(buf)
    }

    /// Atomically saves the buffer's raw bytes to `path` by streaming 4 KiB rope
    /// chunks directly to the temp file while fusing SHA-256 fingerprinting into
    /// the same single pass (no full-buffer copy, no second hash traversal).
    #[cfg(not(target_arch = "wasm32"))]
    pub fn save_to_path(&mut self, path: &Path) -> io::Result<()> {
        self.save_to_path_with_opts(path, false)
    }

    /// Atomically saves the buffer to `path`. When `allow_metadata_change` is `true`
    /// (Save-As to a new path), a disk-backed `PagedFile` allows metadata-only `touch`/
    /// `chmod` changes as long as the backing file length is intact.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn save_to_path_with_opts(
        &mut self,
        path: &Path,
        allow_metadata_change: bool,
    ) -> io::Result<()> {
        if let Some(pf) = &self.paged_file {
            if self.editability != Editability::EditableText {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "disk-paged buffer is read-only (enable editing with F5 first)",
                ));
            }
            pf.save_to_path(path, allow_metadata_change)?;
            self.pending_journal_edits.clear();
            self.journal_needs_reset = true;
            self.journal_force_snapshot = false;
            self.disk_fingerprint = None;
            return Ok(());
        }
        let mut hasher = hash::FastHash128::new();
        let mut total_len = 0u64;
        dream_platform::atomic_write_chunks(
            path,
            self.rope.chunks().inspect(|chunk| {
                hasher.update(chunk);
                total_len += chunk.len() as u64;
            }),
        )
        .map_err(|e| match e {
            dream_platform::SaveError::ReadOnlyTarget(p) => io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("read-only target: {}", p.display()),
            ),
            dream_platform::SaveError::InvalidTarget(p) => io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("invalid target: {}", p.display()),
            ),
            dream_platform::SaveError::Io(err) => err,
            other => io::Error::other(other.to_string()),
        })?;
        self.history.mark_saved();
        self.disk_fingerprint = Some(DiskFingerprint {
            len: total_len,
            hash128: hasher.finalize(),
        });
        self.pending_journal_edits.clear();
        self.journal_needs_reset = true;
        self.journal_force_snapshot = false;
        Ok(())
    }

    /// Updates post-save state after an off-thread atomic snapshot save completes.
    ///
    /// Marks the buffer clean and resets pending journal deltas ONLY when `exact_rev_match`
    /// is `true` (no new edits arrived while saving); otherwise updates the on-disk
    /// fingerprint while preserving dirty state and newer edits.
    pub fn mark_saved_with_fingerprint(&mut self, fp: DiskFingerprint, exact_rev_match: bool) {
        self.disk_fingerprint = Some(fp);
        if exact_rev_match {
            self.history.mark_saved();
            self.pending_journal_edits.clear();
            self.journal_needs_reset = true;
            self.journal_force_snapshot = false;
        }
    }

    /// Internal async bridge: captures a zero-copy paged save snapshot (`>64 MiB`).
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)]
    pub fn capture_paged_async_save(
        &self,
        allow_metadata_change: bool,
    ) -> Option<Result<PagedAsyncSave, PagedSaveError>> {
        let pf = self.paged_file.as_ref()?;
        Some(paged_file::PagedFile::capture_async_save(
            pf,
            allow_metadata_change,
        ))
    }

    /// Internal async bridge: captures a zero-copy `PieceTree` search snapshot (`>64 MiB`).
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)]
    pub fn capture_paged_async_search(&self) -> Option<PagedAsyncSearch> {
        let pf = self.paged_file.as_ref()?;
        Some(paged_file::PagedFile::capture_async_search(pf))
    }

    /// Internal async bridge: commits a completed off-thread paged atomic save on the UI thread.
    ///
    /// When `exact_rev_match` is `true`, rebases the live `PagedFile` onto `resolved_target`
    /// (freeing the old unlinked inode immediately) and marks the buffer clean.
    /// When `exact_rev_match` is `false` (user typed while saving), keeps the live `PieceTree`
    /// and open handle intact and forces the buffer to stay dirty.
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)]
    pub fn commit_paged_async_save(
        &mut self,
        resolved_target: &Path,
        new_len: u64,
        fp: DiskFingerprint,
        exact_rev_match: bool,
    ) -> io::Result<()> {
        if let Some(pf) = &self.paged_file {
            if exact_rev_match {
                pf.rebase_after_async_save(resolved_target, new_len)?;
                self.pending_journal_edits.clear();
                self.journal_needs_reset = true;
                self.journal_force_snapshot = false;
                self.disk_fingerprint = Some(fp);
            } else {
                pf.mark_dirty_after_concurrent_async_save();
                // Keep old disk_fingerprint / journal state for the still-dirty live PieceTree
            }
            return Ok(());
        }
        self.mark_saved_with_fingerprint(fp, exact_rev_match);
        Ok(())
    }

    /// Returns an immutable, `Send + Sync` snapshot in **O(1)** time (`Arc::clone`).
    ///
    /// Note: on `>64 MiB` disk-paged buffers (`self.is_file_backed() == true`), the
    /// in-memory `ByteRope` is empty; prefer [`Self::try_snapshot`] to receive an
    /// explicit [`BufferError::PagedBufferUnsupported`] instead of an empty snapshot.
    #[must_use]
    pub fn snapshot(&self) -> BufferSnapshot {
        BufferSnapshot {
            rope: self.rope.clone(),
            rev: self.rev,
        }
    }

    /// Fallible counterpart to [`Self::snapshot`] that refuses disk-paged (`>64 MiB`)
    /// buffers with [`BufferError::PagedBufferUnsupported`] instead of returning an
    /// empty snapshot.
    pub fn try_snapshot(&self) -> Result<BufferSnapshot, BufferError> {
        if self.is_file_backed() {
            return Err(BufferError::PagedBufferUnsupported);
        }
        Ok(self.snapshot())
    }

    /// Streams leaf byte chunks (up to 4 KiB each) with zero allocation.
    ///
    /// Note: on `>64 MiB` disk-paged buffers (`self.is_file_backed() == true`), the
    /// in-memory `ByteRope` is empty; prefer [`Self::try_chunks`] or [`Self::slice_bytes`].
    #[must_use]
    pub fn chunks(&self) -> ChunkIter<'_> {
        self.rope.chunks()
    }

    /// Fallible counterpart to [`Self::chunks`] that refuses disk-paged (`>64 MiB`)
    /// buffers with [`BufferError::PagedBufferUnsupported`] instead of yielding zero chunks.
    pub fn try_chunks(&self) -> Result<ChunkIter<'_>, BufferError> {
        if self.is_file_backed() {
            return Err(BufferError::PagedBufferUnsupported);
        }
        Ok(self.chunks())
    }

    /// Returns `true` if this buffer is backed by a lazy disk-paged file (`>256 MiB`)
    /// rather than an in-memory `ByteRope`.
    #[must_use]
    pub fn is_file_backed(&self) -> bool {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.paged_file.is_some()
        }
        #[cfg(target_arch = "wasm32")]
        {
            false
        }
    }

    /// Reads at most `max_bytes` of `line` (including its trailing newline if present)
    /// for file-backed `>256 MiB` buffers, returning `(bytes, ended_with_newline)`.
    #[must_use]
    pub fn read_file_backed_line_capped(
        &self,
        line: usize,
        max_bytes: usize,
    ) -> Option<(Vec<u8>, bool)> {
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(pf) = &self.paged_file {
            return pf.read_line_capped(line, max_bytes);
        }
        #[cfg(target_arch = "wasm32")]
        let _ = (line, max_bytes);
        None
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn set_initial_disk_fingerprint(&mut self, fp: DiskFingerprint) {
        self.disk_fingerprint = Some(fp);
    }

    /// Refreshes the expected backing stat on a disk-backed `PagedFile` (called when
    /// resolving a metadata-only external conflict with `KeepInMemory`).
    #[cfg(not(target_arch = "wasm32"))]
    pub fn refresh_paged_stat(&self) {
        if let Some(pf) = &self.paged_file {
            pf.refresh_opened_stat();
        }
    }

    /// Reopens a disk-backed `PagedFile` from `path` in O(1) time (dropping stale cached
    /// pages and refreshing length/line endings while preserving monotonic `rev` and
    /// keeping `Editability::LargeFileReadOnly` without loading >256 MiB into RAM).
    #[cfg(not(target_arch = "wasm32"))]
    pub fn reload_paged_file(&mut self, path: &Path) -> io::Result<()> {
        let pf = Arc::new(paged_file::PagedFile::open(path)?);
        self.line_ending = pf.line_ending();
        self.paged_file = Some(pf);
        self.rope = ByteRope::new();
        self.charset = CharsetId::RawBinary;
        self.editability = Editability::LargeFileReadOnly;
        self.history = History::new();
        self.marks = MarkStore::default();
        self.disk_fingerprint = None;
        self.pending_journal_edits.clear();
        self.journal_needs_reset = true;
        self.journal_force_snapshot = false;
        self.rev = BufferRev(self.rev.0.saturating_add(1));
        Ok(())
    }

    /// Reads an arbitrary byte range in O(log N + range.len()) or via the 4 MiB page cache.
    #[must_use]
    pub fn slice_bytes(&self, range: Range<usize>) -> Vec<u8> {
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(pf) = &self.paged_file {
            return pf.slice_bytes(range.start, range.end);
        }
        self.rope.slice_bytes(range)
    }

    /// Materializes all buffer bytes into a contiguous `Vec<u8>`.
    ///
    /// Note: on `>64 MiB` disk-paged buffers (`self.is_file_backed() == true`), the
    /// in-memory `ByteRope` is empty; prefer [`Self::try_raw_bytes`] or [`Self::slice_bytes`].
    #[must_use]
    pub fn raw_bytes(&self) -> Vec<u8> {
        self.rope.to_bytes()
    }

    /// Fallible counterpart to [`Self::raw_bytes`] that refuses disk-paged (`>64 MiB`)
    /// buffers with [`BufferError::PagedBufferUnsupported`] instead of returning an
    /// empty `Vec`.
    pub fn try_raw_bytes(&self) -> Result<Vec<u8>, BufferError> {
        if self.is_file_backed() {
            return Err(BufferError::PagedBufferUnsupported);
        }
        Ok(self.raw_bytes())
    }

    /// Returns the underlying rope root pointer (for verifying O(1) snapshot sharing).
    #[must_use]
    pub fn root_ptr(&self) -> *const () {
        self.rope.root_ptr()
    }

    #[must_use]
    pub fn len(&self) -> usize {
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(pf) = &self.paged_file {
            return pf.len();
        }
        self.rope.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(pf) = &self.paged_file {
            return pf.is_empty();
        }
        self.rope.is_empty()
    }

    #[must_use]
    pub const fn charset(&self) -> CharsetId {
        self.charset
    }

    #[must_use]
    pub const fn line_ending(&self) -> LineEnding {
        self.line_ending
    }

    #[must_use]
    pub const fn editability(&self) -> Editability {
        self.editability
    }

    #[must_use]
    pub const fn rev(&self) -> BufferRev {
        self.rev
    }

    #[must_use]
    pub fn is_dirty(&self) -> bool {
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(pf) = &self.paged_file {
            return pf.is_dirty();
        }
        self.history.is_dirty()
    }

    /// Returns the current undo-tree state identifier (for atomic multi-file group checks).
    #[must_use]
    pub fn current_state_id(&self) -> u64 {
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(pf) = &self.paged_file {
            return pf.current_state_id();
        }
        self.history.current_state_id()
    }

    /// Marks the buffer dirty (e.g. after restoring a crash-recovery snapshot).
    pub fn force_dirty(&mut self) {
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(pf) = &self.paged_file {
            pf.force_dirty();
            return;
        }
        self.history.force_dirty();
    }

    /// Streams over 4 KiB rope leaves (or 64 KiB disk pages) to find `needle` at or
    /// after `start_offset` with O(1) extra memory (never flattens the buffer).
    #[must_use]
    pub fn find_bytes(&self, start_offset: usize, needle: &[u8], wrap: bool) -> Option<usize> {
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(pf) = &self.paged_file {
            return pf.find_bytes(start_offset, needle, wrap);
        }
        self.rope.find_bytes(start_offset, needle, wrap)
    }

    /// Replaces buffer contents from an external disk reload while keeping `rev`
    /// strictly monotonic, clearing undo history, and updating `disk_fingerprint`.
    pub fn reload_from_bytes_preserving_rev(&mut self, new_bytes: &[u8]) {
        let (charset, editability) = detect_charset_and_editability(new_bytes);
        let line_ending = if editability == Editability::EditableText {
            decode_bytes_lossless(charset, new_bytes)
                .map(|s| detect_line_ending(&s))
                .unwrap_or(LineEnding::Lf)
        } else {
            LineEnding::Lf
        };
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.paged_file = None;
        }
        self.rope = ByteRope::from_bytes(new_bytes);
        self.charset = charset;
        self.line_ending = line_ending;
        self.editability = editability;
        self.history.clear();
        self.rev = self.rev.next();
        self.disk_fingerprint = Some(DiskFingerprint::from_bytes(new_bytes));
        self.pending_journal_edits.clear();
        self.journal_needs_reset = true;
        self.journal_force_snapshot = false;
    }

    /// Returns `true` when incremental journaling must fall back to a full snapshot
    /// (e.g. after `KeepInMemory` conflict resolution changed the on-disk base).
    #[must_use]
    pub const fn journal_force_snapshot(&self) -> bool {
        self.journal_force_snapshot
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn set_journal_force_snapshot(&mut self) {
        self.journal_force_snapshot = true;
    }

    /// Drains unflushed byte-edit deltas for incremental crash-recovery journaling,
    /// returning `(needs_header_reset, deltas)`.
    pub fn take_pending_journal_edits(&mut self) -> (bool, Vec<PendingJournalEdit>) {
        let reset = self.journal_needs_reset;
        self.journal_needs_reset = false;
        let edits = std::mem::take(&mut self.pending_journal_edits);
        (reset, edits)
    }

    /// Explicitly upgrades a `LargeFileReadOnly` buffer (including `>64 MiB` / multi-GiB
    /// disk-backed Piece-Table buffers) into `EditableText` with OOM-safe dirty-RAM caps.
    pub fn allow_large_file_editing(&mut self) {
        if self.editability == Editability::LargeFileReadOnly {
            self.editability = Editability::EditableText;
        }
    }

    /// Rolls back the last committed transaction WITHOUT arming the redo stack,
    /// returning the inverse [`ByteEdit`] applied.
    pub fn rollback_last_transaction_with_edit(&mut self) -> Option<ByteEdit> {
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(pf) = &self.paged_file {
            let edit = pf.rollback_last_transaction()?;
            self.marks
                .apply_edit(edit.deleted_range.clone(), edit.inserted_bytes.len());
            self.rev = self.rev.next();
            self.pending_journal_edits.push(PendingJournalEdit {
                deleted_range: edit.deleted_range.clone(),
                inserted: Arc::from(edit.inserted_bytes.as_slice()),
            });
            return Some(edit);
        }
        let node = self.history.pop_rollback()?;
        let inv_range = node.edit.deleted_range.start
            ..node.edit.deleted_range.start + node.edit.inserted_bytes.len();
        Some(self.apply_raw_splice(inv_range, &node.edit.deleted_bytes))
    }

    /// Rolls back the last committed transaction WITHOUT arming the redo stack.
    pub fn rollback_last_transaction(&mut self) -> bool {
        self.rollback_last_transaction_with_edit().is_some()
    }

    #[must_use]
    pub const fn disk_fingerprint(&self) -> Option<DiskFingerprint> {
        self.disk_fingerprint
    }

    /// Updates the expected on-disk fingerprint (e.g. after explicitly resolving a disk conflict
    /// with `KeepInMemory` so subsequent saves acknowledge the current disk state).
    ///
    /// If the buffer is dirty and its on-disk base changed, forces full-snapshot recovery
    /// fallback until the next clean save so incremental deltas never replay against a mismatched base.
    pub fn set_disk_fingerprint(&mut self, fp: Option<DiskFingerprint>) {
        if self.is_dirty() && self.disk_fingerprint != fp {
            self.journal_force_snapshot = true;
            self.journal_needs_reset = true;
            self.pending_journal_edits.clear();
        }
        self.disk_fingerprint = fp;
    }

    /// Returns the decoded UTF-8 string if the buffer is in-memory [`Editability::EditableText`].
    ///
    /// Returns `None` for disk-paged (`>64 MiB`) buffers even after [`Self::allow_large_file_editing`]
    /// so callers never silently receive an empty string or materialize multi-GiB files in RAM.
    #[must_use]
    pub fn decoded_utf8(&self) -> Option<String> {
        if self.is_file_backed() || self.editability != Editability::EditableText {
            return None;
        }
        decode_bytes_lossless(self.charset, &self.rope.to_bytes()).ok()
    }

    /// Returns the number of lines in the buffer (at least 1) in O(1).
    ///
    /// For `>64 MiB` disk-paged buffers before a full scan completes, this is a lower
    /// bound; check [`Self::is_line_count_exact`] to distinguish exact counts from lower bounds.
    #[must_use]
    pub fn line_count(&self) -> usize {
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(pf) = &self.paged_file {
            return pf.line_count();
        }
        self.rope.line_count()
    }

    /// Returns `true` when [`Self::line_count`] is exact.
    ///
    /// Always `true` for in-memory (`<= 64 MiB`) buffers. For `>64 MiB` disk-paged
    /// buffers, `false` until a full scan reaches EOF (and flips back to `false` on
    /// edits that invalidate scanned checkpoints until rescanned).
    #[must_use]
    pub fn is_line_count_exact(&self) -> bool {
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(pf) = &self.paged_file {
            return pf.is_line_count_exact();
        }
        true
    }

    /// **Always moves backward** (step function, NOT snap-to-self): steps strictly backward
    /// from `byte_offset` to the start of the previous UTF-8 codepoint (or enclosing
    /// codepoint if `byte_offset` is mid-codepoint).
    ///
    /// - Clamps `byte_offset` to `self.len()`; returns `0` when already at `0`.
    /// - On exact char boundaries, steps to the **preceding** char's start (ideal for
    ///   Left arrow / Backspace).
    /// - On invalid UTF-8 / orphan continuation bytes in raw-byte files, steps back
    ///   exactly 1 byte (never panics, never loops, O(1) local 7-byte window across
    ///   rope leaves and `Piece::Disk`/`Piece::Mem` seams).
    #[must_use]
    pub fn prev_char_boundary(&self, byte_offset: usize) -> usize {
        let len = self.len();
        let off = byte_offset.min(len);
        if off == 0 {
            return 0;
        }
        let win_start = off.saturating_sub(4);
        let win_end = off.saturating_add(3).min(len);
        let win = self.slice_bytes(win_start..win_end);
        let rel = off - win_start;
        step_prev_char_in_window(&win, win_start, rel)
    }

    /// **Always moves forward** (step function, NOT snap-to-self): steps strictly forward
    /// from `byte_offset` to the end of the UTF-8 codepoint starting at (or enclosing)
    /// `byte_offset`.
    ///
    /// - Clamps `byte_offset` to `self.len()`; returns `self.len()` when already at EOF.
    /// - On exact char boundaries, steps to the **following** char's end (ideal for
    ///   Right arrow / Delete).
    /// - On invalid UTF-8 / orphan continuation bytes in raw-byte files, steps forward
    ///   exactly 1 byte (never panics, never loops, O(1) local 7-byte window across
    ///   rope leaves and `Piece::Disk`/`Piece::Mem` seams).
    #[must_use]
    pub fn next_char_boundary(&self, byte_offset: usize) -> usize {
        let len = self.len();
        let off = byte_offset.min(len);
        if off >= len {
            return len;
        }
        let win_start = off.saturating_sub(3);
        let win_end = off.saturating_add(4).min(len);
        let win = self.slice_bytes(win_start..win_end);
        let rel = off - win_start;
        step_next_char_in_window(&win, win_start, rel)
    }

    /// Converts a byte offset into `(line, col_utf8_bytes)` in O(log N).
    #[must_use]
    pub fn byte_to_line_col(&self, byte: usize) -> (usize, usize) {
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(pf) = &self.paged_file {
            return pf.byte_to_line_col(byte);
        }
        self.rope.byte_to_line_col(byte)
    }

    /// Converts `(line, col_utf8_bytes)` into a byte offset (floored to a char boundary) in O(log N).
    #[must_use]
    pub fn line_col_to_byte(&self, line: usize, col: usize) -> usize {
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(pf) = &self.paged_file {
            return pf.line_col_to_byte(line, col);
        }
        self.rope.line_col_to_byte(line, col)
    }

    /// Converts a byte offset into an LSP `(line, col_utf16)` position in O(log N + line_len).
    #[must_use]
    pub fn byte_to_utf16_pos(&self, byte: usize) -> (u32, u32) {
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(pf) = &self.paged_file {
            return pf.byte_to_utf16_pos(byte);
        }
        self.rope.byte_to_utf16_pos(byte)
    }

    /// Converts an LSP `(line, col_utf16)` position into a byte offset in O(log N + line_len).
    #[must_use]
    pub fn utf16_pos_to_byte(&self, line: u32, col_utf16: u32) -> usize {
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(pf) = &self.paged_file {
            return pf.utf16_pos_to_byte(line, col_utf16);
        }
        self.rope.utf16_pos_to_byte(line, col_utf16)
    }

    /// Tracks a byte offset with `Left` or `Right` gravity across future edits.
    pub fn track_mark(&mut self, byte: usize, bias: Bias) -> MarkId {
        self.marks.track(byte.min(self.len()), bias)
    }

    /// Removes a tracked mark.
    pub fn untrack_mark(&mut self, id: MarkId) -> bool {
        self.marks.untrack(id)
    }

    /// Returns the current byte offset of a tracked mark.
    #[must_use]
    pub fn mark_offset(&self, id: MarkId) -> Option<usize> {
        self.marks.offset(id)
    }

    fn apply_raw_splice(&mut self, range: Range<usize>, inserted: &[u8]) -> ByteEdit {
        let len = self.rope.len();
        let start = range.start.min(len);
        let end = range.end.min(len).max(start);

        let deleted_bytes = self.rope.replace(start..end, inserted);
        self.marks.apply_edit(start..end, inserted.len());
        self.rev = self.rev.next();

        let edit = ByteEdit {
            deleted_range: start..end,
            deleted_bytes,
            inserted_bytes: inserted.to_vec(),
        };
        self.pending_journal_edits.push(PendingJournalEdit {
            deleted_range: start..end,
            inserted: Arc::from(inserted),
        });
        edit
    }

    /// Applies an unrecorded raw-byte replacement.
    ///
    /// Rejects inverted or out-of-bounds ranges with [`BufferError::InvalidRange`].
    /// No-op replacements (where the target range already equals `inserted`) leave
    /// revision, dirty state, and undo history untouched. Otherwise clears undo
    /// history and marks the buffer dirty so subsequent `undo()` calls can never
    /// apply stale byte offsets and corrupt buffer contents.
    pub fn replace_raw_bytes(
        &mut self,
        range: Range<usize>,
        inserted: &[u8],
    ) -> Result<ByteEdit, BufferError> {
        let len = self.rope.len();
        if range.start > range.end || range.end > len {
            return Err(BufferError::InvalidRange {
                start: range.start,
                end: range.end,
                len,
            });
        }
        if self.rope.slice_equals(range.clone(), inserted) {
            return Ok(ByteEdit {
                deleted_range: range.start..range.start,
                deleted_bytes: Vec::new(),
                inserted_bytes: Vec::new(),
            });
        }
        let edit = self.apply_raw_splice(range, inserted);
        self.history.clear();
        self.history.force_dirty();
        Ok(edit)
    }

    /// Commits a raw-byte replacement onto the undo/redo tree in O(log N).
    ///
    /// Rejects non-`EditableText` buffers with [`BufferError::NotEditableText`] and
    /// inverted/out-of-bounds ranges with [`BufferError::InvalidRange`].
    /// True no-op edits (where the target range already equals `inserted`) return a
    /// zero-delta [`ByteEdit`] without bumping `rev`, marking dirty, or pushing undo.
    pub fn commit_transaction(
        &mut self,
        range: Range<usize>,
        inserted: &[u8],
        before: CaretSnapshot,
        after: CaretSnapshot,
    ) -> Result<ByteEdit, BufferError> {
        if self.editability != Editability::EditableText {
            return Err(BufferError::NotEditableText(self.editability));
        }
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(pf) = &self.paged_file {
            let (edit, inserted_arc) = pf.commit_edit(range.clone(), inserted, before, after)?;
            self.marks.apply_edit(range.clone(), inserted.len());
            self.rev = self.rev.next();
            self.pending_journal_edits.push(PendingJournalEdit {
                deleted_range: range,
                inserted: inserted_arc,
            });
            return Ok(edit);
        }
        let len = self.rope.len();
        if range.start > range.end || range.end > len {
            return Err(BufferError::InvalidRange {
                start: range.start,
                end: range.end,
                len,
            });
        }
        if self.rope.slice_equals(range.clone(), inserted) {
            return Ok(ByteEdit {
                deleted_range: range.start..range.start,
                deleted_bytes: Vec::new(),
                inserted_bytes: Vec::new(),
            });
        }
        let edit = self.apply_raw_splice(range, inserted);
        self.history.push(edit.clone(), before, after);
        Ok(edit)
    }

    /// Undoes the last committed transaction in O(log N), returning the restored
    /// [`CaretSnapshot`] and the inverse [`ByteEdit`] that was applied.
    pub fn undo_with_edit(&mut self) -> Option<(CaretSnapshot, ByteEdit)> {
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(pf) = &self.paged_file {
            let (caret, edit) = pf.undo()?;
            self.marks
                .apply_edit(edit.deleted_range.clone(), edit.inserted_bytes.len());
            self.rev = self.rev.next();
            self.pending_journal_edits.push(PendingJournalEdit {
                deleted_range: edit.deleted_range.clone(),
                inserted: Arc::from(edit.inserted_bytes.as_slice()),
            });
            return Some((caret, edit));
        }
        let node = self.history.undo()?.clone();
        let inv_range = node.edit.deleted_range.start
            ..node.edit.deleted_range.start + node.edit.inserted_bytes.len();
        let applied = self.apply_raw_splice(inv_range, &node.edit.deleted_bytes);
        Some((node.before, applied))
    }

    /// Undoes the last committed transaction in O(log N), restoring the previous
    /// bytes, marks, line counts, and [`CaretSnapshot`].
    pub fn undo(&mut self) -> Option<CaretSnapshot> {
        self.undo_with_edit().map(|(caret, _)| caret)
    }

    /// Re-applies the last undone transaction in O(log N), returning the restored
    /// [`CaretSnapshot`] and the [`ByteEdit`] that was applied.
    pub fn redo_with_edit(&mut self) -> Option<(CaretSnapshot, ByteEdit)> {
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(pf) = &self.paged_file {
            let (caret, edit) = pf.redo()?;
            self.marks
                .apply_edit(edit.deleted_range.clone(), edit.inserted_bytes.len());
            self.rev = self.rev.next();
            self.pending_journal_edits.push(PendingJournalEdit {
                deleted_range: edit.deleted_range.clone(),
                inserted: Arc::from(edit.inserted_bytes.as_slice()),
            });
            return Some((caret, edit));
        }
        let node = self.history.redo()?.clone();
        let applied =
            self.apply_raw_splice(node.edit.deleted_range.clone(), &node.edit.inserted_bytes);
        Some((node.after, applied))
    }

    /// Re-applies the last undone transaction in O(log N), restoring bytes,
    /// marks, line counts, and [`CaretSnapshot`].
    pub fn redo(&mut self) -> Option<CaretSnapshot> {
        self.redo_with_edit().map(|(caret, _)| caret)
    }

    /// Patches edited LF-normalized UTF-8 text back into the raw-byte buffer:
    ///
    /// - Untouched lines keep their exact original raw bytes and line endings.
    /// - Modified lines keep their original line ending (`\r\n` vs `\n`).
    /// - Newly inserted lines inherit the preceding line's ending (or the
    ///   buffer's dominant ending when inserted at line 0).
    /// - UTF-8 deltas snap prefix/suffix boundaries to full UTF-8 char boundaries.
    /// - Commits through [`Self::commit_transaction`] so undo/redo and `is_dirty()`
    ///   stay unified.
    pub fn patch_edited_utf8(&mut self, new_utf8: &str) -> Result<ByteEdit, BufferError> {
        if self.editability != Editability::EditableText {
            return Err(BufferError::NotEditableText(self.editability));
        }

        let old_raw = self.rope.to_bytes();

        // Preserve leading UTF-8 BOM if the original file had one and the UI omitted it
        let has_utf8_bom = self.charset == CharsetId::Utf8 && old_raw.starts_with(&[0xEF, 0xBB, 0xBF]);
        let effective_utf8: std::borrow::Cow<'_, str> =
            if has_utf8_bom && !new_utf8.starts_with('\u{FEFF}') {
                std::borrow::Cow::Owned(format!("\u{FEFF}{new_utf8}"))
            } else {
                std::borrow::Cow::Borrowed(new_utf8)
            };
        let new_utf8 = effective_utf8.as_ref();

        // Fast path: UTF-8 LF-only buffer where new_utf8 has no \r
        let new_raw = if self.charset == CharsetId::Utf8
            && self.line_ending == LineEnding::Lf
            && !new_utf8.contains('\r')
        {
            new_utf8.as_bytes().to_vec()
        } else {
            self.build_patched_raw_bytes(&old_raw, new_utf8)?
        };

        let (deleted_range, inserted) = if self.charset == CharsetId::Utf8 {
            compute_minimal_utf8_delta(&old_raw, &new_raw)
        } else {
            compute_minimal_byte_delta(&old_raw, &new_raw)
        };

        if deleted_range.is_empty() && inserted.is_empty() {
            return Ok(ByteEdit {
                deleted_range,
                deleted_bytes: Vec::new(),
                inserted_bytes: Vec::new(),
            });
        }

        let before = CaretSnapshot {
            anchor: deleted_range.start,
            focus: deleted_range.end,
        };
        let after_pos = deleted_range.start + inserted.len();
        let after = CaretSnapshot {
            anchor: after_pos,
            focus: after_pos,
        };

        let edit = self.commit_transaction(deleted_range, &inserted, before, after)?;
        if let Ok(decoded) = decode_bytes_lossless(self.charset, &new_raw) {
            self.line_ending = detect_line_ending(&decoded);
        }
        Ok(edit)
    }

    fn build_patched_raw_bytes(&self, old_raw: &[u8], new_utf8: &str) -> Result<Vec<u8>, BufferError> {
        let old_decoded = decode_bytes_lossless(self.charset, old_raw)?;
        let old_lines = split_lines_with_endings(&old_decoded);
        let new_lines = split_lf_normalized_lines(new_utf8);

        let crlf_count = old_lines.iter().filter(|l| l.ending == "\r\n").count();
        let lf_count = old_lines.iter().filter(|l| l.ending == "\n").count();
        let dominant_ending = if crlf_count >= lf_count && crlf_count > 0 {
            "\r\n"
        } else {
            "\n"
        };

        let mut prefix = 0usize;
        while prefix < old_lines.len()
            && prefix < new_lines.len()
            && old_lines[prefix].content == new_lines[prefix].content
            && (!old_lines[prefix].ending.is_empty()) == new_lines[prefix].has_newline
        {
            prefix += 1;
        }

        let mut suffix = 0usize;
        while suffix < (old_lines.len() - prefix)
            && suffix < (new_lines.len() - prefix)
            && old_lines[old_lines.len() - 1 - suffix].content
                == new_lines[new_lines.len() - 1 - suffix].content
            && (!old_lines[old_lines.len() - 1 - suffix].ending.is_empty())
                == new_lines[new_lines.len() - 1 - suffix].has_newline
        {
            suffix += 1;
        }

        let old_mid = &old_lines[prefix..old_lines.len() - suffix];
        let new_mid = &new_lines[prefix..new_lines.len() - suffix];
        let mid_matches = lcs_line_matches(old_mid, new_mid);

        let mut new_to_old: Vec<Option<usize>> = vec![None; new_mid.len()];
        let mut old_matched: Vec<bool> = vec![false; old_mid.len()];
        for &(oi, ni) in &mid_matches {
            new_to_old[ni] = Some(oi);
            old_matched[oi] = true;
        }

        let mut o_cursor = 0usize;
        for (ni, slot) in new_to_old.iter_mut().enumerate() {
            if let Some(oi) = *slot {
                o_cursor = oi + 1;
            } else {
                while o_cursor < old_mid.len() && old_matched[o_cursor] {
                    o_cursor += 1;
                }
                let next_anchor_old = mid_matches
                    .iter()
                    .find(|&&(_, m_ni)| m_ni > ni)
                    .map_or(old_mid.len(), |&(m_oi, _)| m_oi);
                if o_cursor < next_anchor_old {
                    *slot = Some(o_cursor);
                    old_matched[o_cursor] = true;
                    o_cursor += 1;
                }
            }
        }

        let mut out_text = String::with_capacity(new_utf8.len() + old_lines.len());
        let mut last_ending: Option<&str> = None;

        for line in &old_lines[..prefix] {
            out_text.push_str(line.content);
            out_text.push_str(line.ending);
            if !line.ending.is_empty() {
                last_ending = Some(line.ending);
            }
        }

        for (ni, new_line) in new_mid.iter().enumerate() {
            out_text.push_str(new_line.content);
            if new_line.has_newline {
                let ending = match new_to_old[ni] {
                    Some(oi) if !old_mid[oi].ending.is_empty() => old_mid[oi].ending,
                    _ => last_ending.unwrap_or(dominant_ending),
                };
                out_text.push_str(ending);
                last_ending = Some(ending);
            }
        }

        for line in &old_lines[old_lines.len() - suffix..] {
            out_text.push_str(line.content);
            out_text.push_str(line.ending);
        }

        encode_str_lossless(self.charset, &out_text)
    }
}

/// Returns the UTF-8 byte width (`1..=4`) if `bytes` begins with a valid UTF-8 codepoint.
fn valid_utf8_char_len(bytes: &[u8]) -> Option<usize> {
    if bytes.is_empty() {
        return None;
    }
    let check_len = bytes.len().min(4);
    match std::str::from_utf8(&bytes[..check_len]) {
        Ok(s) => s.chars().next().map(char::len_utf8),
        Err(e) if e.valid_up_to() > 0 => std::str::from_utf8(&bytes[..e.valid_up_to()])
            .ok()
            .and_then(|s| s.chars().next().map(char::len_utf8)),
        Err(_) => None,
    }
}

fn step_prev_char_in_window(win: &[u8], win_start: usize, rel: usize) -> usize {
    if rel == 0 {
        return win_start;
    }
    for back in 1..=rel.min(4) {
        let start = rel - back;
        if let Some(w) = valid_utf8_char_len(&win[start..])
            && start + w >= rel
        {
            return win_start + start;
        }
    }
    win_start + rel - 1
}

fn step_next_char_in_window(win: &[u8], win_start: usize, rel: usize) -> usize {
    if rel >= win.len() {
        return win_start + win.len();
    }
    if let Some(w) = valid_utf8_char_len(&win[rel..]) {
        return win_start + rel + w;
    }
    for back in 1..=rel.min(3) {
        let start = rel - back;
        if let Some(w) = valid_utf8_char_len(&win[start..])
            && start + w > rel
        {
            return win_start + start + w;
        }
    }
    win_start + rel + 1
}

struct RawLine<'a> {
    content: &'a str,
    ending: &'a str,
}

struct EditedLine<'a> {
    content: &'a str,
    has_newline: bool,
}

fn split_lines_with_endings(s: &str) -> Vec<RawLine<'_>> {
    if s.is_empty() {
        return Vec::new();
    }
    let bytes = s.as_bytes();
    let mut lines = Vec::new();
    let mut start = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'\n' {
            if i > start && bytes[i - 1] == b'\r' {
                lines.push(RawLine {
                    content: &s[start..i - 1],
                    ending: "\r\n",
                });
            } else {
                lines.push(RawLine {
                    content: &s[start..i],
                    ending: "\n",
                });
            }
            start = i + 1;
        }
        i += 1;
    }
    if start < bytes.len() {
        lines.push(RawLine {
            content: &s[start..],
            ending: "",
        });
    }
    lines
}

fn split_lf_normalized_lines(s: &str) -> Vec<EditedLine<'_>> {
    if s.is_empty() {
        return Vec::new();
    }
    let bytes = s.as_bytes();
    let mut lines = Vec::new();
    let mut start = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'\n' {
            let content_end = if i > start && bytes[i - 1] == b'\r' {
                i - 1
            } else {
                i
            };
            lines.push(EditedLine {
                content: &s[start..content_end],
                has_newline: true,
            });
            start = i + 1;
        }
        i += 1;
    }
    if start < bytes.len() {
        lines.push(EditedLine {
            content: &s[start..],
            has_newline: false,
        });
    }
    lines
}

fn lcs_line_matches(old: &[RawLine<'_>], new: &[EditedLine<'_>]) -> Vec<(usize, usize)> {
    let m = old.len();
    let n = new.len();
    if m == 0 || n == 0 || m.saturating_mul(n) > 250_000 {
        return Vec::new();
    }
    let mut dp = vec![0u32; (m + 1) * (n + 1)];
    let stride = n + 1;
    for i in (0..m).rev() {
        for j in (0..n).rev() {
            dp[i * stride + j] = if old[i].content == new[j].content {
                dp[(i + 1) * stride + (j + 1)] + 1
            } else {
                dp[(i + 1) * stride + j].max(dp[i * stride + (j + 1)])
            };
        }
    }
    let mut matches = Vec::new();
    let (mut i, mut j) = (0, 0);
    while i < m && j < n {
        if old[i].content == new[j].content {
            matches.push((i, j));
            i += 1;
            j += 1;
        } else if dp[(i + 1) * stride + j] >= dp[i * stride + (j + 1)] {
            i += 1;
        } else {
            j += 1;
        }
    }
    matches
}

fn is_utf8_char_boundary(bytes: &[u8], idx: usize) -> bool {
    if idx == 0 || idx >= bytes.len() {
        return idx == 0 || idx == bytes.len();
    }
    (bytes[idx] & 0xC0) != 0x80
}

fn compute_minimal_byte_delta(old: &[u8], new: &[u8]) -> (Range<usize>, Vec<u8>) {
    let min_len = old.len().min(new.len());
    let mut prefix = 0usize;
    while prefix < min_len && old[prefix] == new[prefix] {
        prefix += 1;
    }
    let max_suffix = (old.len() - prefix).min(new.len() - prefix);
    let mut suffix = 0usize;
    while suffix < max_suffix && old[old.len() - 1 - suffix] == new[new.len() - 1 - suffix] {
        suffix += 1;
    }
    let old_end = old.len() - suffix;
    let new_end = new.len() - suffix;
    (prefix..old_end, new[prefix..new_end].to_vec())
}

fn compute_minimal_utf8_delta(old: &[u8], new: &[u8]) -> (Range<usize>, Vec<u8>) {
    let min_len = old.len().min(new.len());
    let mut prefix = 0usize;
    while prefix < min_len && old[prefix] == new[prefix] {
        prefix += 1;
    }
    let max_suffix = (old.len() - prefix).min(new.len() - prefix);
    let mut suffix = 0usize;
    while suffix < max_suffix && old[old.len() - 1 - suffix] == new[new.len() - 1 - suffix] {
        suffix += 1;
    }

    while prefix > 0 && (!is_utf8_char_boundary(old, prefix) || !is_utf8_char_boundary(new, prefix))
    {
        prefix -= 1;
    }

    let mut old_end = old.len() - suffix;
    let mut new_end = new.len() - suffix;

    while (old_end < old.len() && !is_utf8_char_boundary(old, old_end))
        || (new_end < new.len() && !is_utf8_char_boundary(new, new_end))
    {
        if old_end < old.len() {
            old_end += 1;
        }
        if new_end < new.len() {
            new_end += 1;
        }
    }

    if old_end < prefix {
        old_end = prefix;
    }
    if new_end < prefix {
        new_end = prefix;
    }

    (prefix..old_end, new[prefix..new_end].to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn test_lossless_line_patch_preserves_crlf_and_raw_bytes() {
        let raw = b"first line\r\nsecond line\r\nthird line\n";
        let mut buf = EditBuffer::from_bytes(raw);
        assert_eq!(buf.line_ending(), LineEnding::Mixed);
        assert_eq!(buf.editability(), Editability::EditableText);

        buf.patch_edited_utf8(
            "top line\nfirst line\nSECOND LINE\ninserted line\nthird line\n",
        )
        .unwrap();
        assert_eq!(
            buf.raw_bytes(),
            b"top line\r\nfirst line\r\nSECOND LINE\r\ninserted line\r\nthird line\n"
        );

        let mut no_eof_nl = EditBuffer::from_bytes(b"a\r\nb");
        no_eof_nl.patch_edited_utf8("a\nb\nc").unwrap();
        assert_eq!(no_eof_nl.raw_bytes(), b"a\r\nb\r\nc");
    }

    #[test]
    fn test_delta_snaps_to_utf8_char_boundaries() {
        let mut buf = EditBuffer::from_bytes("a🦀b\n".as_bytes());
        let edit = buf.patch_edited_utf8("a🦁b\n").unwrap();
        assert_eq!(edit.deleted_range, 1..5);
        assert_eq!(edit.inserted_bytes, "🦁".as_bytes());

        let mut buf2 = EditBuffer::from_bytes("aéb\n".as_bytes());
        let edit2 = buf2.patch_edited_utf8("aêb\n").unwrap();
        assert_eq!(edit2.deleted_range, 1..3);
        assert_eq!(edit2.inserted_bytes, "ê".as_bytes());

        let mut buf3 = EditBuffer::from_bytes("x€y\n".as_bytes());
        let edit3 = buf3.patch_edited_utf8("x₽y\n").unwrap();
        assert_eq!(edit3.deleted_range, 1..4);
        assert_eq!(edit3.inserted_bytes, "₽".as_bytes());

        let mut buf4 = EditBuffer::from_bytes("a\u{0100}b\n".as_bytes());
        let edit4 = buf4.patch_edited_utf8("a\u{0200}b\n").unwrap();
        assert_eq!(edit4.deleted_range, 1..3);
        assert_eq!(edit4.inserted_bytes, "\u{0200}".as_bytes());
    }

    #[test]
    fn test_invalid_utf8_flagged_for_hex_or_readonly() {
        let raw = b"header: \x00\xff\xfe\nhello\n";
        let buf = EditBuffer::from_bytes(raw);
        assert_eq!(buf.editability(), Editability::InvalidBytesReadOnlyOrHex);
        assert_eq!(buf.raw_bytes(), raw);
    }

    #[test]
    fn test_utf16_surrogate_pair_and_mark_tracking() {
        let mut buf = EditBuffer::from_bytes("let x = \"🦀\";\nlet y = 1;\n".as_bytes());
        let mark = buf.track_mark(buf.line_col_to_byte(1, 4), Bias::Right);
        let semi = buf.line_col_to_byte(0, 14);
        assert_eq!(buf.byte_to_utf16_pos(semi), (0, 12));
        assert_eq!(buf.utf16_pos_to_byte(0, 12), semi);

        buf.replace_raw_bytes(0..0, b"// top\n").unwrap();
        assert_eq!(buf.byte_to_line_col(buf.mark_offset(mark).unwrap()), (2, 4));
    }

    #[test]
    fn test_o1_snapshot_cow_isolation() {
        let mut buf = EditBuffer::from_bytes(b"hello world");
        let snap1 = buf.snapshot();
        let snap2 = buf.snapshot();
        assert_eq!(snap1.root_ptr(), snap2.root_ptr());
        assert_eq!(snap1.root_ptr(), buf.root_ptr());

        buf.commit_transaction(
            6..11,
            b"dream",
            CaretSnapshot { anchor: 6, focus: 11 },
            CaretSnapshot { anchor: 11, focus: 11 },
        )
        .unwrap();
        assert_eq!(snap1.to_bytes(), b"hello world");
        assert_eq!(buf.raw_bytes(), b"hello dream");
        assert_ne!(snap1.root_ptr(), buf.root_ptr());
    }

    #[test]
    fn test_undo_redo_save_point_and_recovery_journal_roundtrip_and_cleanup() {
        let dir = tempfile::tempdir().unwrap();
        let mut buf = EditBuffer::from_bytes(b"hello");
        assert!(!buf.is_dirty());

        let c0 = CaretSnapshot { anchor: 5, focus: 5 };
        let c1 = CaretSnapshot { anchor: 11, focus: 11 };
        buf.commit_transaction(5..5, b" world", c0, c1).unwrap();
        assert!(buf.is_dirty());

        let snap_path = recovery::write_snapshot(dir.path(), "doc-1", None, &buf).unwrap();
        let pending = recovery::scan_pending_recoveries(dir.path()).unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].bytes, b"hello world");

        assert_eq!(buf.undo(), Some(c0));
        assert!(!buf.is_dirty());
        assert_eq!(buf.redo(), Some(c1));
        assert!(buf.is_dirty());

        recovery::clear_snapshot(&snap_path).unwrap();
        assert!(recovery::scan_pending_recoveries(dir.path()).unwrap().is_empty());
    }

    #[test]
    fn test_large_10mib_mid_file_edit_snapshot_and_undo() {
        // 10 MiB buffer (~2560 4 KiB pages)
        let line = b"0123456789abcdef0123456789abcdef\n";
        let mut raw = Vec::with_capacity(10 * 1024 * 1024);
        while raw.len() < 10 * 1024 * 1024 {
            raw.extend_from_slice(line);
        }
        let mut buf = EditBuffer::from_bytes(&raw);
        buf.allow_large_file_editing();
        let mid = buf.len() / 2;

        let snap = buf.snapshot();
        assert_eq!(snap.root_ptr(), buf.root_ptr());

        buf.commit_transaction(
            mid..mid + 4,
            b"DREAM!",
            CaretSnapshot { anchor: mid, focus: mid + 4 },
            CaretSnapshot { anchor: mid + 6, focus: mid + 6 },
        )
        .unwrap();
        assert_eq!(buf.slice_bytes(mid..mid + 6), b"DREAM!");
        assert_eq!(snap.slice_bytes(mid..mid + 4), &raw[mid..mid + 4]);

        buf.undo().unwrap();
        assert_eq!(buf.slice_bytes(mid..mid + 4), &raw[mid..mid + 4]);
        assert!(!buf.is_dirty());
    }

    #[derive(Debug, Clone)]
    enum Op {
        Edit { start: usize, len: usize, data: Vec<u8> },
        Undo,
        Redo,
        Snapshot,
    }

    fn arb_op() -> impl Strategy<Value = Op> {
        prop_oneof![
            4 => (0usize..64, 0usize..16, proptest::collection::vec(b'a'..=b'z', 0..16))
                .prop_map(|(start, len, data)| Op::Edit { start, len, data }),
            2 => Just(Op::Undo),
            2 => Just(Op::Redo),
            1 => Just(Op::Snapshot),
        ]
    }

    proptest! {
        #[test]
        fn prop_edit_undo_redo_matches_reference_model(
            initial in proptest::collection::vec(b'a'..=b'z', 0..32),
            ops in proptest::collection::vec(arb_op(), 1..60),
        ) {
            let mut buf = EditBuffer::from_bytes(&initial);
            let mut history: Vec<Vec<u8>> = vec![initial];
            let mut cursor = 0usize;
            let mut saved_snapshots: Vec<(BufferSnapshot, Vec<u8>)> = Vec::new();

            for op in ops {
                match op {
                    Op::Edit { start, len, data } => {
                        let cur = &history[cursor];
                        let s = if cur.is_empty() { 0 } else { start % (cur.len() + 1) };
                        let e = (s + len).min(cur.len());
                        let mut next = cur.clone();
                        next.splice(s..e, data.iter().copied());
                        if next != *cur {
                            history.truncate(cursor + 1);
                            history.push(next);
                            cursor += 1;
                        }

                        buf.commit_transaction(
                            s..e,
                            &data,
                            CaretSnapshot { anchor: s, focus: e },
                            CaretSnapshot { anchor: s + data.len(), focus: s + data.len() },
                        )
                        .unwrap();
                    }
                    Op::Undo => {
                        if cursor > 0 {
                            cursor -= 1;
                            prop_assert!(buf.undo().is_some());
                        } else {
                            prop_assert!(buf.undo().is_none());
                        }
                    }
                    Op::Redo => {
                        if cursor + 1 < history.len() {
                            cursor += 1;
                            prop_assert!(buf.redo().is_some());
                        } else {
                            prop_assert!(buf.redo().is_none());
                        }
                    }
                    Op::Snapshot => {
                        saved_snapshots.push((buf.snapshot(), history[cursor].clone()));
                    }
                }
                prop_assert_eq!(buf.raw_bytes(), history[cursor].as_slice());
            }

            for (snap, expected) in saved_snapshots {
                prop_assert_eq!(snap.to_bytes(), expected.as_slice());
            }
        }
    }

    #[test]
    #[allow(clippy::reversed_empty_ranges)]
    fn test_strict_range_validation_and_noop_edits() {
        let mut buf = EditBuffer::from_bytes(b"abcdef");
        let r0 = buf.rev();
        assert!(!buf.is_dirty());

        // Inverted & out-of-bounds ranges must return Err(InvalidRange) without mutating
        assert_eq!(
            buf.commit_transaction(4..2, b"X", CaretSnapshot::default(), CaretSnapshot::default()),
            Err(BufferError::InvalidRange {
                start: 4,
                end: 2,
                len: 6,
            })
        );
        assert_eq!(
            buf.commit_transaction(
                usize::MAX..usize::MAX,
                b"X",
                CaretSnapshot::default(),
                CaretSnapshot::default()
            ),
            Err(BufferError::InvalidRange {
                start: usize::MAX,
                end: usize::MAX,
                len: 6,
            })
        );
        assert_eq!(
            buf.replace_raw_bytes(4..2, b"X"),
            Err(BufferError::InvalidRange {
                start: 4,
                end: 2,
                len: 6,
            })
        );
        assert_eq!(buf.raw_bytes(), b"abcdef");
        assert_eq!(buf.rev(), r0);
        assert!(!buf.is_dirty());

        // True no-op edits (empty and same-bytes) must not bump rev, mark dirty, or push undo
        let noop1 = buf
            .commit_transaction(1..1, b"", CaretSnapshot::default(), CaretSnapshot::default())
            .unwrap();
        assert!(noop1.deleted_bytes.is_empty() && noop1.inserted_bytes.is_empty());
        let noop2 = buf
            .commit_transaction(1..4, b"bcd", CaretSnapshot::default(), CaretSnapshot::default())
            .unwrap();
        assert!(noop2.deleted_bytes.is_empty() && noop2.inserted_bytes.is_empty());
        assert_eq!(buf.rev(), r0);
        assert!(!buf.is_dirty());
        assert!(buf.undo().is_none());
    }

    #[test]
    fn test_streaming_4mib_editable_and_incremental_journal_recovery() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("big4m.txt");
        let rec_dir = dir.path().join("rec");

        // 4 MiB UTF-8 file (above the old 2 MiB limit, below the 64 MiB streaming cutoff)
        let mut raw = Vec::with_capacity(4 * 1024 * 1024 + 64);
        for i in 0..65_536u32 {
            raw.extend_from_slice(format!("{i:06} hello dream streaming rope line 0123456789abcdef\n").as_bytes());
        }
        std::fs::write(&file, &raw).unwrap();

        let mut buf = EditBuffer::load_path(&file).unwrap();
        assert_eq!(buf.editability(), Editability::EditableText);
        assert_eq!(buf.charset(), CharsetId::Utf8);

        // Apply two edits separated by two incremental journal flushes
        buf.commit_transaction(
            0..0,
            b"HEADER\n",
            CaretSnapshot::default(),
            CaretSnapshot::default(),
        )
        .unwrap();
        let jrn_path = recovery::flush_incremental_journal(&rec_dir, "big4m", Some(&file), &mut buf)
            .unwrap();
        buf.commit_transaction(
            7..7,
            b"SECOND\n",
            CaretSnapshot::default(),
            CaretSnapshot::default(),
        )
        .unwrap();
        recovery::flush_incremental_journal(&rec_dir, "big4m", Some(&file), &mut buf).unwrap();

        // Journal must be tiny (bytes, not megabytes!)
        let jrn_size = std::fs::metadata(&jrn_path).unwrap().len();
        assert!(
            jrn_size < 4096,
            "incremental journal should be < 4 KiB for 2 small edits on a 4 MiB file, got {jrn_size}"
        );

        // Simulate a partial crash tail appended to the journal
        {
            use std::io::Write;
            let mut f = std::fs::OpenOptions::new().append(true).open(&jrn_path).unwrap();
            f.write_all(&[0xFF, 0x00, 0x00, 0x00, 1, 2, 3]).unwrap();
        }

        // Scan and replay must recover both committed flushes cleanly
        let pending = recovery::scan_pending_recoveries(&rec_dir).unwrap();
        assert_eq!(pending.len(), 1);
        assert!(pending[0].bytes.starts_with(b"HEADER\nSECOND\n000000 "));
        assert_eq!(pending[0].bytes.len(), raw.len() + 14);

        // KeepInMemory conflict path: on-disk file changes externally, set_disk_fingerprint
        // acknowledges new disk state -> journal must fall back to full snapshot so recovery
        // restores the exact in-memory buffer rather than replaying deltas onto the wrong base.
        std::fs::write(&file, b"EXTERNAL LONGER CONTENT\n").unwrap();
        buf.set_disk_fingerprint(Some(DiskFingerprint::from_path(&file).unwrap()));
        let fallback_snap =
            recovery::flush_incremental_journal(&rec_dir, "big4m", Some(&file), &mut buf).unwrap();
        assert_eq!(
            fallback_snap.extension().and_then(|e| e.to_str()),
            Some("dream-recovery")
        );
        let pending2 = recovery::scan_pending_recoveries(&rec_dir).unwrap();
        assert_eq!(pending2.len(), 1);
        assert!(pending2[0].bytes.starts_with(b"HEADER\nSECOND\n000000 "));

        // External reload of a 3 MiB UTF-8 buffer must stay EditableText (not drop to LargeFileReadOnly)
        let three_mib = vec![b'a'; 3 * 1024 * 1024];
        buf.reload_from_bytes_preserving_rev(&three_mib);
        assert_eq!(buf.editability(), Editability::EditableText);
    }

    #[test]
    fn test_randomized_edit_save_crash_recovery_loses_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let file_path = dir.path().join("work.txt");
        let rec_dir = dir.path().join("recovery");

        let mut buf = EditBuffer::from_bytes(b"start\n");
        buf.save_to_path(&file_path).unwrap();
        assert!(!buf.is_dirty());

        let mut seed: u64 = 0xDEAD_BEEF_CAFE_BABE;
        let mut next_u64 = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };

        for step in 0..50 {
            let pos = (next_u64() as usize) % (buf.len() + 1);
            let del = ((next_u64() as usize) % 5).min(buf.len() - pos);
            let insert = format!("step{step}\n");
            buf.commit_transaction(
                pos..pos + del,
                insert.as_bytes(),
                CaretSnapshot { anchor: pos, focus: pos + del },
                CaretSnapshot { anchor: pos + insert.len(), focus: pos + insert.len() },
            )
            .unwrap();

            let snap_path =
                recovery::write_snapshot(&rec_dir, "work-doc", Some(&file_path), &buf).unwrap();

            if step % 15 == 0 {
                buf.save_to_path(&file_path).unwrap();
                recovery::clear_snapshot(&snap_path).unwrap();
            }
        }

        assert!(buf.is_dirty());
        let expected_before_crash = buf.raw_bytes();
        drop(buf);

        let pending = recovery::scan_pending_recoveries(&rec_dir).unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].doc_id, "work-doc");
        assert_eq!(pending[0].original_path.as_deref(), Some(file_path.as_path()));
        assert_eq!(pending[0].bytes, expected_before_crash);

        let mut recovered = EditBuffer::from_bytes(&pending[0].bytes);
        recovered.save_to_path(&file_path).unwrap();
        recovery::clear_snapshot(&pending[0].snapshot_path).unwrap();

        let on_disk = EditBuffer::load_path(&file_path).unwrap();
        assert_eq!(on_disk.raw_bytes(), expected_before_crash);
        assert!(recovery::scan_pending_recoveries(&rec_dir).unwrap().is_empty());
    }

    #[test]
    fn test_binary_journal_no_inflation_compaction_and_orphan_cleanup() {
        let dir = tempfile::tempdir().unwrap();
        let rec_dir = dir.path().join("recovery");
        let file = dir.path().join("paste.txt");
        std::fs::write(&file, b"base\n").unwrap();

        let mut buf = EditBuffer::load_path(&file).unwrap();
        let paste = vec![b'A'; 100 * 1024];
        buf.commit_transaction(
            5..5,
            &paste,
            CaretSnapshot { anchor: 5, focus: 5 },
            CaretSnapshot { anchor: 5 + paste.len(), focus: 5 + paste.len() },
        )
        .unwrap();

        let jpath = recovery::flush_incremental_journal(&rec_dir, "paste-doc", Some(&file), &mut buf)
            .unwrap();
        assert_eq!(jpath.extension().and_then(|e| e.to_str()), Some("dream-journal"));
        let jlen = std::fs::metadata(&jpath).unwrap().len();
        // DRMJRN02 binary format must be ~1.0x (~102.5 KiB), not ~4.0x (400 KiB JSON array)
        assert!(
            jlen < 110 * 1024,
            "expected compact binary journal < 110 KiB, got {jlen} bytes"
        );

        // Trigger compaction by repeatedly replacing the 100 KiB range so the journal grows
        // past max(256 KiB, 2 * buf.len()) while buf.len() stays ~100 KiB.
        for b in *b"BCD" {
            buf.commit_transaction(
                5..5 + 100 * 1024,
                &vec![b; 100 * 1024],
                CaretSnapshot { anchor: 5, focus: 5 },
                CaretSnapshot { anchor: 5 + 100 * 1024, focus: 5 + 100 * 1024 },
            )
            .unwrap();
            let _ = recovery::flush_incremental_journal(&rec_dir, "paste-doc", Some(&file), &mut buf)
                .unwrap();
        }
        // Compacted to a single DRMRCV01 snapshot and deleted the bloated .dream-journal
        assert!(!jpath.exists(), "bloated journal should be compacted away");
        let pending = recovery::scan_pending_recoveries(&rec_dir).unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].bytes, buf.raw_bytes());
        recovery::clear_snapshot(&pending[0].snapshot_path).unwrap();

        // Orphan cleanup: create a fresh journal, then delete the base file -> scan must delete orphan
        let file2 = dir.path().join("orphan.txt");
        std::fs::write(&file2, b"hello\n").unwrap();
        let mut buf2 = EditBuffer::load_path(&file2).unwrap();
        buf2.commit_transaction(
            0..0,
            b"edit ",
            CaretSnapshot { anchor: 0, focus: 0 },
            CaretSnapshot { anchor: 5, focus: 5 },
        )
        .unwrap();
        let orphan_j =
            recovery::flush_incremental_journal(&rec_dir, "orphan-doc", Some(&file2), &mut buf2)
                .unwrap();
        assert!(orphan_j.exists());
        std::fs::remove_file(&file2).unwrap();

        let pending_after = recovery::scan_pending_recoveries(&rec_dir).unwrap();
        assert!(pending_after.is_empty());
        assert!(
            !orphan_j.exists(),
            "unreplayable orphaned journal should be removed during scan"
        );
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn test_paged_file_300mib_opens_in_constant_memory_and_searches_eof() {
        use std::io::{Seek, SeekFrom, Write};

        let dir = tempfile::tempdir().unwrap();
        let big = dir.path().join("huge_300mib.log");
        let total_len: u64 = 300 * 1024 * 1024;
        {
            let mut f = std::fs::File::create(&big).unwrap();
            f.set_len(total_len).unwrap();
            f.seek(SeekFrom::Start(0)).unwrap();
            f.write_all(b"line0_header\nline1_second\n").unwrap();
            f.seek(SeekFrom::Start(total_len - 12)).unwrap();
            f.write_all(b"NEEDLE_AT_EO").unwrap();
        }

        let mut buf = EditBuffer::load_path(&big).unwrap();
        assert!(buf.is_file_backed());
        assert_eq!(buf.len(), total_len as usize);
        assert_eq!(buf.editability(), Editability::LargeFileReadOnly);

        // First lines read from 64 KiB page 0
        let l0_start = buf.line_col_to_byte(0, 0);
        let l1_start = buf.line_col_to_byte(1, 0);
        assert_eq!(buf.slice_bytes(l0_start..l1_start), b"line0_header\n");

        // Random-access slice near EOF (hits 4 MiB LRU page cache)
        assert_eq!(
            buf.slice_bytes((total_len as usize - 12)..total_len as usize),
            b"NEEDLE_AT_EO"
        );

        // Streaming search across 300 MiB finds EOF needle in constant ~64 KiB RAM
        assert_eq!(
            buf.find_bytes(0, b"NEEDLE_AT_EO", false),
            Some(total_len as usize - 12)
        );

        // Piece-Table F5 opt-in: >64 MiB / 300 MiB files can now be edited with OOM safety!
        // Recovery snapshots and in-memory-only APIs remain explicitly refused on file-backed buffers.
        assert_eq!(
            buf.try_snapshot().unwrap_err(),
            BufferError::PagedBufferUnsupported
        );
        assert_eq!(
            buf.try_raw_bytes().unwrap_err(),
            BufferError::PagedBufferUnsupported
        );
        assert!(matches!(
            buf.try_chunks(),
            Err(BufferError::PagedBufferUnsupported)
        ));
        assert_eq!(buf.decoded_utf8(), None);
        assert!(recovery::write_snapshot(dir.path(), "big", Some(&big), &buf).is_err());
        buf.allow_large_file_editing();
        assert_eq!(buf.editability(), Editability::EditableText);
        // Even after unlocking editing, decoded_utf8() and try_* must NOT silently return empty!
        assert_eq!(buf.decoded_utf8(), None);
        assert_eq!(
            buf.try_snapshot().unwrap_err(),
            BufferError::PagedBufferUnsupported
        );
        assert_eq!(
            buf.try_raw_bytes().unwrap_err(),
            BufferError::PagedBufferUnsupported
        );
        assert!(matches!(
            buf.try_chunks(),
            Err(BufferError::PagedBufferUnsupported)
        ));

        // Select-all-delete on 300 MiB + Undo must work in O(1) RAM via Piece::Disk undo!
        buf.commit_transaction(
            0..total_len as usize,
            b"",
            CaretSnapshot { anchor: 0, focus: total_len as usize },
            CaretSnapshot { anchor: 0, focus: 0 },
        )
        .unwrap();
        assert_eq!(buf.len(), 0);
        assert!(buf.undo().is_some());
        assert_eq!(buf.len(), total_len as usize);

        // Edit head + tail, save atomically (streaming Piece::Disk + Piece::Mem), and verify!
        buf.commit_transaction(
            0..5,
            b"EDITED",
            CaretSnapshot { anchor: 0, focus: 5 },
            CaretSnapshot { anchor: 6, focus: 6 },
        )
        .unwrap();
        assert!(buf.is_dirty());
        buf.save_to_path(&big).unwrap();
        assert!(!buf.is_dirty());
        assert_eq!(buf.len(), total_len as usize + 1);
        assert_eq!(buf.slice_bytes(0..13), b"EDITED_header");
        // Undo across save works cleanly via materialized small undo piece!
        assert!(buf.undo().is_some());
        assert_eq!(buf.slice_bytes(0..12), b"line0_header");

        // Unix O_NOFOLLOW journal append guard + relative-path orphan preservation
        #[cfg(unix)]
        {
            let rec_dir = dir.path().join("rec_sec");
            let orig = dir.path().join("normal.txt");
            let victim = dir.path().join("victim.txt");
            std::fs::write(&orig, b"base\n").unwrap();
            std::fs::write(&victim, b"UNTOUCHED").unwrap();
            let mut b = EditBuffer::load_path(&orig).unwrap();
            b.commit_transaction(
                0..0,
                b"A",
                CaretSnapshot { anchor: 0, focus: 0 },
                CaretSnapshot { anchor: 1, focus: 1 },
            )
            .unwrap();
            let jpath =
                recovery::flush_incremental_journal(&rec_dir, "sec-doc", Some(&orig), &mut b)
                    .unwrap();
            // Swap journal with symlink to victim -> next append MUST fail with O_NOFOLLOW
            std::fs::remove_file(&jpath).unwrap();
            std::os::unix::fs::symlink(&victim, &jpath).unwrap();
            b.commit_transaction(
                0..0,
                b"B",
                CaretSnapshot { anchor: 0, focus: 0 },
                CaretSnapshot { anchor: 1, focus: 1 },
            )
            .unwrap();
            assert!(
                recovery::flush_incremental_journal(&rec_dir, "sec-doc", Some(&orig), &mut b)
                    .is_err()
            );
            assert_eq!(std::fs::read(&victim).unwrap(), b"UNTOUCHED");
        }
    }

    /// Reference naive UTF-8 step walk over a raw byte slice (valid + invalid UTF-8).
    fn naive_char_spans(bytes: &[u8]) -> Vec<Range<usize>> {
        let mut spans = Vec::new();
        let mut i = 0usize;
        while i < bytes.len() {
            let w = valid_utf8_char_len(&bytes[i..]).unwrap_or(1);
            spans.push(i..i + w);
            i += w;
        }
        spans
    }

    fn naive_prev(bytes: &[u8], offset: usize) -> usize {
        let off = offset.min(bytes.len());
        if off == 0 {
            return 0;
        }
        for sp in naive_char_spans(bytes) {
            if sp.start < off && off <= sp.end {
                return sp.start;
            }
        }
        off - 1
    }

    fn naive_next(bytes: &[u8], offset: usize) -> usize {
        let off = offset.min(bytes.len());
        if off >= bytes.len() {
            return bytes.len();
        }
        for sp in naive_char_spans(bytes) {
            if sp.start <= off && off < sp.end {
                return sp.end;
            }
        }
        off + 1
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(128))]

        #[test]
        fn prop_char_boundary_steps_match_naive_walk(
            chunks in prop::collection::vec(
                prop_oneof![
                    Just(b"a".to_vec()),
                    Just("é".as_bytes().to_vec()),      // 2-byte UTF-8
                    Just("中".as_bytes().to_vec()),     // 3-byte UTF-8
                    Just("🦀".as_bytes().to_vec()),     // 4-byte UTF-8
                    Just(vec![0x80u8]),                 // orphan continuation byte
                    Just(vec![0xBFu8]),                 // orphan continuation byte
                    Just(vec![0xFFu8]),                 // invalid byte
                    Just(vec![0xC0u8, 0xAFu8]),         // overlong slash
                    Just(vec![0xF0u8, 0x9Fu8]),         // truncated 4-byte sequence
                    Just(vec![0xE2u8, 0x82u8]),         // truncated 3-byte sequence
                ],
                0..48,
            )
        ) {
            let raw: Vec<u8> = chunks.into_iter().flatten().collect();
            let buf = EditBuffer::from_bytes(&raw);
            prop_assert_eq!(buf.prev_char_boundary(0), 0);
            prop_assert_eq!(buf.next_char_boundary(raw.len()), raw.len());
            prop_assert_eq!(buf.next_char_boundary(raw.len() + 99), raw.len());
            for off in 0..=raw.len() {
                let p = buf.prev_char_boundary(off);
                let n = buf.next_char_boundary(off);
                prop_assert_eq!(p, naive_prev(&raw, off));
                prop_assert_eq!(n, naive_next(&raw, off));
                if off > 0 {
                    prop_assert!(p < off, "prev({off}) must strictly decrease");
                }
                if off < raw.len() {
                    prop_assert!(n > off, "next({off}) must strictly increase");
                }
            }
        }
    }

    #[test]
    fn test_v053_p1_corrupted_journal_tail_sets_partial_recovery_flag() {
        use std::io::Write;
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("notes.txt");
        let rec_dir = dir.path().join("rec");
        std::fs::write(&file, "hello world\n").unwrap();

        let mut buf = EditBuffer::load_path(&file).unwrap();
        buf.commit_transaction(
            0..0,
            b"FIRST ",
            CaretSnapshot { anchor: 0, focus: 0 },
            CaretSnapshot { anchor: 6, focus: 6 },
        )
        .unwrap();
        let jpath =
            recovery::flush_incremental_journal(&rec_dir, "doc_partial", Some(&file), &mut buf)
                .unwrap();

        // Append a second edit and flush, then corrupt the trailing bytes of the journal
        buf.commit_transaction(
            6..6,
            b"SECOND ",
            CaretSnapshot { anchor: 6, focus: 6 },
            CaretSnapshot { anchor: 13, focus: 13 },
        )
        .unwrap();
        let _ = recovery::flush_incremental_journal(&rec_dir, "doc_partial", Some(&file), &mut buf)
            .unwrap();

        // Corrupt last 12 bytes to simulate a torn/corrupted tail record
        {
            let mut f = std::fs::OpenOptions::new()
                .append(true)
                .open(&jpath)
                .unwrap();
            f.write_all(&[0xDE, 0xAD, 0xBE, 0xEF, 0x00, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07])
                .unwrap();
            f.sync_all().unwrap();
        }

        let pending = recovery::scan_pending_recoveries(&rec_dir).unwrap();
        assert_eq!(pending.len(), 1);
        assert!(
            pending[0].partial_recovery,
            "corrupted/truncated tail must flag partial_recovery = true"
        );
        assert_eq!(pending[0].discarded_tail_bytes, 12);
        assert_eq!(
            String::from_utf8_lossy(&pending[0].bytes),
            "FIRST SECOND hello world\n"
        );
    }
}
