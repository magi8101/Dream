//! Semantic buffer decorations (diagnostics, git gutter, search matches, highlights)
//! using theme-agnostic style tokens rather than raw colors.

use crate::handles::{BufferId, ComponentId};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::ops::Range;

/// Semantic decoration token interpreted by the UI shell's active theme.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[non_exhaustive]
pub enum DecorationKind {
    Error,
    Warning,
    Info,
    Hint,
    DiffAdded,
    DiffModified,
    DiffDeleted,
    SearchMatch,
    Custom(String),
}

/// Single semantic decoration spanning a byte range in a buffer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DecorationItem {
    pub range: Range<usize>,
    pub kind: DecorationKind,
    pub message: Option<String>,
}

/// Stores decorations keyed by `(BufferId, ComponentId)` so unregistering a
/// component automatically clears every decoration it contributed.
#[derive(Debug, Default)]
pub(crate) struct DecorationStore {
    by_buffer: HashMap<BufferId, HashMap<ComponentId, Vec<DecorationItem>>>,
}

impl DecorationStore {
    pub(crate) fn set(
        &mut self,
        component: ComponentId,
        buffer: BufferId,
        items: Vec<DecorationItem>,
    ) {
        self.by_buffer
            .entry(buffer)
            .or_default()
            .insert(component, items);
    }

    pub(crate) fn get_all(&self, buffer: BufferId) -> Vec<DecorationItem> {
        let Some(by_comp) = self.by_buffer.get(&buffer) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        let mut keys: Vec<ComponentId> = by_comp.keys().copied().collect();
        keys.sort();
        for comp in keys {
            if let Some(items) = by_comp.get(&comp) {
                out.extend(items.iter().cloned());
            }
        }
        out
    }

    pub(crate) fn clear_buffer(&mut self, buffer: BufferId) {
        self.by_buffer.remove(&buffer);
    }

    pub(crate) fn snapshot_buffer(
        &self,
        buffer: BufferId,
    ) -> Option<HashMap<ComponentId, Vec<DecorationItem>>> {
        self.by_buffer.get(&buffer).cloned()
    }

    pub(crate) fn restore_buffer(
        &mut self,
        buffer: BufferId,
        saved: Option<HashMap<ComponentId, Vec<DecorationItem>>>,
    ) {
        match saved {
            Some(map) => {
                self.by_buffer.insert(buffer, map);
            }
            None => {
                self.by_buffer.remove(&buffer);
            }
        }
    }

    /// Shifts/trims all decorations on `buffer` when bytes in `deleted_range` are
    /// replaced with `inserted_len` bytes (Emacs-style overlay tracking).
    ///
    /// Non-empty decorations completely swallowed by `deleted_range` are dropped.
    pub(crate) fn adjust_for_edit(
        &mut self,
        buffer: BufferId,
        deleted_range: Range<usize>,
        inserted_len: usize,
    ) {
        let Some(by_comp) = self.by_buffer.get_mut(&buffer) else {
            return;
        };
        let del_start = deleted_range.start;
        let del_end = deleted_range.end;
        let del_len = del_end.saturating_sub(del_start);

        for items in by_comp.values_mut() {
            items.retain_mut(|item| {
                let old_start = item.range.start;
                let old_end = item.range.end;
                let was_non_empty = old_start < old_end;

                // Completely deleted non-empty decoration -> drop
                if was_non_empty && del_start <= old_start && old_end <= del_end && del_len > 0 {
                    return false;
                }

                let new_start = if old_start < del_start {
                    old_start
                } else if old_start < del_end {
                    del_start.saturating_add(inserted_len)
                } else if old_start == del_end && del_len == 0 {
                    // Pure insertion at old_start shifts the decoration right
                    old_start.saturating_add(inserted_len)
                } else {
                    old_start.saturating_sub(del_len).saturating_add(inserted_len)
                };

                let new_end = if old_end <= del_start {
                    old_end
                } else if old_end <= del_end {
                    del_start
                } else {
                    old_end.saturating_sub(del_len).saturating_add(inserted_len)
                };

                if new_start <= new_end {
                    item.range = new_start..new_end;
                    !was_non_empty || new_start < new_end
                } else {
                    false
                }
            });
        }
    }

    /// Removes all decorations owned by `component` across all buffers, returning
    /// the affected `BufferId`s.
    pub(crate) fn clear_component(&mut self, component: ComponentId) -> Vec<BufferId> {
        let mut affected = Vec::new();
        for (&buf_id, by_comp) in &mut self.by_buffer {
            if by_comp.remove(&component).is_some() {
                affected.push(buf_id);
            }
        }
        affected.sort();
        affected
    }
}
