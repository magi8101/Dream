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
