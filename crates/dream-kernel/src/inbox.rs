//! Thread-safe (`Send + Clone`) inbound queue (`KernelInbox`) for background
//! workers (LSP, file watchers, search, Git) to deliver messages to the
//! single-threaded main-thread [`Kernel`].

use crate::decorations::DecorationItem;
use crate::events::{CommandRequestId, KernelEvent};
use crate::handles::{BufferId, ComponentId, KernelError};
use crate::Kernel;
use dream_buffer::BufferRev;
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

/// Maximum queued messages in a `KernelInbox` before backpressure returns [`KernelError::InboxFull`].
pub const INBOX_CAPACITY: usize = 4096;

/// Maximum total queued payload bytes in a `KernelInbox` (16 MiB) to prevent OOM floods.
pub const INBOX_MAX_BYTES: usize = 16 * 1024 * 1024;

/// Messages sent from background threads into [`KernelInbox`].
#[derive(Debug, Clone)]
#[non_exhaustive]
pub enum InboxMessage {
    /// Deliver semantic decorations for `buffer_id` computed against `rev`.
    SetDecorations {
        component_id: ComponentId,
        buffer_id: BufferId,
        rev: BufferRev,
        items: Vec<DecorationItem>,
    },
    /// Deliver a component-defined JSON event.
    ComponentEvent {
        component_id: ComponentId,
        topic: String,
        payload_json: String,
    },
    /// Deliver an asynchronous command result back to the host.
    CommandResult {
        request_id: CommandRequestId,
        ok: bool,
        result_json: Option<String>,
    },
    /// Deliver external disk bytes read off-thread by a file watcher.
    #[cfg(feature = "workspace")]
    DiskChanged {
        buffer_id: BufferId,
        new_bytes: Vec<u8>,
    },
}

impl InboxMessage {
    fn approx_bytes(&self) -> usize {
        match self {
            Self::SetDecorations { items, .. } => {
                items
                    .iter()
                    .map(|i| 48 + i.message.as_ref().map_or(0, String::len))
                    .sum::<usize>()
                    + 64
            }
            Self::ComponentEvent {
                topic,
                payload_json,
                ..
            } => topic.len() + payload_json.len() + 64,
            Self::CommandResult { result_json, .. } => {
                result_json.as_ref().map_or(0, String::len) + 64
            }
            #[cfg(feature = "workspace")]
            Self::DiskChanged { new_bytes, .. } => new_bytes.len() + 64,
        }
    }
}

type WakerFn = Arc<dyn Fn() + Send + Sync>;

struct InboxQueue {
    messages: VecDeque<(InboxMessage, usize)>,
    queued_bytes: usize,
}

pub(crate) struct InboxShared {
    queue: Mutex<InboxQueue>,
    waker: Mutex<Option<WakerFn>>,
}

impl InboxShared {
    pub(crate) fn new() -> Self {
        Self {
            queue: Mutex::new(InboxQueue {
                messages: VecDeque::new(),
                queued_bytes: 0,
            }),
            waker: Mutex::new(None),
        }
    }

    pub(crate) fn set_waker(&self, waker: WakerFn) {
        if let Ok(mut guard) = self.waker.lock() {
            *guard = Some(waker);
        }
    }

    pub(crate) fn wake(&self) {
        let cb = self.waker.lock().ok().and_then(|g| g.clone());
        if let Some(f) = cb {
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || f()));
        }
    }
}

/// Cloneable, thread-safe (`Send + Sync`) inbound handle for background workers.
#[derive(Clone)]
pub struct KernelInbox {
    shared: Arc<InboxShared>,
}

impl KernelInbox {
    pub(crate) fn new(shared: Arc<InboxShared>) -> Self {
        Self { shared }
    }

    /// Enqueues `msg` for main-thread processing via [`Kernel::pump_inbox`] and
    /// triggers the host's registered waker (cheap & idempotent).
    pub fn send(&self, msg: InboxMessage) -> Result<(), KernelError> {
        let msg_bytes = msg.approx_bytes();
        {
            let mut q = self
                .shared
                .queue
                .lock()
                .map_err(|_| KernelError::Io("inbox lock poisoned".to_owned()))?;
            if q.messages.len() >= INBOX_CAPACITY
                || q.queued_bytes.saturating_add(msg_bytes) > INBOX_MAX_BYTES
            {
                return Err(KernelError::InboxFull);
            }
            q.queued_bytes += msg_bytes;
            q.messages.push_back((msg, msg_bytes));
        }
        self.shared.wake();
        Ok(())
    }
}

impl Kernel {
    /// Returns a `Send + Clone` [`KernelInbox`] handle for background workers.
    #[must_use]
    pub fn inbox(&self) -> KernelInbox {
        KernelInbox::new(Arc::clone(&self.inbox_state))
    }

    /// Registers a cheap, idempotent waker called whenever a background thread
    /// enqueues a message into [`KernelInbox`].
    pub fn set_waker(&mut self, waker: Arc<dyn Fn() + Send + Sync>) {
        self.inbox_state.set_waker(waker);
    }

    /// Drains and processes all pending [`KernelInbox`] messages on the main thread,
    /// returning the number of messages processed.
    pub fn pump_inbox(&mut self) -> usize {
        let drained: Vec<InboxMessage> = {
            let Ok(mut q) = self.inbox_state.queue.lock() else {
                return 0;
            };
            q.queued_bytes = 0;
            q.messages.drain(..).map(|(m, _)| m).collect()
        };
        let count = drained.len();
        for msg in drained {
            match msg {
                InboxMessage::SetDecorations {
                    component_id,
                    buffer_id,
                    rev,
                    items,
                } => {
                    // Ignore stale-rev decorations from slow background workers cleanly
                    let _ = self.set_decorations(component_id, buffer_id, rev, items);
                }
                InboxMessage::ComponentEvent {
                    component_id,
                    topic,
                    payload_json,
                } => {
                    if self.registry.is_component_live(component_id) {
                        self.events.push(KernelEvent::ComponentEvent {
                            component_id,
                            topic,
                            payload_json,
                        });
                    }
                }
                InboxMessage::CommandResult {
                    request_id,
                    ok,
                    result_json,
                } => {
                    if self.registry.take_pending_request(request_id) {
                        self.events.push(KernelEvent::CommandResult {
                            request_id,
                            ok,
                            result_json,
                        });
                    }
                }
                #[cfg(feature = "workspace")]
                InboxMessage::DiskChanged {
                    buffer_id,
                    new_bytes,
                } => {
                    let _ = self.apply_disk_change(buffer_id, &new_bytes);
                }
            }
        }
        count
    }

    /// Drains all queued outbound [`KernelEvent`]s (non-blocking).
    pub fn drain_events(&mut self) -> Vec<KernelEvent> {
        self.events.drain()
    }
}
