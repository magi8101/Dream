use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::ops::Range;

/// Opaque identifier for a tracked byte offset inside an `EditBuffer`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct MarkId(u64);

/// Gravity direction when text is inserted exactly at a mark's offset.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Bias {
    Left,
    Right,
}

#[derive(Debug, Clone, Copy)]
struct MarkEntry {
    offset: usize,
    bias: Bias,
}

/// Tracks byte-offset marks and shifts them deterministically across edits.
#[derive(Debug, Clone, Default)]
pub struct MarkStore {
    next_id: u64,
    marks: HashMap<MarkId, MarkEntry>,
}

impl MarkStore {
    /// Registers a new tracked mark at `offset` with `bias`.
    pub fn track(&mut self, offset: usize, bias: Bias) -> MarkId {
        self.next_id += 1;
        let id = MarkId(self.next_id);
        self.marks.insert(id, MarkEntry { offset, bias });
        id
    }

    /// Stops tracking `id`, returning `true` if it existed.
    pub fn untrack(&mut self, id: MarkId) -> bool {
        self.marks.remove(&id).is_some()
    }

    /// Returns the current byte offset of `id`.
    #[must_use]
    pub fn offset(&self, id: MarkId) -> Option<usize> {
        self.marks.get(&id).map(|m| m.offset)
    }

    /// Updates all tracked marks after replacing `deleted_range` with `inserted_len` bytes.
    pub fn apply_edit(&mut self, deleted_range: Range<usize>, inserted_len: usize) {
        let start = deleted_range.start;
        let end = deleted_range.end.max(start);
        let deleted_len = end - start;

        for entry in self.marks.values_mut() {
            let pos = entry.offset;
            entry.offset = if pos < start {
                pos
            } else if pos > end {
                pos - deleted_len + inserted_len
            } else if start == end {
                // Pure insertion at `pos == start`
                match entry.bias {
                    Bias::Left => start,
                    Bias::Right => start + inserted_len,
                }
            } else if pos == start {
                match entry.bias {
                    Bias::Left => start,
                    Bias::Right => start + inserted_len,
                }
            } else if pos == end {
                start + inserted_len
            } else {
                // Strictly inside deleted range
                match entry.bias {
                    Bias::Left => start,
                    Bias::Right => start + inserted_len,
                }
            };
        }
    }
}
