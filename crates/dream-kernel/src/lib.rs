#![forbid(unsafe_code)]

//! Pure-Rust, Rune-independent Editor Microkernel for Dream.
//!
//! Layered into three Cargo features:
//! - `core` (default): generational `u64` handles, buffers, O(1) CoW snapshots,
//!   marks, UTF-8/UTF-16 coordinates, undo/redo, and ABI version/capability query.
//! - `workspace`: multi-workspace isolation, unforgeable `TrustToken` minting,
//!   cross-file atomic `apply_workspace_edit` + `undo_workspace_group`, save/reload,
//!   crash recovery, and kernel-owned `apply_disk_change` policy.
//! - `extensibility`: `Send + Clone` `KernelInbox`, `pump_inbox`, semantic
//!   `DecorationStore`, `ServiceRegistry`, `CommandRegistry`, `DreamComponent`
//!   lifecycle, and non-lossy `KernelEvent` queue.

pub mod handles;
#[cfg(feature = "workspace")]
pub mod workspace;
#[cfg(feature = "extensibility")]
pub mod decorations;
#[cfg(feature = "extensibility")]
pub mod events;
#[cfg(feature = "extensibility")]
pub mod inbox;
#[cfg(feature = "extensibility")]
pub mod registry;

pub use dream_buffer::hash::Sha256;
pub use dream_buffer::{
    Bias, BufferRev, CaretSnapshot, CharsetId, DiskFingerprint, Editability, LineEnding, MarkId,
};
pub use handles::{BufferId, ComponentId, KernelError, KernelErrorCode, WorkspaceId};

#[cfg(all(feature = "workspace", not(target_arch = "wasm32")))]
#[doc(hidden)]
pub use workspace::AsyncSavePlan;
#[cfg(feature = "workspace")]
pub use workspace::{
    ConflictResolution, ExternalChangeOutcome, FsEntry, FsEntryKind, WorkspaceEditGroupId,
    WorkspaceEditReceipt,
};
#[cfg(all(feature = "workspace", not(target_arch = "wasm32")))]
pub use dream_buffer::recovery::PendingRecovery;
#[cfg(feature = "extensibility")]
pub use decorations::{DecorationItem, DecorationKind};
#[cfg(feature = "extensibility")]
pub use events::{CommandRequestId, KernelEvent};
#[cfg(feature = "extensibility")]
pub use inbox::{InboxMessage, KernelInbox};
#[cfg(feature = "extensibility")]
pub use registry::{
    CommandDescriptor, ComponentContext, DreamComponent, PaneKindDescriptor, ServiceValue,
    SlotDescriptor,
};

use dream_buffer::EditBuffer;
use handles::SlotArena;
use serde::{Deserialize, Serialize};
use std::ops::Range;
use std::path::PathBuf;
use std::sync::Arc;

/// Current kernel ABI version `(major, minor, patch)`.
///
/// Bumped to `(0, 2, 0)` in v0.4.1 for SDK-era async open/save/paged-save/journal hooks.
pub const KERNEL_API_VERSION: (u32, u32, u32) = (0, 2, 0);

/// Returns the kernel ABI version so FFI/Python/WASM hosts can detect mismatches.
#[must_use]
pub const fn kernel_api_version() -> (u32, u32, u32) {
    KERNEL_API_VERSION
}

/// Capabilities compiled into this `dream-kernel` build.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KernelCapabilities {
    pub api_version: (u32, u32, u32),
    pub core: bool,
    pub workspace: bool,
    pub extensibility: bool,
}

/// Returns the feature capabilities compiled into this `dream-kernel` build.
#[must_use]
pub const fn kernel_capabilities() -> KernelCapabilities {
    KernelCapabilities {
        api_version: KERNEL_API_VERSION,
        core: cfg!(feature = "core"),
        workspace: cfg!(feature = "workspace"),
        extensibility: cfg!(feature = "extensibility"),
    }
}

/// Input specification for opening a buffer in [`Kernel::open_buffer`].
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum BufferSource {
    /// Open an in-memory buffer with a display name and initial raw bytes.
    InMemory {
        name: String,
        bytes: Vec<u8>,
        path: Option<PathBuf>,
    },
    /// Load a buffer from a filesystem path (native targets only).
    #[cfg(not(target_arch = "wasm32"))]
    FilePath(PathBuf),
}

impl BufferSource {
    /// Convenience constructor for an in-memory buffer.
    #[must_use]
    pub fn from_bytes(name: impl Into<String>, bytes: &[u8]) -> Self {
        Self::InMemory {
            name: name.into(),
            bytes: bytes.to_vec(),
            path: None,
        }
    }

    /// Convenience constructor for an in-memory buffer associated with a path.
    #[must_use]
    pub fn from_bytes_with_path(
        name: impl Into<String>,
        path: PathBuf,
        bytes: &[u8],
    ) -> Self {
        Self::InMemory {
            name: name.into(),
            bytes: bytes.to_vec(),
            path: Some(path),
        }
    }
}

fn default_true() -> bool {
    true
}

/// Metadata snapshot of an open buffer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BufferInfo {
    pub id: BufferId,
    pub name: String,
    pub path: Option<PathBuf>,
    pub rev: BufferRev,
    pub byte_len: usize,
    pub line_count: usize,
    /// `true` when `line_count` is exact. Always `true` for in-memory (`<= 64 MiB`)
    /// buffers; for `>64 MiB` disk-paged buffers, `false` while `line_count` is a
    /// scanned lower bound (flips `true` once a full scan reaches EOF, and flips back
    /// to `false` on edits that invalidate checkpoints until rescanned).
    #[serde(default = "default_true")]
    pub line_count_exact: bool,
    pub charset: CharsetId,
    pub line_ending: LineEnding,
    pub editability: Editability,
    pub is_dirty: bool,
    pub has_disk_conflict: bool,
    /// If the buffer's path is a symlink (or traverses a symlinked parent directory),
    /// holds the resolved canonical target path so hosts can warn users loudly that
    /// saving writes to the real target (Emacs `vc-follow-symlinks` / truename rule).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub symlink_target: Option<PathBuf>,
}

/// Serializable, FFI-safe edit operation passed to [`Kernel::apply_edit`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub enum EditOp {
    /// Replace a raw byte range with `bytes`.
    ReplaceBytes {
        range: Range<usize>,
        bytes: Vec<u8>,
    },
    /// Replace a raw byte range with explicit before/after caret positions.
    ReplaceBytesWithCaret {
        range: Range<usize>,
        bytes: Vec<u8>,
        caret_before: CaretSnapshot,
        caret_after: CaretSnapshot,
    },
    /// Patch LF-normalized UTF-8 text losslessly back into the buffer.
    PatchUtf8 { new_utf8: String },
}

/// Receipt returned by [`Kernel::apply_edit`] containing the new revision and exact delta.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EditReceipt {
    pub buffer_id: BufferId,
    pub rev: BufferRev,
    pub deleted_range: Range<usize>,
    pub inserted: Arc<[u8]>,
}

/// Immutable, thread-safe (`Send + Sync`) byte snapshot of a buffer at a fixed revision.
///
/// Created in O(1) via `Arc::clone` of the cached `Arc<[u8]>` (or lazily shared across
/// snapshots at the same revision); mutations invalidate the cache without mutating
/// any live snapshot.
#[derive(Debug, Clone)]
pub struct KernelSnapshot {
    pub rev: BufferRev,
    pub bytes: Arc<[u8]>,
}

/// Line content returned by [`Kernel::read_lines`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub enum LineText {
    /// Valid UTF-8 line text (excluding line terminator unless preserved).
    Utf8(String),
    /// Non-UTF-8 raw line bytes (for binary / invalid-byte buffers).
    Raw(Vec<u8>),
}

/// Coordinate system for [`Kernel::byte_to_pos`] and [`Kernel::pos_to_byte`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum PositionEncoding {
    Utf8Bytes,
    Utf16CodeUnits,
}

/// Logical line/column position.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct TextPosition {
    pub line: u32,
    pub col: u32,
}

pub(crate) struct BufferEntry {
    pub(crate) name: String,
    pub(crate) path: Option<PathBuf>,
    pub(crate) buffer: EditBuffer,
    pub(crate) has_disk_conflict: bool,
    /// Cached `Arc<[u8]>` for O(1) repeated `snapshot_buffer` calls at the same revision.
    pub(crate) cached_snapshot: Option<(BufferRev, Arc<[u8]>)>,
    /// Last observed `(len, mtime, ctime)` on disk so idle polling and pre-save checks
    /// avoid re-reading unchanged files while remaining immune to `utimens` mtime forgery.
    #[cfg(all(feature = "workspace", not(target_arch = "wasm32")))]
    pub(crate) last_disk_meta: Option<DiskStatMeta>,
    /// Canonical parent directory recorded when the buffer was opened/saved, plus whether
    /// that parent was already a symlink at open time (preserves legitimate symlinked
    /// project dirs like `~/projects -> /mnt/data` while blocking post-open swaps).
    #[cfg(all(feature = "workspace", not(target_arch = "wasm32")))]
    pub(crate) opened_canonical_parent: Option<(PathBuf, bool)>,
    /// Unix `(dev, ino)` file identity used to detect hardlink aliases across open buffers.
    #[cfg(all(unix, feature = "workspace"))]
    pub(crate) file_id: Option<(u64, u64)>,
    /// Cached canonical symlink target computed once at open/save/reload/rename (Emacs
    /// `buffer-file-truename` model — zero per-keystroke `lstat`/`realpath` syscalls).
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) symlink_target: Option<PathBuf>,
}

#[cfg(all(feature = "workspace", not(target_arch = "wasm32")))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct DiskStatMeta {
    pub(crate) len: u64,
    pub(crate) mtime: Option<std::time::SystemTime>,
    /// Unix inode change time `(ctime_sec, ctime_nsec)` — unrestorable via `utimens`.
    pub(crate) ctime: Option<(i64, i64)>,
}

impl BufferEntry {
    fn new(name: String, path: Option<PathBuf>, buffer: EditBuffer) -> Self {
        #[cfg(all(feature = "workspace", not(target_arch = "wasm32")))]
        let last_disk_meta = path.as_deref().and_then(read_disk_meta);
        #[cfg(all(feature = "workspace", not(target_arch = "wasm32")))]
        let opened_canonical_parent = path.as_deref().and_then(canonical_parent_of);
        #[cfg(all(unix, feature = "workspace"))]
        let file_id = path.as_deref().and_then(read_disk_file_id);
        #[cfg(not(target_arch = "wasm32"))]
        let symlink_target = path.as_deref().and_then(resolve_symlink_target_if_differs);
        Self {
            name,
            path,
            buffer,
            has_disk_conflict: false,
            cached_snapshot: None,
            #[cfg(all(feature = "workspace", not(target_arch = "wasm32")))]
            last_disk_meta,
            #[cfg(all(feature = "workspace", not(target_arch = "wasm32")))]
            opened_canonical_parent,
            #[cfg(all(unix, feature = "workspace"))]
            file_id,
            #[cfg(not(target_arch = "wasm32"))]
            symlink_target,
        }
    }

    pub(crate) fn snapshot(&mut self) -> KernelSnapshot {
        let rev = self.buffer.rev();
        if let Some((cached_rev, ref arc)) = self.cached_snapshot
            && cached_rev == rev {
                return KernelSnapshot {
                    rev,
                    bytes: Arc::clone(arc),
                };
            }
        let arc: Arc<[u8]> = Arc::from(self.buffer.raw_bytes());
        self.cached_snapshot = Some((rev, Arc::clone(&arc)));
        KernelSnapshot { rev, bytes: arc }
    }

    pub(crate) fn invalidate_snapshot_cache(&mut self) {
        self.cached_snapshot = None;
    }
}

#[cfg(all(feature = "workspace", not(target_arch = "wasm32")))]
pub(crate) fn read_disk_meta(path: &std::path::Path) -> Option<DiskStatMeta> {
    let meta = std::fs::metadata(path).ok()?;
    #[cfg(unix)]
    let ctime = {
        use std::os::unix::fs::MetadataExt;
        Some((meta.ctime(), meta.ctime_nsec()))
    };
    #[cfg(not(unix))]
    let ctime = None;
    Some(DiskStatMeta {
        len: meta.len(),
        mtime: meta.modified().ok(),
        ctime,
    })
}

#[cfg(all(feature = "workspace", not(target_arch = "wasm32")))]
pub(crate) fn canonical_parent_of(path: &std::path::Path) -> Option<(PathBuf, bool)> {
    let parent = match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => std::path::Path::new("."),
    };
    let is_symlink = std::fs::symlink_metadata(parent)
        .map(|m| m.file_type().is_symlink())
        .unwrap_or(false);
    std::fs::canonicalize(parent).ok().map(|c| (c, is_symlink))
}

#[cfg(all(unix, feature = "workspace"))]
pub(crate) fn read_disk_file_id(path: &std::path::Path) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    let meta = std::fs::metadata(path).ok()?;
    Some((meta.dev(), meta.ino()))
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn resolve_symlink_target_if_differs(path: &std::path::Path) -> Option<PathBuf> {
    let is_direct_symlink = std::fs::symlink_metadata(path)
        .map(|m| m.file_type().is_symlink())
        .unwrap_or(false);
    let canon = std::fs::canonicalize(path).ok()?;
    if is_direct_symlink {
        return Some(canon);
    }
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir().ok()?.join(path)
    };
    if canon != abs {
        Some(canon)
    } else {
        None
    }
}

/// Main-thread, in-process Editor Microkernel (`!Sync`, `#![forbid(unsafe_code)]`).
pub struct Kernel {
    pub(crate) buffers: SlotArena<BufferEntry>,
    #[cfg(feature = "workspace")]
    pub(crate) workspaces: SlotArena<workspace::WorkspaceEntry>,
    #[cfg(feature = "workspace")]
    pub(crate) workspace_edit_groups: Vec<workspace::WorkspaceEditGroup>,
    #[cfg(feature = "workspace")]
    pub(crate) next_group_id: u64,
    #[cfg(feature = "extensibility")]
    pub(crate) inbox_state: Arc<inbox::InboxShared>,
    #[cfg(feature = "extensibility")]
    pub(crate) events: events::EventQueue,
    #[cfg(feature = "extensibility")]
    pub(crate) decorations: decorations::DecorationStore,
    #[cfg(feature = "extensibility")]
    pub(crate) registry: registry::RegistryState,
}

impl Default for Kernel {
    fn default() -> Self {
        Self::new()
    }
}

impl Kernel {
    /// Creates a new empty `Kernel`.
    #[must_use]
    pub fn new() -> Self {
        #[cfg(all(feature = "workspace", not(target_arch = "wasm32")))]
        workspace::init_trust_authority();
        Self {
            buffers: SlotArena::new(),
            #[cfg(feature = "workspace")]
            workspaces: SlotArena::new(),
            #[cfg(feature = "workspace")]
            workspace_edit_groups: Vec::new(),
            #[cfg(feature = "workspace")]
            next_group_id: 1,
            #[cfg(feature = "extensibility")]
            inbox_state: Arc::new(inbox::InboxShared::new()),
            #[cfg(feature = "extensibility")]
            events: events::EventQueue::new(),
            #[cfg(feature = "extensibility")]
            decorations: decorations::DecorationStore::default(),
            #[cfg(feature = "extensibility")]
            registry: registry::RegistryState::default(),
        }
    }

    /// Opens a buffer from `source` and returns its generational [`BufferId`].
    pub fn open_buffer(&mut self, source: BufferSource) -> Result<BufferId, KernelError> {
        let entry = match source {
            BufferSource::InMemory { name, bytes, path } => {
                BufferEntry::new(name, path, EditBuffer::from_bytes(&bytes))
            }
            #[cfg(not(target_arch = "wasm32"))]
            BufferSource::FilePath(path) => {
                let buf = EditBuffer::load_path(&path)?;
                let name = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("untitled")
                    .to_owned();
                BufferEntry::new(name, Some(path), buf)
            }
        };
        let (idx, generation) = self.buffers.insert(entry);
        let id = BufferId::from_parts(idx, generation);
        #[cfg(feature = "extensibility")]
        self.events.push(KernelEvent::BufferOpened { buffer_id: id });
        Ok(id)
    }

    /// Attaches an [`EditBuffer`] that was already loaded off-thread (e.g. by
    /// `dream-sdk`'s async file loader) without re-reading the file on the UI thread.
    pub fn attach_loaded_buffer(&mut self, path: PathBuf, buffer: EditBuffer) -> BufferId {
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("untitled")
            .to_owned();
        let entry = BufferEntry::new(name, Some(path), buffer);
        let (idx, generation) = self.buffers.insert(entry);
        let id = BufferId::from_parts(idx, generation);
        #[cfg(feature = "extensibility")]
        self.events.push(KernelEvent::BufferOpened { buffer_id: id });
        id
    }

    /// Closes `id`, invalidating all existing copies of that handle.
    pub fn close_buffer(&mut self, id: BufferId) -> Result<(), KernelError> {
        self.buffers
            .remove(id.index(), id.generation())
            .ok_or(KernelError::InvalidHandle)?;
        #[cfg(feature = "extensibility")]
        {
            self.decorations.clear_buffer(id);
            self.events.push(KernelEvent::BufferClosed { buffer_id: id });
        }
        Ok(())
    }

    /// Returns the buffer's current [`Editability`] in O(1) with zero syscalls and
    /// zero heap allocations (intended for per-keystroke hot paths).
    pub fn buffer_editability(&self, id: BufferId) -> Result<Editability, KernelError> {
        Ok(self.get_buffer(id)?.buffer.editability())
    }

    /// Returns the buffer's current [`BufferRev`] in O(1) with zero syscalls and
    /// zero heap allocations (intended for LSP/render change checks).
    pub fn buffer_rev(&self, id: BufferId) -> Result<BufferRev, KernelError> {
        Ok(self.get_buffer(id)?.buffer.rev())
    }

    /// Returns metadata for `id` (zero syscalls; `symlink_target` is cached at
    /// open/save/reload/rename time like Emacs `buffer-file-truename`).
    pub fn buffer_info(&self, id: BufferId) -> Result<BufferInfo, KernelError> {
        let entry = self.get_buffer(id)?;
        #[cfg(not(target_arch = "wasm32"))]
        let symlink_target = entry.symlink_target.clone();
        #[cfg(target_arch = "wasm32")]
        let symlink_target = None;
        Ok(BufferInfo {
            id,
            name: entry.name.clone(),
            path: entry.path.clone(),
            rev: entry.buffer.rev(),
            byte_len: entry.buffer.len(),
            line_count: entry.buffer.line_count(),
            line_count_exact: entry.buffer.is_line_count_exact(),
            charset: entry.buffer.charset(),
            line_ending: entry.buffer.line_ending(),
            editability: entry.buffer.editability(),
            is_dirty: entry.buffer.is_dirty(),
            has_disk_conflict: entry.has_disk_conflict,
            symlink_target,
        })
    }

    /// Returns an immutable, `Send + Sync` byte snapshot for `id`.
    ///
    /// Refuses `>64 MiB` disk-paged buffers with [`KernelError::NotEditableText`] so
    /// callers cannot OOM by materializing multi-hundred-MiB / multi-GiB files in RAM.
    /// For `>64 MiB` buffers, use `dream-sdk`'s streaming `save_buffer_async` and
    /// `search_buffer_async` APIs instead.
    pub fn snapshot_buffer(&mut self, id: BufferId) -> Result<KernelSnapshot, KernelError> {
        let entry = self.get_buffer_mut(id)?;
        if entry.buffer.is_file_backed() {
            return Err(KernelError::NotEditableText);
        }
        Ok(entry.snapshot())
    }

    /// Internal async bridge: captures a zero-copy streaming search handle for `>64 MiB`
    /// disk-paged buffers (returns `Ok(None)` for in-memory buffers).
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)]
    pub fn capture_paged_async_search(
        &self,
        id: BufferId,
    ) -> Result<Option<dream_buffer::PagedAsyncSearch>, KernelError> {
        let entry = self.get_buffer(id)?;
        Ok(entry.buffer.capture_paged_async_search())
    }

    /// Reads up to `count` lines starting at 0-based `start_line`.
    ///
    /// If `expected_rev` is `Some(rev)` and differs from the buffer's current revision,
    /// returns [`KernelError::StaleRevision`]. Passing `None` skips the revision check.
    pub fn read_lines(
        &self,
        id: BufferId,
        expected_rev: Option<BufferRev>,
        start_line: usize,
        count: usize,
    ) -> Result<Vec<LineText>, KernelError> {
        let entry = self.get_buffer(id)?;
        Self::check_rev(entry.buffer.rev(), expected_rev)?;

        if entry.buffer.is_file_backed() {
            const MAX_PAGED_LINE_BYTES: usize = 64 * 1024;
            let mut out = Vec::with_capacity(count.min(256));
            for line in start_line..start_line.saturating_add(count) {
                let Some((mut raw, ended_with_nl)) = entry
                    .buffer
                    .read_file_backed_line_capped(line, MAX_PAGED_LINE_BYTES)
                else {
                    break;
                };
                if raw.ends_with(b"\r\n") {
                    raw.truncate(raw.len() - 2);
                } else if raw.ends_with(b"\n") {
                    raw.truncate(raw.len() - 1);
                }
                match String::from_utf8(raw) {
                    Ok(s) => out.push(LineText::Utf8(s)),
                    Err(e) => out.push(LineText::Raw(e.into_bytes())),
                }
                if !ended_with_nl {
                    break;
                }
            }
            return Ok(out);
        }

        let total_lines = entry.buffer.line_count();
        let end_line = start_line.saturating_add(count).min(total_lines);
        let mut out = Vec::with_capacity(end_line.saturating_sub(start_line));

        for line in start_line..end_line {
            let start_byte = entry.buffer.line_col_to_byte(line, 0);
            let next_byte = if line + 1 < total_lines {
                entry.buffer.line_col_to_byte(line + 1, 0)
            } else {
                entry.buffer.len()
            };
            let mut raw = entry.buffer.slice_bytes(start_byte..next_byte);
            if raw.ends_with(b"\r\n") {
                raw.truncate(raw.len() - 2);
            } else if raw.ends_with(b"\n") {
                raw.truncate(raw.len() - 1);
            }
            match String::from_utf8(raw) {
                Ok(s) => out.push(LineText::Utf8(s)),
                Err(e) => out.push(LineText::Raw(e.into_bytes())),
            }
        }
        Ok(out)
    }

    /// Reads raw bytes in `range`, optionally checking `expected_rev`.
    ///
    /// Returns [`KernelError::InvalidRange`] if `range` is out of bounds or exceeds
    /// [`EditBuffer::MAX_PAGED_SLICE_BYTES`] (16 MiB) on a file-backed `>256 MiB` buffer.
    pub fn read_bytes(
        &self,
        id: BufferId,
        expected_rev: Option<BufferRev>,
        range: Range<usize>,
    ) -> Result<Vec<u8>, KernelError> {
        let entry = self.get_buffer(id)?;
        Self::check_rev(entry.buffer.rev(), expected_rev)?;
        if range.start > range.end || range.end > entry.buffer.len() {
            return Err(KernelError::InvalidRange);
        }
        if entry.buffer.is_file_backed() && range.len() > EditBuffer::MAX_PAGED_SLICE_BYTES {
            return Err(KernelError::InvalidRange);
        }
        Ok(entry.buffer.slice_bytes(range))
    }

    /// Returns `true` if `id` is backed by a disk-paged `>256 MiB` file rather than
    /// an in-memory `ByteRope`.
    pub fn is_file_backed(&self, id: BufferId) -> Result<bool, KernelError> {
        Ok(self.get_buffer(id)?.buffer.is_file_backed())
    }

    /// Explicitly upgrades a `LargeFileReadOnly` buffer (including `>64 MiB` disk-backed
    /// Piece-Table buffers) into `EditableText` with OOM-safe dirty-RAM caps.
    pub fn allow_large_file_editing(&mut self, id: BufferId) -> Result<(), KernelError> {
        let entry = self.get_buffer_mut(id)?;
        entry.buffer.allow_large_file_editing();
        Ok(())
    }

    /// Streams over 4 KiB rope leaves to find `needle` at or after `start_offset`
    /// with O(1) extra memory (never flattens the buffer).
    pub fn find_bytes(
        &self,
        id: BufferId,
        start_offset: usize,
        needle: &[u8],
        wrap: bool,
    ) -> Result<Option<usize>, KernelError> {
        let entry = self.get_buffer(id)?;
        Ok(entry.buffer.find_bytes(start_offset, needle, wrap))
    }

    /// Applies a single [`EditOp`] to `id`, returning an [`EditReceipt`].
    ///
    /// Strictly validates byte ranges (never overflows or silently clamps) and
    /// enforces `Editability::EditableText`.
    pub fn apply_edit(&mut self, id: BufferId, op: EditOp) -> Result<EditReceipt, KernelError> {
        let (receipt, mutated) = {
            let entry = self.get_buffer_mut(id)?;
            if entry.buffer.editability() != Editability::EditableText {
                return Err(KernelError::NotEditableText);
            }
            let buf_len = entry.buffer.len();
            let rev_before = entry.buffer.rev();
            let edit = match op {
                EditOp::ReplaceBytes { range, bytes } => {
                    if range.start > range.end || range.end > buf_len {
                        return Err(KernelError::InvalidRange);
                    }
                    let after_pos = range
                        .start
                        .checked_add(bytes.len())
                        .ok_or(KernelError::InvalidRange)?;
                    let before = CaretSnapshot {
                        anchor: range.start,
                        focus: range.end,
                    };
                    let after = CaretSnapshot {
                        anchor: after_pos,
                        focus: after_pos,
                    };
                    entry.buffer.commit_transaction(range, &bytes, before, after)?
                }
                EditOp::ReplaceBytesWithCaret {
                    range,
                    bytes,
                    caret_before,
                    caret_after,
                } => {
                    if range.start > range.end || range.end > buf_len {
                        return Err(KernelError::InvalidRange);
                    }
                    let _ = range
                        .start
                        .checked_add(bytes.len())
                        .ok_or(KernelError::InvalidRange)?;
                    entry
                        .buffer
                        .commit_transaction(range, &bytes, caret_before, caret_after)?
                }
                EditOp::PatchUtf8 { new_utf8 } => entry.buffer.patch_edited_utf8(&new_utf8)?,
            };
            let mutated = entry.buffer.rev() != rev_before;
            if mutated {
                entry.invalidate_snapshot_cache();
            }
            let inserted: Arc<[u8]> = Arc::from(edit.inserted_bytes);
            (
                EditReceipt {
                    buffer_id: id,
                    rev: entry.buffer.rev(),
                    deleted_range: edit.deleted_range,
                    inserted,
                },
                mutated,
            )
        };

        #[cfg(feature = "extensibility")]
        if mutated {
            self.decorations.adjust_for_edit(
                receipt.buffer_id,
                receipt.deleted_range.clone(),
                receipt.inserted.len(),
            );
            self.events.push(KernelEvent::BufferEdited {
                buffer_id: receipt.buffer_id,
                rev: receipt.rev,
                deleted_range: receipt.deleted_range.clone(),
                inserted: Arc::clone(&receipt.inserted),
            });
        }
        let _ = mutated;

        Ok(receipt)
    }

    /// Undoes the last edit on `id`.
    pub fn undo(&mut self, id: BufferId) -> Result<Option<CaretSnapshot>, KernelError> {
        let (result, rev) = {
            let entry = self.get_buffer_mut(id)?;
            let res = entry.buffer.undo_with_edit();
            if res.is_some() {
                entry.invalidate_snapshot_cache();
            }
            (res, entry.buffer.rev())
        };
        #[cfg(feature = "extensibility")]
        if let Some((_, ref applied)) = result {
            self.decorations.adjust_for_edit(
                id,
                applied.deleted_range.clone(),
                applied.inserted_bytes.len(),
            );
            self.events.push(KernelEvent::BufferUndone {
                buffer_id: id,
                rev,
            });
        }
        let _ = rev;
        Ok(result.map(|(caret, _)| caret))
    }

    /// Re-applies the last undone edit on `id`.
    pub fn redo(&mut self, id: BufferId) -> Result<Option<CaretSnapshot>, KernelError> {
        let (result, rev) = {
            let entry = self.get_buffer_mut(id)?;
            let res = entry.buffer.redo_with_edit();
            if res.is_some() {
                entry.invalidate_snapshot_cache();
            }
            (res, entry.buffer.rev())
        };
        #[cfg(feature = "extensibility")]
        if let Some((_, ref applied)) = result {
            self.decorations.adjust_for_edit(
                id,
                applied.deleted_range.clone(),
                applied.inserted_bytes.len(),
            );
            self.events.push(KernelEvent::BufferRedone {
                buffer_id: id,
                rev,
            });
        }
        let _ = rev;
        Ok(result.map(|(caret, _)| caret))
    }

    /// Tracks a byte offset mark with `bias` on `id`.
    pub fn track_mark(&mut self, id: BufferId, byte: usize, bias: Bias) -> Result<MarkId, KernelError> {
        let entry = self.get_buffer_mut(id)?;
        Ok(entry.buffer.track_mark(byte, bias))
    }

    /// Removes a tracked mark from `id`.
    pub fn untrack_mark(&mut self, id: BufferId, mark: MarkId) -> Result<bool, KernelError> {
        let entry = self.get_buffer_mut(id)?;
        Ok(entry.buffer.untrack_mark(mark))
    }

    /// Returns the current byte offset of `mark` on `id`.
    pub fn mark_offset(&self, id: BufferId, mark: MarkId) -> Result<Option<usize>, KernelError> {
        let entry = self.get_buffer(id)?;
        Ok(entry.buffer.mark_offset(mark))
    }

    /// Converts a byte offset to a [`TextPosition`] in the requested encoding.
    pub fn byte_to_pos(
        &self,
        id: BufferId,
        byte: usize,
        encoding: PositionEncoding,
    ) -> Result<TextPosition, KernelError> {
        let entry = self.get_buffer(id)?;
        let (line, col) = match encoding {
            PositionEncoding::Utf8Bytes => {
                let (l, c) = entry.buffer.byte_to_line_col(byte);
                (l as u32, c as u32)
            }
            PositionEncoding::Utf16CodeUnits => entry.buffer.byte_to_utf16_pos(byte),
        };
        Ok(TextPosition { line, col })
    }

    /// Converts a [`TextPosition`] in the requested encoding to a byte offset.
    pub fn pos_to_byte(
        &self,
        id: BufferId,
        pos: TextPosition,
        encoding: PositionEncoding,
    ) -> Result<usize, KernelError> {
        let entry = self.get_buffer(id)?;
        let byte = match encoding {
            PositionEncoding::Utf8Bytes => {
                entry.buffer.line_col_to_byte(pos.line as usize, pos.col as usize)
            }
            PositionEncoding::Utf16CodeUnits => entry.buffer.utf16_pos_to_byte(pos.line, pos.col),
        };
        Ok(byte)
    }

    /// Returns the byte range of 0-based `line` **excluding** its trailing `\r\n` or `\n`.
    pub fn line_content_range(&self, id: BufferId, line: usize) -> Result<Range<usize>, KernelError> {
        let entry = self.get_buffer(id)?;
        let total_lines = entry.buffer.line_count();
        let line = line.min(total_lines.saturating_sub(1));
        let start = entry.buffer.line_col_to_byte(line, 0);
        let raw_end = if line + 1 < total_lines {
            entry.buffer.line_col_to_byte(line + 1, 0)
        } else {
            entry.buffer.len()
        };
        let mut content_end = raw_end;
        if content_end > start {
            let tail_start = content_end.saturating_sub(2).max(start);
            let tail = entry.buffer.slice_bytes(tail_start..content_end);
            if tail.ends_with(b"\r\n") {
                content_end -= 2;
            } else if tail.ends_with(b"\n") {
                content_end -= 1;
            }
        }
        Ok(start..content_end)
    }

    /// Returns the line ending (`"\r\n"` or `"\n"`) used by 0-based `line` (falling
    /// back to the buffer's dominant ending if `line` has no trailing newline).
    pub fn line_ending_at(&self, id: BufferId, line: usize) -> Result<&'static str, KernelError> {
        let entry = self.get_buffer(id)?;
        let total_lines = entry.buffer.line_count();
        let line = line.min(total_lines.saturating_sub(1));
        let start = entry.buffer.line_col_to_byte(line, 0);
        let raw_end = if line + 1 < total_lines {
            entry.buffer.line_col_to_byte(line + 1, 0)
        } else {
            entry.buffer.len()
        };
        if raw_end > start {
            let tail_start = raw_end.saturating_sub(2).max(start);
            let tail = entry.buffer.slice_bytes(tail_start..raw_end);
            if tail.ends_with(b"\r\n") {
                return Ok("\r\n");
            }
            if tail.ends_with(b"\n") {
                return Ok("\n");
            }
        }
        Ok(match entry.buffer.line_ending() {
            LineEnding::CrLf => "\r\n",
            LineEnding::Lf | LineEnding::Mixed => "\n",
        })
    }

    /// **Always moves backward** (step function, NOT snap-to-self): steps strictly backward
    /// from `byte` to the start of the previous UTF-8 codepoint (or enclosing codepoint if
    /// `byte` is mid-codepoint), treating `\r\n` as a single step.
    ///
    /// - Clamps `byte` to `byte_len`; returns `0` when already at `0`.
    /// - At an exact char boundary `b > 0`, returns the **preceding** char's start (ideal
    ///   for Left arrow / Backspace; never snaps to `b`).
    /// - On invalid UTF-8 / orphan continuation bytes in raw-byte files, steps back 1 byte
    ///   (never panics, never infinite-loops, O(1) across rope leaves and `Piece::Disk`/`Mem`
    ///   seams).
    pub fn prev_char_boundary(&self, id: BufferId, byte: usize) -> Result<usize, KernelError> {
        let entry = self.get_buffer(id)?;
        let pos = byte.min(entry.buffer.len());
        if pos == 0 {
            return Ok(0);
        }
        if pos >= 2 && entry.buffer.slice_bytes(pos - 2..pos) == b"\r\n" {
            return Ok(pos - 2);
        }
        Ok(entry.buffer.prev_char_boundary(pos))
    }

    /// **Always moves forward** (step function, NOT snap-to-self): steps strictly forward
    /// from `byte` to the end of the UTF-8 codepoint starting at (or enclosing) `byte`,
    /// treating `\r\n` as a single step.
    ///
    /// - Clamps `byte` to `byte_len`; returns `byte_len` when already at EOF.
    /// - At an exact char boundary `b < len`, returns the **following** char's end (ideal
    ///   for Right arrow / Delete; never snaps to `b`).
    /// - On invalid UTF-8 / orphan continuation bytes in raw-byte files, steps forward 1 byte
    ///   (never panics, never infinite-loops, O(1) across rope leaves and `Piece::Disk`/`Mem`
    ///   seams).
    pub fn next_char_boundary(&self, id: BufferId, byte: usize) -> Result<usize, KernelError> {
        let entry = self.get_buffer(id)?;
        let len = entry.buffer.len();
        let pos = byte.min(len);
        if pos >= len {
            return Ok(len);
        }
        if pos + 2 <= len && entry.buffer.slice_bytes(pos..pos + 2) == b"\r\n" {
            return Ok(pos + 2);
        }
        Ok(entry.buffer.next_char_boundary(pos))
    }

    pub(crate) fn get_buffer(&self, id: BufferId) -> Result<&BufferEntry, KernelError> {
        self.buffers
            .get(id.index(), id.generation())
            .ok_or(KernelError::InvalidHandle)
    }

    pub(crate) fn get_buffer_mut(&mut self, id: BufferId) -> Result<&mut BufferEntry, KernelError> {
        self.buffers
            .get_mut(id.index(), id.generation())
            .ok_or(KernelError::InvalidHandle)
    }

    fn check_rev(actual: BufferRev, expected: Option<BufferRev>) -> Result<(), KernelError> {
        if let Some(exp) = expected
            && exp != actual {
                return Err(KernelError::StaleRevision {
                    expected: exp,
                    actual,
                });
            }
        Ok(())
    }
}
