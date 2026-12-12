//! Non-lossy outbound `KernelEvent` queue with bounded overflow protection.

use crate::handles::{BufferId, ComponentId};
use dream_buffer::BufferRev;
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::ops::Range;
use std::sync::Arc;

#[cfg(feature = "workspace")]
use crate::workspace::ExternalChangeOutcome;

const MAX_EVENT_QUEUE: usize = 8192;

/// Unique request identifier returned by `Kernel::dispatch_command`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct CommandRequestId(pub u64);

/// Events emitted by the kernel for the host shell, FFI embedders, and components.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub enum KernelEvent {
    BufferOpened {
        buffer_id: BufferId,
    },
    BufferClosed {
        buffer_id: BufferId,
    },
    /// Non-lossy edit delta (never coalesced, preserving incremental LSP `didChange`).
    BufferEdited {
        buffer_id: BufferId,
        rev: BufferRev,
        deleted_range: Range<usize>,
        inserted: Arc<[u8]>,
    },
    BufferUndone {
        buffer_id: BufferId,
        rev: BufferRev,
    },
    BufferRedone {
        buffer_id: BufferId,
        rev: BufferRev,
    },
    #[cfg(feature = "workspace")]
    DiskChanged {
        buffer_id: BufferId,
        outcome: ExternalChangeOutcome,
    },
    DecorationsChanged {
        buffer_id: BufferId,
        component_id: ComponentId,
    },
    CommandDispatched {
        request_id: CommandRequestId,
        command_id: String,
        payload_json: Option<String>,
    },
    CommandResult {
        request_id: CommandRequestId,
        ok: bool,
        result_json: Option<String>,
    },
    ComponentEvent {
        component_id: ComponentId,
        topic: String,
        payload_json: String,
    },
    /// Emitted if the event queue overflowed; consumers must re-snapshot affected state.
    OverflowResync,
}

#[derive(Debug)]
pub(crate) struct EventQueue {
    queue: VecDeque<KernelEvent>,
    overflowed: bool,
}

impl Default for EventQueue {
    fn default() -> Self {
        Self::new()
    }
}

impl EventQueue {
    pub(crate) fn new() -> Self {
        Self {
            queue: VecDeque::new(),
            overflowed: false,
        }
    }

    pub(crate) fn push(&mut self, ev: KernelEvent) {
        if self.queue.len() >= MAX_EVENT_QUEUE {
            self.queue.clear();
            self.overflowed = true;
            return;
        }
        self.queue.push_back(ev);
    }

    pub(crate) fn drain(&mut self) -> Vec<KernelEvent> {
        let mut out = Vec::with_capacity(self.queue.len() + usize::from(self.overflowed));
        if self.overflowed {
            out.push(KernelEvent::OverflowResync);
            self.overflowed = false;
        }
        out.extend(self.queue.drain(..));
        out
    }
}
