//! Generational `u64` opaque handles (`index: u32`, `generation: u32`) with LIFO
//! slot reuse and stable-code `#[non_exhaustive]` [`KernelError`].

use dream_buffer::{BufferError, BufferRev};
use serde::{Deserialize, Serialize};
use std::fmt;

macro_rules! define_gen_handle {
    ($name:ident, $doc:literal) => {
        #[doc = $doc]
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
        pub struct $name(u64);

        impl $name {
            /// Constructs a handle from `(index, generation)` packed into a `u64`.
            #[must_use]
            #[allow(dead_code)]
            pub(crate) const fn from_parts(index: u32, generation: u32) -> Self {
                Self(((generation as u64) << 32) | (index as u64))
            }

            /// Returns the raw packed `u64` representation (FFI-safe).
            #[must_use]
            pub const fn to_raw(self) -> u64 {
                self.0
            }

            /// Reconstructs a handle from its raw `u64` FFI value.
            ///
            /// **Trusted-host-only API:** intended for trusted FFI embedders marshalling
            /// handles previously obtained from [`Self::to_raw`].
            #[must_use]
            pub const fn from_raw(raw: u64) -> Self {
                Self(raw)
            }

            /// Returns the 32-bit slot index.
            #[must_use]
            pub const fn index(self) -> u32 {
                self.0 as u32
            }

            /// Returns the 32-bit generation counter.
            #[must_use]
            pub const fn generation(self) -> u32 {
                (self.0 >> 32) as u32
            }
        }
    };
}

define_gen_handle!(BufferId, "Opaque generational handle for an open buffer.");
define_gen_handle!(WorkspaceId, "Opaque generational handle for an open workspace.");
define_gen_handle!(ComponentId, "Opaque generational handle for a registered component.");

/// Generational slot arena with deterministic LIFO free-list reuse.
#[derive(Debug, Clone)]
pub(crate) struct SlotArena<T> {
    slots: Vec<Slot<T>>,
    free_list: Vec<u32>,
}

#[derive(Debug, Clone)]
struct Slot<T> {
    generation: u32,
    value: Option<T>,
}

impl<T> Default for SlotArena<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> SlotArena<T> {
    pub(crate) const fn new() -> Self {
        Self {
            slots: Vec::new(),
            free_list: Vec::new(),
        }
    }

    pub(crate) fn insert(&mut self, value: T) -> (u32, u32) {
        if let Some(idx) = self.free_list.pop() {
            let slot = &mut self.slots[idx as usize];
            debug_assert!(slot.value.is_none());
            slot.value = Some(value);
            (idx, slot.generation)
        } else {
            let idx = u32::try_from(self.slots.len()).expect("slot arena exceeded u32::MAX");
            self.slots.push(Slot {
                generation: 1,
                value: Some(value),
            });
            (idx, 1)
        }
    }

    pub(crate) fn get(&self, index: u32, generation: u32) -> Option<&T> {
        let slot = self.slots.get(index as usize)?;
        if slot.generation != generation {
            return None;
        }
        slot.value.as_ref()
    }

    pub(crate) fn get_mut(&mut self, index: u32, generation: u32) -> Option<&mut T> {
        let slot = self.slots.get_mut(index as usize)?;
        if slot.generation != generation {
            return None;
        }
        slot.value.as_mut()
    }

    pub(crate) fn remove(&mut self, index: u32, generation: u32) -> Option<T> {
        let slot = self.slots.get_mut(index as usize)?;
        if slot.generation != generation {
            return None;
        }
        let val = slot.value.take()?;
        slot.generation = slot.generation.wrapping_add(1).max(1);
        self.free_list.push(index);
        Some(val)
    }

    #[cfg(all(feature = "workspace", not(target_arch = "wasm32")))]
    pub(crate) fn iter(&self) -> impl Iterator<Item = ((u32, u32), &T)> {
        self.slots
            .iter()
            .enumerate()
            .filter_map(|(i, s)| s.value.as_ref().map(|v| ((i as u32, s.generation), v)))
    }

    #[cfg(all(feature = "workspace", not(target_arch = "wasm32")))]
    pub(crate) fn iter_mut(&mut self) -> impl Iterator<Item = ((u32, u32), &mut T)> {
        self.slots
            .iter_mut()
            .enumerate()
            .filter_map(|(i, s)| s.value.as_mut().map(|v| ((i as u32, s.generation), v)))
    }
}

/// Stable, FFI-mappable error codes returned by [`KernelError::error_code`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[repr(u32)]
#[non_exhaustive]
pub enum KernelErrorCode {
    InvalidHandle = 1,
    StaleRevision = 2,
    NotEditableText = 3,
    EncodingError = 4,
    UntrustedWorkspace = 5,
    NoPathAssigned = 6,
    IoError = 7,
    InvalidGroup = 8,
    InboxFull = 9,
    CommandNotFound = 10,
    TrustAuthorityUnavailable = 11,
    InvalidRange = 12,
    DiskConflict = 13,
    PathExists = 14,
    PathTraversal = 15,
    DirtyMemoryLimitExceeded = 16,
}

/// Errors returned by `dream-kernel` APIs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub enum KernelError {
    /// Handle refers to a closed or non-existent slot (or stale generation).
    InvalidHandle,
    /// Caller supplied an `expected_rev` that no longer matches the buffer's current revision.
    StaleRevision {
        expected: BufferRev,
        actual: BufferRev,
    },
    /// Buffer cannot be edited as text (binary, invalid bytes, or large-file read-only).
    NotEditableText,
    /// Encoding/decoding failed to preserve bytes losslessly.
    EncodingError(String),
    /// Workspace is in Restricted Mode; external process execution is refused.
    UntrustedWorkspace,
    /// `save_buffer` was called on an in-memory buffer with no assigned path.
    NoPathAssigned,
    /// Underlying filesystem or I/O error.
    Io(String),
    /// Referenced workspace edit group does not exist or was already undone.
    InvalidGroup,
    /// Bounded `KernelInbox` queue is full.
    InboxFull,
    /// Dispatched command ID is not registered.
    CommandNotFound(String),
    /// `TrustAuthority` was already claimed outside `dream-kernel`.
    TrustAuthorityUnavailable,
    /// Supplied byte range is reversed (`start > end`) or out of bounds (`end > len`).
    InvalidRange,
    /// Refused to overwrite a file on disk while an unresolved disk conflict is flagged.
    DiskConflict,
    /// Target path already exists and overwrite was not explicitly requested.
    PathExists,
    /// Path escapes its confined root directory.
    PathTraversal,
    /// Disk-paged buffer dirty memory ceiling would be exceeded (atomically refused).
    DirtyMemoryLimitExceeded { limit_bytes: usize },
}

impl KernelError {
    /// Returns a stable numeric error code suitable for C-ABI / Python FFI.
    #[must_use]
    pub const fn error_code(&self) -> KernelErrorCode {
        match self {
            Self::InvalidHandle => KernelErrorCode::InvalidHandle,
            Self::StaleRevision { .. } => KernelErrorCode::StaleRevision,
            Self::NotEditableText => KernelErrorCode::NotEditableText,
            Self::EncodingError(_) => KernelErrorCode::EncodingError,
            Self::UntrustedWorkspace => KernelErrorCode::UntrustedWorkspace,
            Self::NoPathAssigned => KernelErrorCode::NoPathAssigned,
            Self::Io(_) => KernelErrorCode::IoError,
            Self::InvalidGroup => KernelErrorCode::InvalidGroup,
            Self::InboxFull => KernelErrorCode::InboxFull,
            Self::CommandNotFound(_) => KernelErrorCode::CommandNotFound,
            Self::TrustAuthorityUnavailable => KernelErrorCode::TrustAuthorityUnavailable,
            Self::InvalidRange => KernelErrorCode::InvalidRange,
            Self::DiskConflict => KernelErrorCode::DiskConflict,
            Self::PathExists => KernelErrorCode::PathExists,
            Self::PathTraversal => KernelErrorCode::PathTraversal,
            Self::DirtyMemoryLimitExceeded { .. } => KernelErrorCode::DirtyMemoryLimitExceeded,
        }
    }
}

impl fmt::Display for KernelError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidHandle => write!(f, "invalid or stale handle"),
            Self::StaleRevision { expected, actual } => {
                write!(f, "stale buffer revision: expected {}, actual {}", expected.0, actual.0)
            }
            Self::NotEditableText => write!(f, "buffer is not editable text"),
            Self::EncodingError(msg) => write!(f, "encoding error: {msg}"),
            Self::UntrustedWorkspace => write!(f, "workspace is untrusted (Restricted Mode)"),
            Self::NoPathAssigned => write!(f, "buffer has no assigned disk path"),
            Self::Io(msg) => write!(f, "I/O error: {msg}"),
            Self::InvalidGroup => write!(f, "invalid or already-undone workspace edit group"),
            Self::InboxFull => write!(f, "kernel inbox queue is full"),
            Self::CommandNotFound(id) => write!(f, "command not found: {id}"),
            Self::TrustAuthorityUnavailable => write!(f, "trust authority unavailable"),
            Self::InvalidRange => write!(f, "byte range is reversed or out of bounds"),
            Self::DiskConflict => write!(f, "buffer has an unresolved external disk conflict"),
            Self::PathExists => write!(f, "target path already exists"),
            Self::PathTraversal => write!(f, "path escapes workspace root"),
            Self::DirtyMemoryLimitExceeded { limit_bytes } => write!(
                f,
                "dirty memory limit exceeded ({} MiB); save (Ctrl+S) before more edits",
                limit_bytes / (1024 * 1024)
            ),
        }
    }
}

impl std::error::Error for KernelError {}

impl From<BufferError> for KernelError {
    fn from(err: BufferError) -> Self {
        match err {
            BufferError::NotEditableText(_) => Self::NotEditableText,
            BufferError::InvalidRange { .. } => Self::InvalidRange,
            BufferError::DirtyMemoryLimitExceeded { limit_bytes } => {
                Self::DirtyMemoryLimitExceeded { limit_bytes }
            }
            other => Self::EncodingError(other.to_string()),
        }
    }
}

impl From<std::io::Error> for KernelError {
    fn from(err: std::io::Error) -> Self {
        Self::Io(err.to_string())
    }
}
