//! Multi-workspace isolation, unforgeable `TrustToken` minting, cross-file
//! atomic `apply_workspace_edit` + `undo_workspace_group`, save/reload/conflict
//! resolution, crash recovery, and kernel-owned `apply_disk_change` policy.

use crate::handles::{BufferId, KernelError, WorkspaceId};
use crate::{EditOp, EditReceipt, Kernel};
use dream_buffer::{DiskFingerprint, EditBuffer};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[cfg(not(target_arch = "wasm32"))]
use dream_platform::{TrustAuthority, TrustToken};
#[cfg(not(target_arch = "wasm32"))]
use std::sync::OnceLock;

#[cfg(not(target_arch = "wasm32"))]
static KERNEL_TRUST_AUTHORITY: OnceLock<Option<TrustAuthority>> = OnceLock::new();

#[cfg(not(target_arch = "wasm32"))]
fn kernel_trust_authority() -> Result<&'static TrustAuthority, KernelError> {
    KERNEL_TRUST_AUTHORITY
        .get_or_init(TrustAuthority::take_once)
        .as_ref()
        .ok_or(KernelError::TrustAuthorityUnavailable)
}

pub(crate) struct WorkspaceEntry {
    pub(crate) root: PathBuf,
    pub(crate) trusted: bool,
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

pub(crate) struct WorkspaceEditGroup {
    pub(crate) id: WorkspaceEditGroupId,
    pub(crate) buffers: Vec<BufferId>,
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
            trusted: false,
        });
        WorkspaceId::from_parts(idx, generation)
    }

    /// Closes a workspace handle, invalidating future uses of `ws`.
    pub fn close_workspace(&mut self, ws: WorkspaceId) -> Result<(), KernelError> {
        self.workspaces
            .remove(ws.index(), ws.generation())
            .ok_or(KernelError::InvalidHandle)?;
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
        Ok(entry.trusted)
    }

    /// Sets the trust state of `ws`.
    pub fn set_workspace_trusted(
        &mut self,
        ws: WorkspaceId,
        trusted: bool,
    ) -> Result<(), KernelError> {
        let entry = self
            .workspaces
            .get_mut(ws.index(), ws.generation())
            .ok_or(KernelError::InvalidHandle)?;
        entry.trusted = trusted;
        Ok(())
    }

    /// Mints an unforgeable [`TrustToken`] if and only if `ws` is explicitly trusted.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn mint_trust_token(&self, ws: WorkspaceId) -> Result<TrustToken, KernelError> {
        let trusted = self.is_workspace_trusted(ws)?;
        if !trusted {
            return Err(KernelError::UntrustedWorkspace);
        }
        Ok(kernel_trust_authority()?.mint())
    }

    /// Applies an atomic cross-file edit across one or more buffers, recording a
    /// single [`WorkspaceEditGroupId`] so [`Self::undo_workspace_group`] can revert
    /// every affected buffer together.
    ///
    /// Validates every `BufferId` before mutating any buffer.
    pub fn apply_workspace_edit(
        &mut self,
        edits: Vec<(BufferId, EditOp)>,
    ) -> Result<WorkspaceEditReceipt, KernelError> {
        // Pre-validate all handles so partial failure cannot occur on invalid handles
        for &(id, _) in &edits {
            let _ = self.get_buffer(id)?;
        }

        let mut receipts = Vec::with_capacity(edits.len());
        let mut touched = Vec::with_capacity(edits.len());
        for (id, op) in edits {
            match self.apply_edit(id, op) {
                Ok(receipt) => {
                    receipts.push(receipt);
                    touched.push(id);
                }
                Err(err) => {
                    // Roll back already-applied edits in reverse order
                    for prev_id in touched.into_iter().rev() {
                        let _ = self.undo(prev_id);
                    }
                    return Err(err);
                }
            }
        }

        let group_id = WorkspaceEditGroupId(self.next_group_id);
        self.next_group_id += 1;
        self.workspace_edit_groups.push(WorkspaceEditGroup {
            id: group_id,
            buffers: touched,
            undone: false,
        });

        Ok(WorkspaceEditReceipt { group_id, receipts })
    }

    /// Reverts all edits belonging to `group_id` in reverse order.
    pub fn undo_workspace_group(&mut self, group_id: WorkspaceEditGroupId) -> Result<(), KernelError> {
        let group = self
            .workspace_edit_groups
            .iter_mut()
            .find(|g| g.id == group_id && !g.undone)
            .ok_or(KernelError::InvalidGroup)?;
        group.undone = true;
        let buffers = group.buffers.clone();

        for id in buffers.into_iter().rev() {
            let _ = self.undo(id)?;
        }
        Ok(())
    }

    /// Saves `id` to its assigned disk path using atomic write.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn save_buffer(&mut self, id: BufferId) -> Result<(), KernelError> {
        let path = self
            .get_buffer(id)?
            .path
            .clone()
            .ok_or(KernelError::NoPathAssigned)?;
        self.save_buffer_as(id, path)
    }

    /// Saves `id` to `path` using atomic write and updates its assigned path.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn save_buffer_as(&mut self, id: BufferId, path: PathBuf) -> Result<(), KernelError> {
        let entry = self.get_buffer_mut(id)?;
        entry.buffer.save_to_path(&path)?;
        entry.last_disk_meta = crate::read_disk_meta(&path);
        entry.path = Some(path);
        entry.has_disk_conflict = false;
        Ok(())
    }

    /// Reloads `id` from its assigned disk path, resetting undo history and clearing conflicts.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn reload_buffer(&mut self, id: BufferId) -> Result<(), KernelError> {
        let path = self
            .get_buffer(id)?
            .path
            .clone()
            .ok_or(KernelError::NoPathAssigned)?;
        let fresh = EditBuffer::load_path(&path)?;
        let meta = crate::read_disk_meta(&path);
        let entry = self.get_buffer_mut(id)?;
        entry.buffer = fresh;
        entry.last_disk_meta = meta;
        entry.has_disk_conflict = false;
        entry.invalidate_snapshot_cache();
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
                let entry = self.get_buffer_mut(id)?;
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
                ExternalChangeOutcome::Unchanged
            } else if entry.buffer.is_dirty() {
                entry.has_disk_conflict = true;
                ExternalChangeOutcome::ConflictFlagged
            } else {
                entry.buffer = EditBuffer::from_bytes(new_bytes);
                entry.has_disk_conflict = false;
                entry.invalidate_snapshot_cache();
                ExternalChangeOutcome::Reloaded
            }
        };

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
        let (path, prev_meta) = {
            let entry = self.get_buffer(id)?;
            let path = entry.path.clone().ok_or(KernelError::NoPathAssigned)?;
            (path, entry.last_disk_meta)
        };
        let cur_meta = crate::read_disk_meta(&path);
        if cur_meta.is_some() && cur_meta == prev_meta {
            return Ok(ExternalChangeOutcome::Unchanged);
        }
        let new_bytes = std::fs::read(&path)?;
        if let Ok(entry) = self.get_buffer_mut(id) {
            entry.last_disk_meta = cur_meta;
        }
        self.apply_disk_change(id, &new_bytes)
    }

    /// Atomically writes a checksummed crash-recovery snapshot for `id` in `recovery_dir`.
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
                        // Follow symlink target to see if it points to a directory
                        if std::fs::metadata(&path).map(|t| t.is_dir()).unwrap_or(false) {
                            FsEntryKind::Directory
                        } else {
                            FsEntryKind::Symlink
                        }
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
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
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

    /// Renames a file or directory from `from` to `to`.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn rename_path(&self, from: &Path, to: &Path) -> Result<(), KernelError> {
        std::fs::rename(from, to)?;
        Ok(())
    }

    /// Deletes a file or directory at `path`.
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

    /// Restores a pending recovery snapshot into a new open buffer.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn restore_recovery(
        &mut self,
        recovery: &dream_buffer::recovery::PendingRecovery,
    ) -> Result<BufferId, KernelError> {
        let source = match &recovery.original_path {
            Some(path) => crate::BufferSource::from_bytes_with_path(
                recovery.doc_id.clone(),
                path.clone(),
                &recovery.bytes,
            ),
            None => crate::BufferSource::from_bytes(recovery.doc_id.clone(), &recovery.bytes),
        };
        self.open_buffer(source)
    }
}
