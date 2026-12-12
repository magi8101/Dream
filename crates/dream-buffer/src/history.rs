use serde::{Deserialize, Serialize};
use std::ops::Range;

/// Monotonic revision counter that increments on every mutation, undo, or redo.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize)]
pub struct BufferRev(pub u64);

impl BufferRev {
    #[must_use]
    pub const fn next(self) -> Self {
        Self(self.0 + 1)
    }
}

/// Caret selection range in raw buffer byte offsets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub struct CaretSnapshot {
    pub anchor: usize,
    pub focus: usize,
}

/// Minimal raw-byte edit describing a replacement of `deleted_range` with `inserted_bytes`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ByteEdit {
    pub deleted_range: Range<usize>,
    pub deleted_bytes: Vec<u8>,
    pub inserted_bytes: Vec<u8>,
}

/// Single undo/redo transaction stored in the parent-linked undo tree.
#[derive(Debug, Clone)]
pub struct HistoryNode {
    pub state_id: u64,
    pub parent: Option<usize>,
    pub edit: ByteEdit,
    pub before: CaretSnapshot,
    pub after: CaretSnapshot,
}

/// Parent-linked undo tree with a linear redo stack and exact save-point dirty tracking.
#[derive(Debug, Clone)]
pub struct History {
    nodes: Vec<HistoryNode>,
    /// Index into `nodes` of the current state, or `None` for the initial root state (state_id 0).
    cursor: Option<usize>,
    /// Linear redo path from `cursor` (most recent undo at the end).
    redo_stack: Vec<usize>,
    next_state_id: u64,
    saved_state_id: u64,
}

impl Default for History {
    fn default() -> Self {
        Self::new()
    }
}

impl History {
    #[must_use]
    pub fn new() -> Self {
        Self {
            nodes: Vec::new(),
            cursor: None,
            redo_stack: Vec::new(),
            next_state_id: 1,
            saved_state_id: 0,
        }
    }

    /// Returns the current logical state id (`0` at root).
    #[must_use]
    pub fn current_state_id(&self) -> u64 {
        self.cursor.map_or(0, |idx| self.nodes[idx].state_id)
    }

    /// Returns `true` if the current buffer state differs from the last save point.
    #[must_use]
    pub fn is_dirty(&self) -> bool {
        self.current_state_id() != self.saved_state_id
    }

    /// Marks the current state as clean (saved to disk).
    pub fn mark_saved(&mut self) {
        self.saved_state_id = self.current_state_id();
    }

    /// Forces the buffer to report dirty (e.g. after restoring a crash-recovery snapshot).
    pub fn force_dirty(&mut self) {
        self.saved_state_id = u64::MAX;
    }

    /// Pops the most recent transaction WITHOUT pushing it onto the redo stack
    /// (used for rolling back a failed multi-file workspace edit).
    pub fn pop_rollback(&mut self) -> Option<HistoryNode> {
        let idx = self.cursor?;
        let node = self.nodes[idx].clone();
        self.cursor = node.parent;
        self.redo_stack.clear();
        Some(node)
    }

    /// Resets all history (e.g., after an external disk reload).
    pub fn clear(&mut self) {
        self.nodes.clear();
        self.cursor = None;
        self.redo_stack.clear();
        self.next_state_id = 1;
        self.saved_state_id = 0;
    }

    /// Pushes a committed transaction onto the undo tree.
    pub fn push(&mut self, edit: ByteEdit, before: CaretSnapshot, after: CaretSnapshot) {
        let state_id = self.next_state_id;
        self.next_state_id += 1;
        let idx = self.nodes.len();
        self.nodes.push(HistoryNode {
            state_id,
            parent: self.cursor,
            edit,
            before,
            after,
        });
        self.cursor = Some(idx);
        self.redo_stack.clear();
    }

    /// Pops the current transaction for undo, returning the node to invert.
    pub fn undo(&mut self) -> Option<&HistoryNode> {
        let idx = self.cursor?;
        self.redo_stack.push(idx);
        self.cursor = self.nodes[idx].parent;
        Some(&self.nodes[idx])
    }

    /// Re-applies the last undone transaction, returning the node to replay.
    pub fn redo(&mut self) -> Option<&HistoryNode> {
        let idx = self.redo_stack.pop()?;
        self.cursor = Some(idx);
        Some(&self.nodes[idx])
    }
}
