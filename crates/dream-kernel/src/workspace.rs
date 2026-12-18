//! Multi-workspace isolation, unforgeable `TrustToken` minting, cross-file
//! atomic `apply_workspace_edit` + `undo_workspace_group`, save/reload/conflict
//! resolution, crash recovery, and kernel-owned `apply_disk_change` policy.

use crate::handles::{BufferId, KernelError, WorkspaceId};
use crate::{EditOp, EditReceipt, Kernel};
use dream_buffer::DiskFingerprint;
#[cfg(not(target_arch = "wasm32"))]
use dream_buffer::EditBuffer;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

#[cfg(not(target_arch = "wasm32"))]
use dream_platform::{TrustAuthority, TrustToken};
#[cfg(not(target_arch = "wasm32"))]
use std::sync::OnceLock;

/// Internal async save plan prepared on the UI thread after passing all kernel
/// safety guards (parent-dir TOCTOU, symlink-retarget, external conflict, editability).
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)]
#[derive(Debug)]
pub enum AsyncSavePlan {
    InMemory {
        buffer_id: BufferId,
        saved_rev: dream_buffer::BufferRev,
        path: PathBuf,
        snapshot: crate::KernelSnapshot,
        expected_fp: Option<DiskFingerprint>,
        stat_unchanged_and_safe: bool,
        opened_canonical_parent: Option<(PathBuf, bool)>,
        opened_symlink_target: Option<PathBuf>,
    },
    Paged {
        buffer_id: BufferId,
        saved_rev: dream_buffer::BufferRev,
        path: PathBuf,
        paged_save: dream_buffer::PagedAsyncSave,
        opened_canonical_parent: Option<(PathBuf, bool)>,
        opened_symlink_target: Option<PathBuf>,
    },
}

#[cfg(not(target_arch = "wasm32"))]
static KERNEL_TRUST_AUTHORITY: OnceLock<Option<TrustAuthority>> = OnceLock::new();

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn init_trust_authority() {
    let _ = KERNEL_TRUST_AUTHORITY.get_or_init(TrustAuthority::take_once);
}

#[cfg(not(target_arch = "wasm32"))]
fn kernel_trust_authority() -> Result<&'static TrustAuthority, KernelError> {
    KERNEL_TRUST_AUTHORITY
        .get_or_init(TrustAuthority::take_once)
        .as_ref()
        .ok_or(KernelError::TrustAuthorityUnavailable)
}

pub(crate) struct WorkspaceEntry {
    pub(crate) root: PathBuf,
    /// `0` = untrusted; `>= 1` = active monotonic trust epoch (re-trusting never resurrects revoked tokens).
    pub(crate) trust_epoch: Arc<AtomicU64>,
    pub(crate) next_trust_epoch: u64,
    /// Separate monotonic epoch for explicitly-scoped command tokens (e.g. `--lsp`),
    /// bumped on `set_workspace_trusted(ws, false)` and zeroed on `close_workspace(ws)`
    /// so scoped tokens never grant blanket workspace trust yet still die on revocation.
    pub(crate) scoped_epoch: Arc<AtomicU64>,
}

/// Identifier for a cross-file atomic edit transaction group.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct WorkspaceEditGroupId(pub u64);

/// Receipt returned by [`Kernel::apply_workspace_edit`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceEditReceipt {
    pub group_id: WorkspaceEditGroupId,
    pub receipts: Vec<EditReceipt>,
}

const MAX_WORKSPACE_EDIT_GROUPS: usize = 1024;

pub(crate) struct WorkspaceEditGroup {
    pub(crate) id: WorkspaceEditGroupId,
    /// `(BufferId, state_id_after_group_edit)` for each buffer actually mutated by this group.
    pub(crate) entries: Vec<(BufferId, u64)>,
    pub(crate) undone: bool,
}

/// Outcome of applying an external on-disk file modification to a buffer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub enum ExternalChangeOutcome {
    /// On-disk bytes match the buffer's current fingerprint; no action taken.
    Unchanged,
    /// Buffer was clean and reloaded with the new disk bytes (history reset).
    Reloaded,
    /// Buffer was dirty; conflict flag set without clobbering unsaved edits.
    ConflictFlagged,
}

/// Kind of filesystem entry returned by [`Kernel::list_directory`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[non_exhaustive]
pub enum FsEntryKind {
    File,
    Directory,
    Symlink,
    Other,
}

/// Single directory entry returned by [`Kernel::list_directory`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FsEntry {
    pub name: String,
    pub path: PathBuf,
    pub kind: FsEntryKind,
    pub size: u64,
}

/// How the user chooses to resolve an external on-disk conflict.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub enum ConflictResolution {
    /// Keep the in-memory edits and clear the conflict flag (remains dirty).
    KeepInMemory,
    /// Discard in-memory edits and reload from disk.
    ReloadFromDisk,
}

impl Kernel {
    /// Opens a workspace rooted at `root` (untrusted / Restricted Mode by default).
    pub fn open_workspace(&mut self, root: PathBuf) -> WorkspaceId {
        let (idx, generation) = self.workspaces.insert(WorkspaceEntry {
            root,
            trust_epoch: Arc::new(AtomicU64::new(0)),
            next_trust_epoch: 1,
            scoped_epoch: Arc::new(AtomicU64::new(1)),
        });
        WorkspaceId::from_parts(idx, generation)
    }

    /// Closes a workspace handle, invalidating future uses of `ws` and permanently
    /// revoking any previously minted [`TrustToken`]s (both full and scoped) bound to it.
    pub fn close_workspace(&mut self, ws: WorkspaceId) -> Result<(), KernelError> {
        let entry = self
            .workspaces
            .remove(ws.index(), ws.generation())
            .ok_or(KernelError::InvalidHandle)?;
        entry.trust_epoch.store(0, Ordering::Release);
        entry.scoped_epoch.store(0, Ordering::Release);
        Ok(())
    }

    /// Returns the root path of `ws`.
    pub fn workspace_root(&self, ws: WorkspaceId) -> Result<&Path, KernelError> {
        let entry = self
            .workspaces
            .get(ws.index(), ws.generation())
            .ok_or(KernelError::InvalidHandle)?;
        Ok(&entry.root)
    }

    /// Returns whether `ws` has been explicitly marked trusted by the user.
    pub fn is_workspace_trusted(&self, ws: WorkspaceId) -> Result<bool, KernelError> {
        let entry = self
            .workspaces
            .get(ws.index(), ws.generation())
            .ok_or(KernelError::InvalidHandle)?;
        Ok(entry.trust_epoch.load(Ordering::Acquire) != 0)
    }

    /// Sets the trust state of `ws`.
    ///
    /// Revoking trust (`trusted = false`) resets the workspace epoch to `0`,
    /// permanently invalidating all previously minted [`TrustToken`]s. Re-trusting
    /// assigns a fresh monotonic epoch so revoked tokens are never resurrected.
    pub fn set_workspace_trusted(
        &mut self,
        ws: WorkspaceId,
        trusted: bool,
    ) -> Result<(), KernelError> {
        let entry = self
            .workspaces
            .get_mut(ws.index(), ws.generation())
            .ok_or(KernelError::InvalidHandle)?;
        if trusted {
            if entry.trust_epoch.load(Ordering::Acquire) == 0 {
                let epoch = entry.next_trust_epoch;
                entry.next_trust_epoch = entry.next_trust_epoch.saturating_add(1).max(1);
                entry.trust_epoch.store(epoch, Ordering::Release);
            }
        } else {
            entry.trust_epoch.store(0, Ordering::Release);
            // Also revoke any explicitly-scoped command tokens (e.g. --lsp) bound to this workspace.
            let prev = entry.scoped_epoch.load(Ordering::Acquire);
            if prev != 0 {
                entry
                    .scoped_epoch
                    .store(prev.wrapping_add(1).max(1), Ordering::Release);
            }
        }
        Ok(())
    }

    /// Mints an unforgeable, epoch-stamped revocable [`TrustToken`] bound to `ws`
    /// if and only if `ws` is explicitly trusted.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn mint_trust_token(&self, ws: WorkspaceId) -> Result<TrustToken, KernelError> {
        let entry = self
            .workspaces
            .get(ws.index(), ws.generation())
            .ok_or(KernelError::InvalidHandle)?;
        let epoch = entry.trust_epoch.load(Ordering::Acquire);
        if epoch == 0 {
            return Err(KernelError::UntrustedWorkspace);
        }
        Ok(kernel_trust_authority()?.mint(
            entry.root.clone(),
            Arc::clone(&entry.trust_epoch),
            epoch,
        ))
    }

    /// Mints a revocable [`TrustToken`] scoped strictly to a single user-specified
    /// `program` (e.g. `--lsp rust-analyzer`) **without** marking `ws` globally trusted.
    ///
    /// Revoking workspace trust (`set_workspace_trusted(ws, false)`) or closing `ws`
    /// still immediately revokes this token and kills any attached server.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn mint_explicit_command_token(
        &self,
        ws: WorkspaceId,
        program: impl Into<String>,
    ) -> Result<TrustToken, KernelError> {
        let entry = self
            .workspaces
            .get(ws.index(), ws.generation())
            .ok_or(KernelError::InvalidHandle)?;
        let epoch = entry.scoped_epoch.load(Ordering::Acquire);
        if epoch == 0 {
            return Err(KernelError::InvalidHandle);
        }
        Ok(kernel_trust_authority()?.mint_scoped(
            entry.root.clone(),
            Arc::clone(&entry.scoped_epoch),
            epoch,
            program.into(),
        ))
    }

    /// Applies an atomic cross-file edit across one or more buffers, recording a
    /// single [`WorkspaceEditGroupId`] so [`Self::undo_workspace_group`] can revert
    /// every affected buffer together.
    ///
    /// - Validates every `BufferId` before mutating any buffer.
    /// - On mid-batch failure, rolls back ONLY buffers actually mutated by this batch
    ///   without eating prior user edits or arming the redo stack.
    pub fn apply_workspace_edit(
        &mut self,
        edits: Vec<(BufferId, EditOp)>,
    ) -> Result<WorkspaceEditReceipt, KernelError> {
        for &(id, _) in &edits {
            let _ = self.get_buffer(id)?;
        }

        let mut receipts = Vec::with_capacity(edits.len());
        let mut applied: Vec<(BufferId, u64)> = Vec::with_capacity(edits.len());

        // Snapshot pre-batch decorations for every touched buffer so rollback restores
        // overlapping or swallowed decorations with 100% fidelity.
        #[cfg(feature = "extensibility")]
        let mut saved_decorations: std::collections::HashMap<
            BufferId,
            Option<std::collections::HashMap<crate::handles::ComponentId, Vec<crate::DecorationItem>>>,
        > = std::collections::HashMap::new();
        #[cfg(feature = "extensibility")]
        for &(id, _) in &edits {
            saved_decorations
                .entry(id)
                .or_insert_with(|| self.decorations.snapshot_buffer(id));
        }

        for (id, op) in edits {
            let state_before = self.get_buffer(id)?.buffer.current_state_id();
            match self.apply_edit(id, op) {
                Ok(receipt) => {
                    let state_after = self.get_buffer(id)?.buffer.current_state_id();
                    if state_after != state_before {
                        applied.push((id, state_after));
                    }
                    receipts.push(receipt);
                }
                Err(err) => {
                    // Roll back only actually-mutated buffers in reverse without arming redo
                    // and restore pre-batch decorations verbatim.
                    for (prev_id, _) in applied.into_iter().rev() {
                        if let Ok(entry) = self.get_buffer_mut(prev_id) {
                            let _ = entry.buffer.rollback_last_transaction_with_edit();
                            entry.invalidate_snapshot_cache();
                        }
                    }
                    #[cfg(feature = "extensibility")]
                    for (buf_id, snap) in saved_decorations {
                        self.decorations.restore_buffer(buf_id, snap);
                    }
                    return Err(err);
                }
            }
        }

        let group_id = WorkspaceEditGroupId(self.next_group_id);
        self.next_group_id += 1;
        if self.workspace_edit_groups.len() >= MAX_WORKSPACE_EDIT_GROUPS {
            self.workspace_edit_groups.remove(0);
        }
        self.workspace_edit_groups.push(WorkspaceEditGroup {
            id: group_id,
            entries: applied,
            undone: false,
        });

        Ok(WorkspaceEditReceipt { group_id, receipts })
    }

    /// Reverts all edits belonging to `group_id` in reverse order.
    ///
    /// Pre-validates that every affected buffer is still open and has no intervening
    /// user edits before mutating any buffer or consuming `group_id`.
    pub fn undo_workspace_group(&mut self, group_id: WorkspaceEditGroupId) -> Result<(), KernelError> {
        let group_idx = self
            .workspace_edit_groups
            .iter()
            .position(|g| g.id == group_id && !g.undone)
            .ok_or(KernelError::InvalidGroup)?;

        let entries = self.workspace_edit_groups[group_idx].entries.clone();

        // Pre-validate every buffer is still open and at the exact expected state
        // (accounting for multiple edits to the same buffer within the same group by
        // checking only the last recorded state per distinct BufferId).
        let mut last_state_per_buf: std::collections::HashMap<BufferId, u64> =
            std::collections::HashMap::new();
        for &(id, state_after) in &entries {
            last_state_per_buf.insert(id, state_after);
        }
        for (&id, &expected_state) in &last_state_per_buf {
            let entry = self.get_buffer(id)?;
            if entry.buffer.current_state_id() != expected_state {
                return Err(KernelError::InvalidGroup);
            }
        }

        self.workspace_edit_groups[group_idx].undone = true;
        for (id, _) in entries.into_iter().rev() {
            let _ = self.undo(id)?;
        }
        Ok(())
    }

    /// Saves `id` to its assigned disk path using atomic write.
    ///
    /// Refuses with [`KernelError::DiskConflict`] if an unresolved external disk
    /// conflict is flagged on `id` or if the file on disk diverged since it was
    /// last loaded/saved (closing the polling window).
    #[cfg(not(target_arch = "wasm32"))]
    pub fn save_buffer(&mut self, id: BufferId) -> Result<(), KernelError> {
        let (path, conflict, expected_fp, prev_meta, opened_parent, opened_symlink_target) = {
            let entry = self.get_buffer(id)?;
            (
                entry.path.clone(),
                entry.has_disk_conflict,
                entry.buffer.disk_fingerprint(),
                entry.last_disk_meta,
                entry.opened_canonical_parent.clone(),
                entry.symlink_target.clone(),
            )
        };
        if conflict {
            return Err(KernelError::DiskConflict);
        }
        let path = path.ok_or(KernelError::NoPathAssigned)?;

        // Kernel-level parent-directory TOCTOU guard: refuse save if the buffer's parent
        // directory changed canonical target or newly became a symlink after open/save
        // (while preserving pre-existing legitimate symlinked project dirs like ~/projects).
        if let Some((expected_parent, was_symlink_at_open)) = opened_parent {
            let parent = match path.parent() {
                Some(p) if !p.as_os_str().is_empty() => p,
                _ => Path::new("."),
            };
            let parent_is_symlink = std::fs::symlink_metadata(parent)
                .map(|m| m.file_type().is_symlink())
                .unwrap_or(false);
            let cur_canon = std::fs::canonicalize(parent).ok();
            let newly_symlinked = !was_symlink_at_open && parent_is_symlink;
            if newly_symlinked || cur_canon.as_deref() != Some(expected_parent.as_path()) {
                return Err(KernelError::Io(
                    "refused save: parent directory changed or became a symlink".to_owned(),
                ));
            }
        }

        // Catch external mid-session symlink retarget (even if the new target happens to
        // have identical bytes) before writing: flag DiskConflict instead of silently
        // writing to a retargeted destination.
        let cur_symlink_target = crate::resolve_symlink_target_if_differs(&path);
        if cur_symlink_target != opened_symlink_target {
            if let Ok(entry) = self.get_buffer_mut(id) {
                entry.has_disk_conflict = true;
            }
            return Err(KernelError::DiskConflict);
        }

        // Skip redundant full-file pre-save hashing ONLY when stat() (len, mtime, ctime)
        // ALL match AND Unix `ctime` is present (unrestorable via `utimens`) AND mtime is
        // settled (>= 2s old). On non-Unix (no ctime) or unsettled mtime, always stream-hash.
        let cur_meta = crate::read_disk_meta(&path);
        let stat_unchanged_and_safe =
            if let (Some(cur), Some(prev)) = (cur_meta, prev_meta) {
                if cur == prev && cur.ctime.is_some() {
                    cur.mtime
                        .and_then(|t| std::time::SystemTime::now().duration_since(t).ok())
                        .is_some_and(|age| age >= std::time::Duration::from_secs(2))
                } else {
                    false
                }
            } else {
                false
            };

        if !stat_unchanged_and_safe
            && let (Some(expected), Ok(on_disk_fp)) =
                (expected_fp, DiskFingerprint::from_path(&path))
            && on_disk_fp != expected
        {
            if let Ok(entry) = self.get_buffer_mut(id) {
                entry.has_disk_conflict = true;
            }
            return Err(KernelError::DiskConflict);
        }

        self.save_buffer_as_inner(id, path)
    }

    /// Saves `id` to `path` using atomic write, updates its assigned path, and
    /// flags any sibling open buffers pointing to the same canonical path or
    /// hardlink inode (`(dev, ino)` on Unix) with `has_disk_conflict`.
    ///
    /// When `path` matches the buffer's currently assigned path, routes through
    /// [`Self::save_buffer`] so parent-directory swap, symlink-retarget, and
    /// external disk-conflict guards are never bypassed (Emacs `write-file` rule).
    #[cfg(not(target_arch = "wasm32"))]
    pub fn save_buffer_as(&mut self, id: BufferId, path: PathBuf) -> Result<(), KernelError> {
        let same_path = {
            let entry = self.get_buffer(id)?;
            entry.path.as_deref().is_some_and(|assigned| {
                paths_refer_to_same_entry(assigned, entry.symlink_target.as_deref(), &path)
            })
        };
        if same_path {
            return self.save_buffer(id);
        }
        // Refuse Save As onto an existing symlink so callers (GUI/SDK/TUI) never silently
        // overwrite an unintended symlink target when saving to a new path.
        if std::fs::symlink_metadata(&path)
            .map(|m| m.file_type().is_symlink())
            .unwrap_or(false)
        {
            return Err(KernelError::Io(
                "refused Save As: target path is a symlink".to_owned(),
            ));
        }
        self.save_buffer_as_inner(id, path)
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn save_buffer_as_inner(&mut self, id: BufferId, path: PathBuf) -> Result<(), KernelError> {
        #[cfg(unix)]
        let old_target_file_id = crate::read_disk_file_id(&path);

        {
            let entry = self.get_buffer_mut(id)?;
            let is_save_as_new_path = entry.path.as_deref() != Some(path.as_path());
            entry
                .buffer
                .save_to_path_with_opts(&path, is_save_as_new_path)?;
            entry.last_disk_meta = crate::read_disk_meta(&path);
            entry.opened_canonical_parent = crate::canonical_parent_of(&path);
            entry.symlink_target = crate::resolve_symlink_target_if_differs(&path);
            #[cfg(unix)]
            {
                entry.file_id = crate::read_disk_file_id(&path);
            }
            entry.path = Some(path.clone());
            entry.has_disk_conflict = false;
        }

        // Notify sibling open buffers sharing the same canonical path or hardlink inode
        let canon_saved = std::fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
        #[cfg(unix)]
        let new_target_file_id = crate::read_disk_file_id(&path);

        for ((idx, generation), other) in self.buffers.iter_mut() {
            let other_id = BufferId::from_parts(idx, generation);
            if other_id == id {
                continue;
            }
            let path_matches = other.path.as_ref().is_some_and(|other_path| {
                let canon_other =
                    std::fs::canonicalize(other_path).unwrap_or_else(|_| other_path.clone());
                canon_other == canon_saved
            });
            #[cfg(unix)]
            let inode_matches = other.file_id.is_some()
                && (other.file_id == old_target_file_id || other.file_id == new_target_file_id);
            #[cfg(not(unix))]
            let inode_matches = false;

            if path_matches || inode_matches {
                other.has_disk_conflict = true;
            }
        }
        Ok(())
    }

    /// Internal async bridge: validates all kernel save guards on the UI thread and
    /// captures either an O(1) CoW `KernelSnapshot` (`<= 64 MiB`) or a zero-copy
    /// `PagedAsyncSave` (`> 64 MiB`) for off-thread atomic streaming.
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)]
    pub fn prepare_async_save(&mut self, id: BufferId) -> Result<AsyncSavePlan, KernelError> {
        let (
            path,
            conflict,
            expected_fp,
            prev_meta,
            opened_parent,
            opened_symlink_target,
            is_file_backed,
            editability,
            saved_rev,
        ) = {
            let entry = self.get_buffer(id)?;
            (
                entry.path.clone(),
                entry.has_disk_conflict,
                entry.buffer.disk_fingerprint(),
                entry.last_disk_meta,
                entry.opened_canonical_parent.clone(),
                entry.symlink_target.clone(),
                entry.buffer.is_file_backed(),
                entry.buffer.editability(),
                entry.buffer.rev(),
            )
        };
        if conflict {
            return Err(KernelError::DiskConflict);
        }
        let path = path.ok_or(KernelError::NoPathAssigned)?;
        if is_file_backed && editability != dream_buffer::Editability::EditableText {
            return Err(KernelError::NotEditableText);
        }

        // 1. Kernel-level parent-directory TOCTOU guard (exact match with save_buffer)
        if let Some((expected_parent, was_symlink_at_open)) = &opened_parent {
            let parent = match path.parent() {
                Some(p) if !p.as_os_str().is_empty() => p,
                _ => Path::new("."),
            };
            let parent_is_symlink = std::fs::symlink_metadata(parent)
                .map(|m| m.file_type().is_symlink())
                .unwrap_or(false);
            let cur_canon = std::fs::canonicalize(parent).ok();
            let newly_symlinked = !*was_symlink_at_open && parent_is_symlink;
            if newly_symlinked || cur_canon.as_deref() != Some(expected_parent.as_path()) {
                return Err(KernelError::Io(
                    "refused save: parent directory changed or became a symlink".to_owned(),
                ));
            }
        }

        // 2. External mid-session symlink retarget guard
        let cur_symlink_target = crate::resolve_symlink_target_if_differs(&path);
        if cur_symlink_target != opened_symlink_target {
            if let Ok(entry) = self.get_buffer_mut(id) {
                entry.has_disk_conflict = true;
            }
            return Err(KernelError::DiskConflict);
        }

        let cur_meta = crate::read_disk_meta(&path);

        if is_file_backed {
            // Catch external file replacement/modification on path before streaming
            if let (Some(cur), Some(prev)) = (cur_meta, prev_meta)
                && cur != prev
            {
                if let Ok(entry) = self.get_buffer_mut(id) {
                    entry.has_disk_conflict = true;
                }
                return Err(KernelError::DiskConflict);
            }
            let paged_save = {
                let entry = self.get_buffer(id)?;
                match entry.buffer.capture_paged_async_save(false) {
                    Some(Ok(save)) => save,
                    Some(Err(dream_buffer::PagedSaveError::Conflict)) => {
                        if let Ok(e) = self.get_buffer_mut(id) {
                            e.has_disk_conflict = true;
                        }
                        return Err(KernelError::DiskConflict);
                    }
                    Some(Err(dream_buffer::PagedSaveError::Io(e))) => {
                        return Err(KernelError::Io(e.to_string()));
                    }
                    Some(Err(dream_buffer::PagedSaveError::Cancelled)) => {
                        return Err(KernelError::Io("paged save capture cancelled".to_owned()));
                    }
                    None => return Err(KernelError::NotEditableText),
                }
            };
            return Ok(AsyncSavePlan::Paged {
                buffer_id: id,
                saved_rev,
                path,
                paged_save,
                opened_canonical_parent: opened_parent,
                opened_symlink_target,
            });
        }

        let stat_unchanged_and_safe =
            if let (Some(cur), Some(prev)) = (cur_meta, prev_meta) {
                if cur == prev && cur.ctime.is_some() {
                    cur.mtime
                        .and_then(|t| std::time::SystemTime::now().duration_since(t).ok())
                        .is_some_and(|age| age >= std::time::Duration::from_secs(2))
                } else {
                    false
                }
            } else {
                false
            };

        let snapshot = self.snapshot_buffer(id)?;
        Ok(AsyncSavePlan::InMemory {
            buffer_id: id,
            saved_rev,
            path,
            snapshot,
            expected_fp,
            stat_unchanged_and_safe,
            opened_canonical_parent: opened_parent,
            opened_symlink_target,
        })
    }

    /// Internal async bridge: prepares a self-contained recovery journal/snapshot flush
    /// payload on the UI thread for off-thread execution on `dream-sdk`'s durable lane.
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)]
    pub fn prepare_async_journal_flush(
        &mut self,
        id: BufferId,
        recovery_dir: PathBuf,
        doc_id: String,
    ) -> Result<dream_buffer::recovery::AsyncJournalPayload, KernelError> {
        let entry = self.get_buffer_mut(id)?;
        let path = entry.path.clone();
        let payload = dream_buffer::recovery::prepare_async_journal_flush(
            recovery_dir,
            doc_id,
            path,
            &mut entry.buffer,
        )?;
        Ok(payload)
    }

    /// Commits post-save metadata on the UI thread after an off-thread atomic snapshot
    /// or paged save (`dream-sdk::async_api`) completes.
    ///
    /// Returns `Ok(true)` if the buffer remained at `saved_rev` and was marked clean, or
    /// `Ok(false)` if newer user edits arrived while the background save was streaming
    /// (preserving dirty state and newer edits without loss).
    #[cfg(not(target_arch = "wasm32"))]
    pub fn commit_async_save(
        &mut self,
        id: BufferId,
        saved_rev: dream_buffer::BufferRev,
        saved_path: PathBuf,
        saved_fp: DiskFingerprint,
    ) -> Result<bool, KernelError> {
        #[cfg(unix)]
        let old_target_file_id = self.get_buffer(id).ok().and_then(|e| e.file_id);

        let resolved_target = if std::fs::symlink_metadata(&saved_path)
            .map(|m| m.file_type().is_symlink())
            .unwrap_or(false)
        {
            std::fs::canonicalize(&saved_path).unwrap_or_else(|_| saved_path.clone())
        } else {
            saved_path.clone()
        };

        let exact_rev = {
            let entry = self.get_buffer_mut(id)?;
            let exact = entry.buffer.rev() == saved_rev;
            if entry.buffer.is_file_backed() {
                entry.buffer.commit_paged_async_save(
                    &resolved_target,
                    saved_fp.len,
                    saved_fp,
                    exact,
                )?;
            } else {
                entry.buffer.mark_saved_with_fingerprint(saved_fp, exact);
            }
            entry.last_disk_meta = crate::read_disk_meta(&saved_path);
            entry.opened_canonical_parent = crate::canonical_parent_of(&saved_path);
            entry.symlink_target = crate::resolve_symlink_target_if_differs(&saved_path);
            #[cfg(unix)]
            {
                entry.file_id = crate::read_disk_file_id(&saved_path);
            }
            entry.path = Some(saved_path.clone());
            entry.has_disk_conflict = false;
            exact
        };

        // Notify sibling open buffers sharing the same canonical path or hardlink inode
        let canon_saved = std::fs::canonicalize(&saved_path).unwrap_or_else(|_| saved_path.clone());
        #[cfg(unix)]
        let new_target_file_id = crate::read_disk_file_id(&saved_path);

        for ((idx, generation), other) in self.buffers.iter_mut() {
            let other_id = BufferId::from_parts(idx, generation);
            if other_id == id {
                continue;
            }
            let path_matches = other.path.as_ref().is_some_and(|other_path| {
                let canon_other =
                    std::fs::canonicalize(other_path).unwrap_or_else(|_| other_path.clone());
                canon_other == canon_saved
            });
            #[cfg(unix)]
            let inode_matches = other.file_id.is_some()
                && (other.file_id == old_target_file_id || other.file_id == new_target_file_id);
            #[cfg(not(unix))]
            let inode_matches = false;

            if path_matches || inode_matches {
                other.has_disk_conflict = true;
            }
        }

        Ok(exact_rev)
    }

    /// Returns any other currently open buffers aliased to the same file on disk
    /// (same canonical path or, on Unix, same `(dev, ino)` hardlink inode).
    ///
    /// Hosts can call this right after `open_buffer` to warn users early about
    /// aliased/hardlinked buffers before edits diverge.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn open_aliases(&self, id: BufferId) -> Result<Vec<BufferId>, KernelError> {
        let target = self.get_buffer(id)?;
        let Some(ref target_path) = target.path else {
            return Ok(Vec::new());
        };
        let canon_target = std::fs::canonicalize(target_path).unwrap_or_else(|_| target_path.clone());
        #[cfg(unix)]
        let target_file_id = target.file_id.or_else(|| crate::read_disk_file_id(target_path));

        let mut aliases = Vec::new();
        for ((idx, generation), other) in self.buffers.iter() {
            let other_id = BufferId::from_parts(idx, generation);
            if other_id == id {
                continue;
            }
            let path_matches = other.path.as_ref().is_some_and(|other_path| {
                let canon_other =
                    std::fs::canonicalize(other_path).unwrap_or_else(|_| other_path.clone());
                canon_other == canon_target
            });
            #[cfg(unix)]
            let inode_matches =
                target_file_id.is_some() && other.file_id.is_some() && other.file_id == target_file_id;
            #[cfg(not(unix))]
            let inode_matches = false;

            if path_matches || inode_matches {
                aliases.push(other_id);
            }
        }
        Ok(aliases)
    }

    /// Updates an open buffer's assigned path/name (e.g. after Explorer rename or delete).
    ///
    /// Passing `None` detaches the buffer from its deleted path and marks it dirty so
    /// saving does not silently resurrect a deleted file.
    pub fn update_buffer_path(
        &mut self,
        id: BufferId,
        new_path: Option<PathBuf>,
    ) -> Result<(), KernelError> {
        let entry = self.get_buffer_mut(id)?;
        match new_path {
            Some(path) => {
                if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
                    entry.name = name.to_owned();
                }
                #[cfg(not(target_arch = "wasm32"))]
                {
                    entry.last_disk_meta = crate::read_disk_meta(&path);
                    entry.opened_canonical_parent = crate::canonical_parent_of(&path);
                    entry.symlink_target = crate::resolve_symlink_target_if_differs(&path);
                }
                #[cfg(unix)]
                {
                    entry.file_id = crate::read_disk_file_id(&path);
                }
                entry.path = Some(path);
            }
            None => {
                entry.path = None;
                #[cfg(not(target_arch = "wasm32"))]
                {
                    entry.last_disk_meta = None;
                    entry.opened_canonical_parent = None;
                    entry.symlink_target = None;
                }
                #[cfg(unix)]
                {
                    entry.file_id = None;
                }
                entry.buffer.force_dirty();
            }
        }
        Ok(())
    }

    /// Reloads `id` from its assigned disk path, resetting undo history, clearing
    /// stale decorations and conflicts, and refreshing disk metadata/inode identity.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn reload_buffer(&mut self, id: BufferId) -> Result<(), KernelError> {
        let path = self
            .get_buffer(id)?
            .path
            .clone()
            .ok_or(KernelError::NoPathAssigned)?;
        let fresh = EditBuffer::load_path(&path)?;
        let meta = crate::read_disk_meta(&path);
        let sym_target = crate::resolve_symlink_target_if_differs(&path);
        #[cfg(unix)]
        let file_id = crate::read_disk_file_id(&path);
        {
            let entry = self.get_buffer_mut(id)?;
            entry.buffer = fresh;
            entry.last_disk_meta = meta;
            entry.symlink_target = sym_target;
            #[cfg(unix)]
            {
                entry.file_id = file_id;
            }
            entry.has_disk_conflict = false;
            entry.invalidate_snapshot_cache();
        }
        #[cfg(feature = "extensibility")]
        self.decorations.clear_buffer(id);
        Ok(())
    }

    /// Resolves a flagged external disk conflict on `id`.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn resolve_conflict(
        &mut self,
        id: BufferId,
        resolution: ConflictResolution,
    ) -> Result<(), KernelError> {
        match resolution {
            ConflictResolution::KeepInMemory => {
                let (path, is_file_backed) = {
                    let entry = self.get_buffer(id)?;
                    (entry.path.clone(), entry.buffer.is_file_backed())
                };
                let new_fp = if is_file_backed {
                    None
                } else {
                    path.as_deref()
                        .and_then(|p| DiskFingerprint::from_path(p).ok())
                };
                let new_meta = path.as_deref().and_then(crate::read_disk_meta);
                let new_sym = path
                    .as_deref()
                    .and_then(crate::resolve_symlink_target_if_differs);
                let entry = self.get_buffer_mut(id)?;
                if is_file_backed {
                    entry.buffer.refresh_paged_stat();
                } else if new_fp.is_some() {
                    entry.buffer.set_disk_fingerprint(new_fp);
                }
                if new_meta.is_some() {
                    entry.last_disk_meta = new_meta;
                }
                entry.symlink_target = new_sym;
                entry.has_disk_conflict = false;
                Ok(())
            }
            ConflictResolution::ReloadFromDisk => self.reload_buffer(id),
        }
    }

    /// Kernel-owned policy for external disk changes (invoked by file watchers or `KernelInbox`):
    ///
    /// - Compares `DiskFingerprint` (SHA-256 + length): identical bytes return `Unchanged`.
    /// - Clean buffer: reloads in-place, resets undo history, and returns `Reloaded`.
    /// - Dirty buffer: preserves in-memory edits, sets `has_disk_conflict = true`, and returns `ConflictFlagged`.
    pub fn apply_disk_change(
        &mut self,
        id: BufferId,
        new_bytes: &[u8],
    ) -> Result<ExternalChangeOutcome, KernelError> {
        let new_fp = DiskFingerprint::from_bytes(new_bytes);
        let outcome = {
            let entry = self.get_buffer_mut(id)?;
            let current_fp = entry
                .buffer
                .disk_fingerprint()
                .unwrap_or_else(|| DiskFingerprint::from_bytes(&entry.buffer.raw_bytes()));
            if current_fp == new_fp {
                entry.has_disk_conflict = false;
                ExternalChangeOutcome::Unchanged
            } else if entry.buffer.is_dirty() {
                entry.has_disk_conflict = true;
                ExternalChangeOutcome::ConflictFlagged
            } else {
                entry.buffer.reload_from_bytes_preserving_rev(new_bytes);
                entry.has_disk_conflict = false;
                entry.invalidate_snapshot_cache();
                ExternalChangeOutcome::Reloaded
            }
        };

        #[cfg(feature = "extensibility")]
        if outcome == ExternalChangeOutcome::Reloaded {
            self.decorations.clear_buffer(id);
        }

        #[cfg(feature = "extensibility")]
        if outcome != ExternalChangeOutcome::Unchanged {
            self.events.push(crate::KernelEvent::DiskChanged {
                buffer_id: id,
                outcome,
            });
        }

        Ok(outcome)
    }

    /// Reads the buffer's assigned disk path (if any) and applies the kernel's
    /// external disk-change policy (`Unchanged` / `Reloaded` / `ConflictFlagged`).
    ///
    /// Fast-paths via `stat()` (`len` + `mtime`) so unchanged large files incur
    /// zero disk reads and zero hashing while idle.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn check_disk_change(&mut self, id: BufferId) -> Result<ExternalChangeOutcome, KernelError> {
        let (path, prev_meta, is_file_backed) = {
            let entry = self.get_buffer(id)?;
            let path = entry.path.clone().ok_or(KernelError::NoPathAssigned)?;
            (path, entry.last_disk_meta, entry.buffer.is_file_backed())
        };
        let cur_meta = crate::read_disk_meta(&path);

        // Disk-backed `>64 MiB` paged buffers MUST NEVER call `std::fs::read` (which would
        // bypass OOM protection and load hundreds of MiB into RAM). Instead, compare stat()
        // `(len, mtime, ctime)`: if dirty, flag `ConflictFlagged` (preserving Piece-Table
        // edits); if clean, reopen a fresh `PagedFile` in O(1) time (~1 ms, 4 MiB LRU).
        if is_file_backed {
            if cur_meta.is_some() && cur_meta == prev_meta {
                return Ok(ExternalChangeOutcome::Unchanged);
            }
            let outcome = {
                let entry = self.get_buffer_mut(id)?;
                if entry.buffer.is_dirty() {
                    entry.has_disk_conflict = true;
                    ExternalChangeOutcome::ConflictFlagged
                } else {
                    entry.buffer.reload_paged_file(&path)?;
                    entry.last_disk_meta = cur_meta;
                    #[cfg(unix)]
                    {
                        entry.file_id = crate::read_disk_file_id(&path);
                    }
                    entry.has_disk_conflict = false;
                    entry.invalidate_snapshot_cache();
                    ExternalChangeOutcome::Reloaded
                }
            };
            #[cfg(feature = "extensibility")]
            {
                if outcome == ExternalChangeOutcome::Reloaded {
                    self.decorations.clear_buffer(id);
                }
                self.events.push(crate::KernelEvent::DiskChanged {
                    buffer_id: id,
                    outcome,
                });
            }
            return Ok(outcome);
        }

        if let (Some(cur), Some(prev)) = (cur_meta, prev_meta)
            && cur == prev && cur.ctime.is_some() {
                let is_settled = cur
                    .mtime
                    .and_then(|t| std::time::SystemTime::now().duration_since(t).ok())
                    .is_some_and(|age| age >= std::time::Duration::from_secs(2));
                if is_settled {
                    return Ok(ExternalChangeOutcome::Unchanged);
                }
            }
        let new_bytes = std::fs::read(&path)?;
        if let Ok(entry) = self.get_buffer_mut(id) {
            entry.last_disk_meta = cur_meta;
        }
        self.apply_disk_change(id, &new_bytes)
    }

    /// Atomically writes a full checksummed crash-recovery snapshot for `id` in `recovery_dir`.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn write_recovery_snapshot(
        &self,
        id: BufferId,
        recovery_dir: &Path,
        doc_id: &str,
    ) -> Result<PathBuf, KernelError> {
        let entry = self.get_buffer(id)?;
        let snap = dream_buffer::recovery::write_snapshot(
            recovery_dir,
            doc_id,
            entry.path.as_deref(),
            &entry.buffer,
        )?;
        Ok(snap)
    }

    /// Appends only unflushed byte deltas for `id` to an incremental checksummed
    /// crash-recovery journal (`DRMJRN01`), falling back to a full snapshot for
    /// untitled buffers.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn flush_recovery_journal(
        &mut self,
        id: BufferId,
        recovery_dir: &Path,
        doc_id: &str,
    ) -> Result<PathBuf, KernelError> {
        let entry = self.get_buffer_mut(id)?;
        let path = entry.path.clone();
        let snap = dream_buffer::recovery::flush_incremental_journal(
            recovery_dir,
            doc_id,
            path.as_deref(),
            &mut entry.buffer,
        )?;
        Ok(snap)
    }

    /// Removes a crash-recovery snapshot once saved or discarded.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn clear_recovery_snapshot(&self, snapshot_path: &Path) -> Result<(), KernelError> {
        dream_buffer::recovery::clear_snapshot(snapshot_path)?;
        Ok(())
    }

    /// Lists entries in `dir`, sorted with directories first and then case-insensitively by name.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn list_directory(&self, dir: &Path) -> Result<Vec<FsEntry>, KernelError> {
        let mut entries = Vec::new();
        for item in std::fs::read_dir(dir)? {
            let item = item?;
            let path = item.path();
            let name = item.file_name().to_string_lossy().into_owned();
            let meta = std::fs::symlink_metadata(&path).ok();
            let (kind, size) = match meta {
                Some(m) => {
                    let ft = m.file_type();
                    let kind = if ft.is_dir() {
                        FsEntryKind::Directory
                    } else if ft.is_file() {
                        FsEntryKind::File
                    } else if ft.is_symlink() {
                        // Never disguise symlink-to-directory as a real directory (Emacs dired rule)
                        FsEntryKind::Symlink
                    } else {
                        FsEntryKind::Other
                    };
                    (kind, m.len())
                }
                None => (FsEntryKind::Other, 0),
            };
            entries.push(FsEntry {
                name,
                path,
                kind,
                size,
            });
        }
        entries.sort_by(|a, b| {
            let a_dir = a.kind == FsEntryKind::Directory;
            let b_dir = b.kind == FsEntryKind::Directory;
            b_dir
                .cmp(&a_dir)
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
                .then_with(|| a.name.cmp(&b.name))
        });
        Ok(entries)
    }

    /// Creates a new empty file at `path`, failing if it already exists.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn create_file(&self, path: &Path) -> Result<(), KernelError> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)?;
        Ok(())
    }

    /// Creates a directory (and any missing parent directories) at `path`.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn create_dir(&self, path: &Path) -> Result<(), KernelError> {
        std::fs::create_dir_all(path)?;
        Ok(())
    }

    /// Renames a file or directory from `from` to `to`, refusing to silently
    /// overwrite an existing destination (`KernelError::PathExists`).
    #[cfg(not(target_arch = "wasm32"))]
    pub fn rename_path(&self, from: &Path, to: &Path) -> Result<(), KernelError> {
        if to.exists() {
            return Err(KernelError::PathExists);
        }
        std::fs::rename(from, to)?;
        Ok(())
    }

    /// Renames `from` to `to`, explicitly allowing overwrite of an existing destination.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn rename_path_overwrite(&self, from: &Path, to: &Path) -> Result<(), KernelError> {
        std::fs::rename(from, to)?;
        Ok(())
    }

    /// Deletes a file or directory at `path`.
    ///
    /// **Trusted-host-only API:** intended for explicit user-confirmed Explorer actions
    /// initiated by the host application, not untrusted plugin code.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn delete_path(&self, path: &Path) -> Result<(), KernelError> {
        let meta = std::fs::symlink_metadata(path)?;
        if meta.file_type().is_dir() {
            std::fs::remove_dir_all(path)?;
        } else {
            std::fs::remove_file(path)?;
        }
        Ok(())
    }

    /// Scans `recovery_dir` for checksum-verified crash-recovery snapshots.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn scan_recoveries(
        &self,
        recovery_dir: &Path,
    ) -> Result<Vec<dream_buffer::recovery::PendingRecovery>, KernelError> {
        Ok(dream_buffer::recovery::scan_pending_recoveries(recovery_dir)?)
    }

    /// Restores a pending recovery snapshot into a new open buffer marked dirty
    /// so the host knows it contains unsaved edits relative to disk.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn restore_recovery(
        &mut self,
        recovery: &dream_buffer::recovery::PendingRecovery,
    ) -> Result<BufferId, KernelError> {
        if let (Some(deltas), Some(path)) = (&recovery.replayed_deltas, &recovery.original_path) {
            let id = self.open_buffer(crate::BufferSource::FilePath(path.clone()))?;
            self.allow_large_file_editing(id)?;
            for (start, end, bytes) in deltas {
                self.apply_edit(
                    id,
                    EditOp::ReplaceBytes {
                        range: *start..*end,
                        bytes: bytes.clone(),
                    },
                )?;
            }
            if let Ok(entry) = self.get_buffer_mut(id) {
                entry.buffer.force_dirty();
            }
            return Ok(id);
        }
        let source = match &recovery.original_path {
            Some(path) => crate::BufferSource::from_bytes_with_path(
                recovery.doc_id.clone(),
                path.clone(),
                &recovery.bytes,
            ),
            None => crate::BufferSource::from_bytes(recovery.doc_id.clone(), &recovery.bytes),
        };
        let id = self.open_buffer(source)?;
        if let Ok(entry) = self.get_buffer_mut(id) {
            entry.buffer.force_dirty();
        }
        Ok(id)
    }
}

/// Normalizes a file path to `(canonical_parent, file_name)` without dereferencing
/// the final path component itself, so `dir/sub/../link.txt`, `dir/./link.txt`, and
/// relative `link.txt` all normalize identically while preserving symlink identity.
#[cfg(not(target_arch = "wasm32"))]
fn normalize_entry_path(path: &Path) -> Option<(PathBuf, std::ffi::OsString)> {
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir().ok()?.join(path)
    };
    // Lexically collapse `.` and `..` so `dir/sub/../link.txt` resolves `dir` as parent
    // even before canonicalizing the parent directory.
    let mut normalized = PathBuf::new();
    for comp in abs.components() {
        match comp {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                normalized.pop();
            }
            other => normalized.push(other.as_os_str()),
        }
    }
    let file_name = normalized.file_name()?.to_os_string();
    let parent = normalized
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let canon_parent = std::fs::canonicalize(parent).unwrap_or_else(|_| parent.to_path_buf());
    Some((canon_parent, file_name))
}

/// Returns `true` if `candidate` refers to the same directory entry as `assigned`
/// (handling relative paths, `..` traversal, and symlink aliases like `alias -> link`).
#[cfg(not(target_arch = "wasm32"))]
fn paths_refer_to_same_entry(
    assigned: &Path,
    assigned_symlink_target: Option<&Path>,
    candidate: &Path,
) -> bool {
    if assigned == candidate {
        return true;
    }
    if let (Some(a), Some(c)) = (
        normalize_entry_path(assigned),
        normalize_entry_path(candidate),
    ) && a == c
    {
        return true;
    }
    // Catch symlink aliases (`alias -> link`) resolving to the same target as `assigned`
    let candidate_is_symlink = std::fs::symlink_metadata(candidate)
        .map(|m| m.file_type().is_symlink())
        .unwrap_or(false);
    if candidate_is_symlink
        && let Ok(cand_canon) = std::fs::canonicalize(candidate)
    {
        if assigned_symlink_target == Some(cand_canon.as_path()) {
            return true;
        }
        if let Ok(assigned_canon) = std::fs::canonicalize(assigned)
            && cand_canon == assigned_canon
        {
            return true;
        }
    }
    false
}
