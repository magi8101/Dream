//! Runtime-agnostic async GUI bridge built strictly on `std::future::Future`,
//! `std::task::Waker`, and a bounded `std::thread` worker pool (`#![forbid(unsafe_code)]`,
//! zero external runtime dependencies).
//!
//! # Architecture
//!
//! Dream splits operations into two tiers so a 60/120 Hz GUI thread never drops frames:
//!
//! 1. **Sync fast-path (UI thread, µs latency):** `apply_edit`, `undo`, `redo`, `read_lines`,
//!    `buffer_info`, `buffer_editability`, `buffer_rev`, and trust-epoch toggles run directly
//!    on [`dream_kernel::Kernel`] with zero `.await` latency.
//! 2. **Async worker bridge (this module):** disk I/O (`open_file_async`, `save_buffer_async`),
//!    large-file search (`search_snapshot_async`), directory listing (`list_directory_async`),
//!    disk-change checks, recovery scanning, and explorer filesystem mutations run off-thread
//!    and return standard [`Future`]s compatible with Rune, `smol`, `pollster`, `tokio`, or
//!    [`crate::async_api::block_on`].
//!
//! # Example
//!
//! ```rust
//! use dream_sdk::prelude::*;
//!
//! let mut kernel = Kernel::new();
//! let runtime = DreamRuntime::new(None);
//!
//! let dir = tempfile::tempdir().unwrap();
//! let path = dir.path().join("demo.txt");
//! std::fs::write(&path, "hello async world\n").unwrap();
//!
//! // Load file off-thread, then attach to Kernel on the UI thread (zero double-read)
//! let loaded = block_on(runtime.open_file_async(path.clone()).unwrap()).unwrap();
//! let id = loaded.attach(&mut kernel);
//!
//! // Search off-thread on an O(1) BufferSnapshot
//! let snap = kernel.snapshot_buffer(id).unwrap();
//! let found = block_on(
//!     runtime.search_snapshot_async(id, snap, 0, b"async".to_vec(), false).unwrap()
//! ).unwrap();
//! assert_eq!(found, Some(6));
//! ```

use dream_buffer::recovery::{PendingRecovery, scan_pending_recoveries};
use dream_buffer::{BufferRev, DiskFingerprint, EditBuffer};
use dream_kernel::{BufferId, FsEntry, FsEntryKind, Kernel, KernelError, KernelSnapshot};
use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::fs::{self, OpenOptions};
use std::future::Future;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::task::{Context, Poll, Wake, Waker};
use std::thread::{self, JoinHandle};

/// Default maximum queued background jobs before backpressure (`SdkError::QueueFull`) triggers.
pub const DEFAULT_MAX_QUEUED_JOBS: usize = 64;

/// Errors returned by `dream-sdk` async runtime operations.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum SdkError {
    /// Underlying [`KernelError`] from a kernel API call.
    Kernel(KernelError),
    /// Bounded worker queue is full; GUI read-only callers (such as explorer expansion)
    /// should degrade or retry gracefully rather than surfacing an error toast.
    QueueFull,
    /// Task was cooperatively cancelled via [`CancelToken`] or superseded by a newer
    /// keyed job (e.g. a newer incremental search on the same buffer).
    Cancelled,
    /// The [`DreamRuntime`] has been shut down.
    Shutdown,
    /// Filesystem or I/O error.
    Io(String),
}

impl fmt::Display for SdkError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Kernel(e) => write!(f, "{e}"),
            Self::QueueFull => write!(f, "background worker queue is full (retryable)"),
            Self::Cancelled => write!(f, "background task was cancelled"),
            Self::Shutdown => write!(f, "dream async runtime has shut down"),
            Self::Io(msg) => write!(f, "I/O error: {msg}"),
        }
    }
}

impl std::error::Error for SdkError {}

impl From<KernelError> for SdkError {
    fn from(err: KernelError) -> Self {
        Self::Kernel(err)
    }
}

impl From<std::io::Error> for SdkError {
    fn from(err: std::io::Error) -> Self {
        Self::Io(err.to_string())
    }
}

/// Cooperative cancellation token shared between the UI thread and a background worker.
///
/// Checked every 64 KiB chunk on reads/searches/scans (~20 µs granularity).
#[derive(Debug, Clone, Default)]
pub struct CancelToken {
    cancelled: Arc<AtomicBool>,
}

impl CancelToken {
    /// Creates a fresh uncancelled token.
    #[must_use]
    pub fn new() -> Self {
        Self {
            cancelled: Arc::new(AtomicBool::new(false)),
        }
    }

    /// Signals cooperative cancellation. Idempotent and lock-free.
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
    }

    /// Returns `true` if cancellation has been requested.
    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }
}

/// Anti-waker-storm coalescer for GUI event loops (`winit`, Rune, custom shells).
///
/// Wraps a user-supplied repaint wakeup callback behind a single [`AtomicBool`] so
/// that even a 10,000-event LSP diagnostic flood wakes the GUI **at most once per frame**.
///
/// Always call [`Self::begin_frame`] on the UI thread **before** draining
/// `kernel.pump_inbox()` so concurrent worker completions never lose a wakeup.
///
/// # Example
///
/// ```rust
/// use dream_sdk::async_api::RedrawCoalescer;
/// use std::sync::{Arc, atomic::{AtomicUsize, Ordering}};
///
/// let wakes = Arc::new(AtomicUsize::new(0));
/// let w = Arc::clone(&wakes);
/// let coalescer = RedrawCoalescer::new(move || {
///     w.fetch_add(1, Ordering::Relaxed);
/// });
///
/// // 10,000 notifications before the next frame collapse into 1 wakeup
/// for _ in 0..10_000 {
///     coalescer.notify();
/// }
/// assert_eq!(wakes.load(Ordering::Relaxed), 1);
///
/// // UI frame begins: clear BEFORE draining KernelInbox
/// coalescer.begin_frame();
/// coalescer.notify();
/// assert_eq!(wakes.load(Ordering::Relaxed), 2);
/// ```
#[derive(Clone)]
pub struct RedrawCoalescer {
    inner: Arc<RedrawCoalescerInner>,
}

struct RedrawCoalescerInner {
    wake_pending: AtomicBool,
    on_wake: Arc<dyn Fn() + Send + Sync>,
}

impl fmt::Debug for RedrawCoalescer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RedrawCoalescer")
            .field(
                "wake_pending",
                &self.inner.wake_pending.load(Ordering::Relaxed),
            )
            .finish()
    }
}

impl RedrawCoalescer {
    /// Creates a new coalescer wrapping `on_wake` (e.g. a GUI event-loop proxy wakeup).
    pub fn new(on_wake: impl Fn() + Send + Sync + 'static) -> Self {
        Self {
            inner: Arc::new(RedrawCoalescerInner {
                wake_pending: AtomicBool::new(false),
                on_wake: Arc::new(on_wake),
            }),
        }
    }

    /// Signals that new background state is ready for rendering.
    ///
    /// Fires `on_wake` at most once until [`Self::begin_frame`] is called on the UI thread.
    pub fn notify(&self) {
        if !self.inner.wake_pending.swap(true, Ordering::AcqRel) {
            (self.inner.on_wake)();
        }
    }

    /// Resets the pending flag at the start of a UI frame.
    ///
    /// **Ordering requirement:** call `begin_frame()` **before** `kernel.pump_inbox()`
    /// so any completion arriving concurrently sets `wake_pending = true` and schedules
    /// the next frame with zero lost wakeups.
    pub fn begin_frame(&self) {
        self.inner.wake_pending.store(false, Ordering::Release);
    }

    /// Returns a closure suitable for passing directly to [`Kernel::set_waker`].
    #[must_use]
    pub fn as_waker_fn(&self) -> Arc<dyn Fn() + Send + Sync> {
        let this = self.clone();
        Arc::new(move || this.notify())
    }
}

/// Key for coalescing/superseding duplicate queued or in-flight background jobs.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum CoalesceKey {
    /// Deduplicates queued directory scans for the same directory path.
    ListDir(PathBuf),
    /// Cancels any prior queued or in-flight search for this buffer (monotonic `search_gen`).
    Search(BufferId),
    /// Keeps at most one pending disk-change check per buffer.
    DiskCheck(BufferId),
    /// Cancels superseded reload requests for this buffer.
    Reload(BufferId),
}

struct TaskSlot<T> {
    result: Option<Result<T, SdkError>>,
    waker: Option<Waker>,
}

struct TaskShared<T> {
    slot: Mutex<TaskSlot<T>>,
    cv: Condvar,
    redraw: Option<RedrawCoalescer>,
}

impl<T> TaskShared<T> {
    fn new(redraw: Option<RedrawCoalescer>) -> Arc<Self> {
        Arc::new(Self {
            slot: Mutex::new(TaskSlot {
                result: None,
                waker: None,
            }),
            cv: Condvar::new(),
            redraw,
        })
    }

    fn complete(&self, value: Result<T, SdkError>) {
        let waker = {
            let mut guard = self.slot.lock().unwrap_or_else(|e| e.into_inner());
            if guard.result.is_some() {
                return;
            }
            guard.result = Some(value);
            self.cv.notify_all();
            guard.waker.take()
        };
        if let Some(w) = waker {
            w.wake();
        }
        if let Some(ref redraw) = self.redraw {
            redraw.notify();
        }
    }
}

/// Runtime-agnostic handle to an in-flight background job.
///
/// Implements [`Future`] so it can be `.await`ed on any Rust async runtime (Rune, `smol`,
/// `pollster`, `tokio`, or [`block_on`]), and also supports non-blocking [`Self::try_take`]
/// polling for immediate-mode UI frame loops.
///
/// For read/search/scan operations, dropping an incomplete `AsyncTask` cooperatively
/// cancels the background job. For durable writes (see [`SaveHandle`]), dropping detaches
/// to completion so a UI unmount never leaves a torn file.
pub struct AsyncTask<T> {
    shared: Arc<TaskShared<T>>,
    cancel: CancelToken,
    cancel_on_drop: bool,
    completed: bool,
}

impl<T> fmt::Debug for AsyncTask<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AsyncTask")
            .field("cancelled", &self.cancel.is_cancelled())
            .field("cancel_on_drop", &self.cancel_on_drop)
            .field("completed", &self.completed)
            .finish()
    }
}

impl<T> AsyncTask<T> {
    /// Returns a clone of this task's [`CancelToken`].
    #[must_use]
    pub fn cancel_token(&self) -> CancelToken {
        self.cancel.clone()
    }

    /// Requests cooperative cancellation of this task.
    pub fn cancel(&self) {
        self.cancel.cancel();
    }

    /// Non-blocking poll for immediate-mode GUI loops: returns `Some(result)` once finished,
    /// or `None` while still running.
    pub fn try_take(&mut self) -> Option<Result<T, SdkError>> {
        let mut guard = self.shared.slot.lock().unwrap_or_else(|e| e.into_inner());
        let res = guard.result.take();
        if res.is_some() {
            self.completed = true;
        }
        res
    }

    /// Blocks the calling thread until this task finishes and returns its result.
    pub fn wait_blocking(mut self) -> Result<T, SdkError> {
        let mut guard = self.shared.slot.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if let Some(res) = guard.result.take() {
                self.completed = true;
                return res;
            }
            guard = self.shared.cv.wait(guard).unwrap_or_else(|e| e.into_inner());
        }
    }
}

impl<T> Future for AsyncTask<T> {
    type Output = Result<T, SdkError>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let mut guard = self.shared.slot.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(res) = guard.result.take() {
            drop(guard);
            self.completed = true;
            Poll::Ready(res)
        } else {
            guard.waker = Some(cx.waker().clone());
            Poll::Pending
        }
    }
}

impl<T> Drop for AsyncTask<T> {
    fn drop(&mut self) {
        if self.cancel_on_drop && !self.completed {
            self.cancel.cancel();
        }
    }
}

/// Handle to an off-thread atomic file save.
///
/// **Durability contract:**
/// - **Dropping a `SaveHandle` detaches to completion** — the background worker still
///   finishes the atomic write + `sync_all` + `rename(2)` cleanly so a tab switch or UI
///   unmount can never discard a user's save or leave a torn file.
/// - Calling [`Self::abort_before_rename`] explicitly opts in to aborting **only** during
///   the `O_EXCL` temp-file streaming phase (unlinking the temp file, leaving the target
///   untouched). Once `rename(2)` begins, cancellation is ignored.
#[derive(Debug)]
pub struct SaveHandle {
    task: AsyncTask<SaveOutcome>,
}

impl SaveHandle {
    /// Explicitly requests pre-commit abort while streaming the sibling temp file.
    ///
    /// Safe at any point: either aborts before `rename(2)` (cleaning up the temp file,
    /// original target 100% intact) or completes the atomic rename cleanly.
    pub fn abort_before_rename(&self) {
        self.task.cancel();
    }

    /// Non-blocking poll for immediate-mode UI loops.
    pub fn try_take(&mut self) -> Option<Result<SaveOutcome, SdkError>> {
        self.task.try_take()
    }

    /// Blocks until the atomic save finishes.
    pub fn wait_blocking(self) -> Result<SaveOutcome, SdkError> {
        self.task.wait_blocking()
    }
}

impl Future for SaveHandle {
    type Output = Result<SaveOutcome, SdkError>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        Pin::new(&mut self.task).poll(cx)
    }
}

/// Result of a completed background atomic save.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SaveOutcome {
    pub buffer_id: BufferId,
    pub saved_rev: BufferRev,
    pub path: PathBuf,
    pub fingerprint: DiskFingerprint,
}

impl SaveOutcome {
    /// Commits post-save metadata back into `kernel` on the UI thread.
    ///
    /// Returns `Ok(true)` if the buffer was marked clean (no edits arrived while saving),
    /// or `Ok(false)` if newer edits arrived mid-save (buffer stays dirty, zero lost edits).
    pub fn commit(&self, kernel: &mut Kernel) -> Result<bool, KernelError> {
        kernel.commit_async_save(
            self.buffer_id,
            self.saved_rev,
            self.path.clone(),
            self.fingerprint,
        )
    }
}

/// An [`EditBuffer`] loaded off-thread by [`DreamRuntime::open_file_async`], ready to be
/// attached into [`Kernel`] on the UI thread with zero double-read.
#[derive(Debug)]
pub struct LoadedFile {
    pub path: PathBuf,
    buffer: EditBuffer,
}

impl LoadedFile {
    /// Attaches this background-loaded buffer into `kernel` without re-reading disk.
    pub fn attach(self, kernel: &mut Kernel) -> BufferId {
        kernel.attach_loaded_buffer(self.path, self.buffer)
    }

    /// Returns the loaded byte length before attaching.
    #[must_use]
    pub fn byte_len(&self) -> usize {
        self.buffer.len()
    }
}

/// Result of an off-thread disk-change fingerprint check.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum DiskCheckResult {
    /// On-disk bytes match the buffer's last known fingerprint.
    Unchanged,
    /// On-disk bytes differ from the buffer's last known fingerprint.
    Changed(DiskFingerprint),
    /// The file no longer exists on disk.
    Missing,
}

struct QueuedJob {
    key: Option<CoalesceKey>,
    cancel: CancelToken,
    run: Box<dyn FnOnce() + Send>,
    on_cancel: Box<dyn FnOnce() + Send>,
}

struct PoolState {
    queue: VecDeque<QueuedJob>,
    shutdown: bool,
    max_queue: usize,
    /// Tracks the active search generation + cancel token per buffer so a newer
    /// search cancels any in-flight search and suppresses stale results.
    active_searches: HashMap<BufferId, (u64, CancelToken)>,
}

struct PoolShared {
    state: Mutex<PoolState>,
    cv: Condvar,
}

/// Bounded, coalescing background worker pool powering `dream-sdk`'s async GUI APIs.
///
/// Spawns `2..=4` worker threads on creation and joins them cleanly on [`Drop`].
pub struct DreamRuntime {
    shared: Arc<PoolShared>,
    redraw: Option<RedrawCoalescer>,
    workers: Vec<JoinHandle<()>>,
}

impl fmt::Debug for DreamRuntime {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DreamRuntime")
            .field("workers", &self.workers.len())
            .field("has_redraw_coalescer", &self.redraw.is_some())
            .finish()
    }
}

impl DreamRuntime {
    /// Creates a runtime with `available_parallelism().clamp(2, 4)` workers and a
    /// bounded queue of [`DEFAULT_MAX_QUEUED_JOBS`] (`64`) jobs.
    #[must_use]
    pub fn new(redraw: Option<RedrawCoalescer>) -> Self {
        let workers = thread::available_parallelism()
            .map(|n| n.get().clamp(2, 4))
            .unwrap_or(2);
        Self::with_capacity(workers, DEFAULT_MAX_QUEUED_JOBS, redraw)
    }

    /// Creates a runtime with an explicit worker count (`>= 1`) and queue bound (`>= 1`).
    #[must_use]
    pub fn with_capacity(
        num_workers: usize,
        max_queue: usize,
        redraw: Option<RedrawCoalescer>,
    ) -> Self {
        let num_workers = num_workers.max(1);
        let max_queue = max_queue.max(1);
        let shared = Arc::new(PoolShared {
            state: Mutex::new(PoolState {
                queue: VecDeque::with_capacity(max_queue.min(64)),
                shutdown: false,
                max_queue,
                active_searches: HashMap::new(),
            }),
            cv: Condvar::new(),
        });

        let mut workers = Vec::with_capacity(num_workers);
        for idx in 0..num_workers {
            let pool = Arc::clone(&shared);
            let handle = thread::Builder::new()
                .name(format!("dream-sdk-worker-{idx}"))
                .spawn(move || worker_loop(pool))
                .expect("failed to spawn dream-sdk worker thread");
            workers.push(handle);
        }

        Self {
            shared,
            redraw,
            workers,
        }
    }

    fn submit<T, F>(
        &self,
        key: Option<CoalesceKey>,
        cancel_on_drop: bool,
        work: F,
    ) -> Result<AsyncTask<T>, SdkError>
    where
        T: Send + 'static,
        F: FnOnce(&CancelToken) -> Result<T, SdkError> + Send + 'static,
    {
        let cancel = CancelToken::new();
        let task_shared = TaskShared::<T>::new(self.redraw.clone());
        let shared_for_run = Arc::clone(&task_shared);
        let shared_for_cancel = Arc::clone(&task_shared);
        let cancel_for_run = cancel.clone();

        let job = QueuedJob {
            key: key.clone(),
            cancel: cancel.clone(),
            run: Box::new(move || {
                let res = work(&cancel_for_run);
                shared_for_run.complete(res);
            }),
            on_cancel: Box::new(move || {
                shared_for_cancel.complete(Err(SdkError::Cancelled));
            }),
        };

        let mut superseded: Vec<QueuedJob> = Vec::new();
        {
            let mut state = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
            if state.shutdown {
                return Err(SdkError::Shutdown);
            }
            // Keyed coalescing: evict superseded queued jobs with the same key BEFORE
            // checking queue capacity so rapid explorer/search bursts stay responsive.
            if let Some(ref k) = key {
                let mut kept = VecDeque::with_capacity(state.queue.len());
                while let Some(existing) = state.queue.pop_front() {
                    if existing.key.as_ref() == Some(k) {
                        superseded.push(existing);
                    } else {
                        kept.push_back(existing);
                    }
                }
                state.queue = kept;
            }
            if state.queue.len() >= state.max_queue {
                drop(state);
                for old in superseded {
                    old.cancel.cancel();
                    (old.on_cancel)();
                }
                return Err(SdkError::QueueFull);
            }
            state.queue.push_back(job);
            self.shared.cv.notify_one();
        }

        for old in superseded {
            old.cancel.cancel();
            (old.on_cancel)();
        }

        Ok(AsyncTask {
            shared: task_shared,
            cancel,
            cancel_on_drop,
            completed: false,
        })
    }

    /// Loads `path` off-thread (including streaming UTF-8 validation or O(1) `>64 MiB`
    /// `PagedFile` setup). Call [`LoadedFile::attach`] on the UI thread to register it
    /// in [`Kernel`] with zero double-read.
    pub fn open_file_async(&self, path: PathBuf) -> Result<AsyncTask<LoadedFile>, SdkError> {
        self.submit(None, true, move |cancel| {
            if cancel.is_cancelled() {
                return Err(SdkError::Cancelled);
            }
            let buffer = EditBuffer::load_path(&path)?;
            if cancel.is_cancelled() {
                return Err(SdkError::Cancelled);
            }
            Ok(LoadedFile { path, buffer })
        })
    }

    /// Reloads `path` off-thread, coalescing/cancelling any prior queued reload for `buffer_id`.
    pub fn reload_file_async(
        &self,
        buffer_id: BufferId,
        path: PathBuf,
    ) -> Result<AsyncTask<LoadedFile>, SdkError> {
        self.submit(Some(CoalesceKey::Reload(buffer_id)), true, move |cancel| {
            if cancel.is_cancelled() {
                return Err(SdkError::Cancelled);
            }
            let buffer = EditBuffer::load_path(&path)?;
            if cancel.is_cancelled() {
                return Err(SdkError::Cancelled);
            }
            Ok(LoadedFile { path, buffer })
        })
    }

    /// Atomically writes `snapshot` to `path` off-thread using an `O_EXCL` `0600` sibling
    /// temp file + `sync_all` + `rename(2)`.
    ///
    /// Dropping the returned [`SaveHandle`] **detaches to completion** (never tears the file);
    /// call [`SaveHandle::abort_before_rename`] to explicitly opt into pre-commit abort.
    pub fn save_snapshot_async(
        &self,
        buffer_id: BufferId,
        path: PathBuf,
        snapshot: KernelSnapshot,
    ) -> Result<SaveHandle, SdkError> {
        let saved_rev = snapshot.rev;
        let task = self.submit(None, false, move |cancel| {
            let fingerprint =
                atomic_write_cancellable_before_rename(&path, &snapshot.bytes, cancel)?;
            Ok(SaveOutcome {
                buffer_id,
                saved_rev,
                path,
                fingerprint,
            })
        })?;
        Ok(SaveHandle { task })
    }

    /// Captures an O(1) [`KernelSnapshot`] of an in-memory buffer (`<= 64 MiB`), verifies
    /// it has a path and no unresolved disk conflict, and dispatches an off-thread atomic save.
    ///
    /// When the returned [`SaveHandle`] completes, call [`SaveOutcome::commit`] on the UI
    /// thread to update kernel metadata cleanly (preserving dirty state if the user typed
    /// while the save was streaming).
    pub fn save_buffer_async(
        &self,
        kernel: &mut Kernel,
        id: BufferId,
    ) -> Result<SaveHandle, SdkError> {
        let info = kernel.buffer_info(id)?;
        if info.has_disk_conflict {
            return Err(SdkError::Kernel(KernelError::DiskConflict));
        }
        let path = info
            .path
            .ok_or(SdkError::Kernel(KernelError::NoPathAssigned))?;
        let snapshot = kernel.snapshot_buffer(id)?;
        self.save_snapshot_async(id, path, snapshot)
    }

    /// Searches `snapshot` for `needle` off-thread in 64 KiB chunks (checking [`CancelToken`]
    /// every 64 KiB).
    ///
    /// **Auto-superseding:** starting a new search on `buffer_id` automatically cancels any
    /// prior queued or in-flight search for that buffer and assigns a monotonic generation
    /// so cancelled searches return `Err(SdkError::Cancelled)` and **never** publish stale
    /// or partial results.
    pub fn search_snapshot_async(
        &self,
        buffer_id: BufferId,
        snapshot: KernelSnapshot,
        start_offset: usize,
        needle: Vec<u8>,
        wrap: bool,
    ) -> Result<AsyncTask<Option<usize>>, SdkError> {
        let cancel = CancelToken::new();
        let search_gen = {
            let mut state = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
            if state.shutdown {
                return Err(SdkError::Shutdown);
            }
            let next_gen = if let Some((prev_gen, prev_cancel)) =
                state.active_searches.get(&buffer_id)
            {
                prev_cancel.cancel();
                prev_gen.wrapping_add(1)
            } else {
                1
            };
            state
                .active_searches
                .insert(buffer_id, (next_gen, cancel.clone()));
            next_gen
        };

        let pool = Arc::clone(&self.shared);
        let outer_cancel = cancel.clone();
        let task = self.submit(Some(CoalesceKey::Search(buffer_id)), true, move |job_cancel| {
            let is_stale = || {
                if job_cancel.is_cancelled() || outer_cancel.is_cancelled() {
                    return true;
                }
                let state = pool.state.lock().unwrap_or_else(|e| e.into_inner());
                state
                    .active_searches
                    .get(&buffer_id)
                    .is_some_and(|(cur_gen, _)| *cur_gen != search_gen)
            };

            if is_stale() {
                return Err(SdkError::Cancelled);
            }
            let found = search_bytes_cancellable(&snapshot.bytes, start_offset, &needle, wrap, &is_stale)?;
            if is_stale() {
                return Err(SdkError::Cancelled);
            }
            Ok(found)
        })?;
        Ok(task)
    }

    /// Lists entries in `dir` off-thread (sorted directories-first, case-insensitive,
    /// marking symlinks as [`FsEntryKind::Symlink`] per Emacs dired safety).
    ///
    /// Coalesced per `dir`: duplicate queued scans for the same directory are deduplicated.
    pub fn list_directory_async(&self, dir: PathBuf) -> Result<AsyncTask<Vec<FsEntry>>, SdkError> {
        let key = CoalesceKey::ListDir(dir.clone());
        self.submit(Some(key), true, move |cancel| {
            if cancel.is_cancelled() {
                return Err(SdkError::Cancelled);
            }
            let mut entries = Vec::new();
            for item in fs::read_dir(&dir)? {
                if cancel.is_cancelled() {
                    return Err(SdkError::Cancelled);
                }
                let item = item?;
                let path = item.path();
                let name = item.file_name().to_string_lossy().into_owned();
                let meta = fs::symlink_metadata(&path).ok();
                let (kind, size) = match meta {
                    Some(m) => {
                        let ft = m.file_type();
                        let kind = if ft.is_dir() {
                            FsEntryKind::Directory
                        } else if ft.is_file() {
                            FsEntryKind::File
                        } else if ft.is_symlink() {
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
        })
    }

    /// Streams `path` off-thread to compute its 128-bit [`DiskFingerprint`] and compare
    /// against `expected`. Coalesced per `buffer_id`.
    pub fn check_disk_change_async(
        &self,
        buffer_id: BufferId,
        path: PathBuf,
        expected: Option<DiskFingerprint>,
    ) -> Result<AsyncTask<DiskCheckResult>, SdkError> {
        self.submit(Some(CoalesceKey::DiskCheck(buffer_id)), true, move |cancel| {
            if cancel.is_cancelled() {
                return Err(SdkError::Cancelled);
            }
            match DiskFingerprint::from_path(&path) {
                Ok(fp) => {
                    if expected == Some(fp) {
                        Ok(DiskCheckResult::Unchanged)
                    } else {
                        Ok(DiskCheckResult::Changed(fp))
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(DiskCheckResult::Missing),
                Err(e) => Err(SdkError::Io(e.to_string())),
            }
        })
    }

    /// Scans `recovery_dir` off-thread for checksum-verified crash-recovery snapshots
    /// and `DRMJRN03` delta journals.
    pub fn scan_recoveries_async(
        &self,
        recovery_dir: PathBuf,
    ) -> Result<AsyncTask<Vec<PendingRecovery>>, SdkError> {
        self.submit(None, true, move |cancel| {
            if cancel.is_cancelled() {
                return Err(SdkError::Cancelled);
            }
            let recs = scan_pending_recoveries(&recovery_dir)?;
            if cancel.is_cancelled() {
                return Err(SdkError::Cancelled);
            }
            Ok(recs)
        })
    }

    /// Creates a new empty file at `path` off-thread (`O_EXCL`, failing if it already exists).
    pub fn create_file_async(&self, path: PathBuf) -> Result<AsyncTask<()>, SdkError> {
        self.submit(None, false, move |_| {
            if let Some(parent) = path.parent()
                && !parent.as_os_str().is_empty()
            {
                fs::create_dir_all(parent)?;
            }
            OpenOptions::new().write(true).create_new(true).open(&path)?;
            Ok(())
        })
    }

    /// Creates a directory (and any missing parents) at `path` off-thread.
    pub fn create_dir_async(&self, path: PathBuf) -> Result<AsyncTask<()>, SdkError> {
        self.submit(None, false, move |_| {
            fs::create_dir_all(&path)?;
            Ok(())
        })
    }

    /// Renames `from` to `to` off-thread, refusing to overwrite an existing destination
    /// unless `overwrite` is `true`.
    pub fn rename_path_async(
        &self,
        from: PathBuf,
        to: PathBuf,
        overwrite: bool,
    ) -> Result<AsyncTask<()>, SdkError> {
        self.submit(None, false, move |_| {
            if !overwrite && to.exists() {
                return Err(SdkError::Kernel(KernelError::PathExists));
            }
            fs::rename(&from, &to)?;
            Ok(())
        })
    }

    /// Deletes a file or directory tree at `path` off-thread (never blocks GUI frames on
    /// deep directory trees). Trusted-host-only operation for confirmed Explorer actions.
    pub fn delete_path_async(&self, path: PathBuf) -> Result<AsyncTask<()>, SdkError> {
        self.submit(None, false, move |_| {
            let meta = fs::symlink_metadata(&path)?;
            if meta.file_type().is_dir() {
                fs::remove_dir_all(&path)?;
            } else {
                fs::remove_file(&path)?;
            }
            Ok(())
        })
    }
}

impl Drop for DreamRuntime {
    fn drop(&mut self) {
        let pending = {
            let mut state = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
            state.shutdown = true;
            for (_, (_, tok)) in state.active_searches.drain() {
                tok.cancel();
            }
            self.shared.cv.notify_all();
            std::mem::take(&mut state.queue)
        };
        for job in pending {
            job.cancel.cancel();
            (job.on_cancel)();
        }
        for handle in self.workers.drain(..) {
            let _ = handle.join();
        }
    }
}

fn worker_loop(shared: Arc<PoolShared>) {
    loop {
        let job = {
            let mut state = shared.state.lock().unwrap_or_else(|e| e.into_inner());
            loop {
                if let Some(j) = state.queue.pop_front() {
                    break Some(j);
                }
                if state.shutdown {
                    break None;
                }
                state = shared.cv.wait(state).unwrap_or_else(|e| e.into_inner());
            }
        };
        let Some(job) = job else {
            return;
        };
        if job.cancel.is_cancelled() {
            (job.on_cancel)();
        } else {
            (job.run)();
        }
    }
}

static ASYNC_TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Streams `bytes` to an `O_EXCL` `0600` sibling temp file (checking `cancel` every 64 KiB
/// BEFORE `rename(2)`), syncs, and atomically renames over the resolved target.
fn atomic_write_cancellable_before_rename(
    target: &Path,
    bytes: &[u8],
    cancel: &CancelToken,
) -> Result<DiskFingerprint, SdkError> {
    if cancel.is_cancelled() {
        return Err(SdkError::Cancelled);
    }
    let resolved = if fs::symlink_metadata(target)
        .map(|m| m.file_type().is_symlink())
        .unwrap_or(false)
    {
        fs::canonicalize(target)?
    } else {
        target.to_path_buf()
    };

    let existing_perms = match fs::metadata(&resolved) {
        Ok(meta) => {
            if meta.permissions().readonly() {
                return Err(SdkError::Io(format!(
                    "target file is read-only: {}",
                    resolved.display()
                )));
            }
            Some(meta.permissions())
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(SdkError::Io(e.to_string())),
    };

    let parent = resolved
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let file_name = resolved
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("dream");
    let pid = std::process::id();

    let (mut tmp_file, tmp_path) = {
        let mut created = None;
        let mut last_err = None;
        for attempt in 0u64..64 {
            let seq = ASYNC_TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos() as u64)
                .unwrap_or(0);
            let candidate =
                parent.join(format!(".{file_name}.dream-sdk-tmp-{pid}-{nanos:x}-{seq}-{attempt}"));
            let mut opts = OpenOptions::new();
            opts.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                opts.mode(0o600);
            }
            match opts.open(&candidate) {
                Ok(f) => {
                    created = Some((f, candidate));
                    break;
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => last_err = Some(e),
                Err(e) => return Err(SdkError::Io(e.to_string())),
            }
        }
        created.ok_or_else(|| {
            SdkError::Io(
                last_err
                    .map(|e| e.to_string())
                    .unwrap_or_else(|| "could not create sibling temp file".to_owned()),
            )
        })?
    };

    // Phase A (cancellable): stream 64 KiB chunks + compute FastHash128 in one pass
    const CHUNK: usize = 64 * 1024;
    let mut hasher = dream_buffer::hash::FastHash128::new();
    let stream_res: Result<(), SdkError> = (|| {
        for chunk in bytes.chunks(CHUNK) {
            if cancel.is_cancelled() {
                return Err(SdkError::Cancelled);
            }
            tmp_file.write_all(chunk)?;
            hasher.update(chunk);
        }
        if cancel.is_cancelled() {
            return Err(SdkError::Cancelled);
        }
        tmp_file.sync_all()?;
        Ok(())
    })();
    drop(tmp_file);
    if let Err(err) = stream_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }

    if let Some(perms) = existing_perms {
        let _ = fs::set_permissions(&tmp_path, perms);
    }

    // Final pre-commit cancel check right before atomic rename(2)
    if cancel.is_cancelled() {
        let _ = fs::remove_file(&tmp_path);
        return Err(SdkError::Cancelled);
    }

    // Phase B (point of no return): atomic rename(2) — never torn
    if let Err(e) = fs::rename(&tmp_path, &resolved) {
        let _ = fs::remove_file(&tmp_path);
        return Err(SdkError::Io(e.to_string()));
    }

    Ok(DiskFingerprint {
        len: bytes.len() as u64,
        hash128: hasher.finalize(),
    })
}

fn search_bytes_cancellable(
    haystack: &[u8],
    start_offset: usize,
    needle: &[u8],
    wrap: bool,
    is_stale: &dyn Fn() -> bool,
) -> Result<Option<usize>, SdkError> {
    if needle.is_empty() || needle.len() > haystack.len() {
        return Ok(None);
    }
    let start = start_offset.min(haystack.len());
    if let Some(pos) = scan_range_cancellable(haystack, start, haystack.len(), needle, is_stale)? {
        return Ok(Some(pos));
    }
    if wrap && start > 0 {
        let wrap_end = start.saturating_add(needle.len() - 1).min(haystack.len());
        if let Some(pos) = scan_range_cancellable(haystack, 0, wrap_end, needle, is_stale)? {
            return Ok(Some(pos));
        }
    }
    Ok(None)
}

fn scan_range_cancellable(
    haystack: &[u8],
    lo: usize,
    hi: usize,
    needle: &[u8],
    is_stale: &dyn Fn() -> bool,
) -> Result<Option<usize>, SdkError> {
    if hi < lo || hi - lo < needle.len() {
        return Ok(None);
    }
    const CHECK_STRIDE: usize = 64 * 1024;
    let first = needle[0];
    let last_start = hi - needle.len();
    let mut pos = lo;
    let mut next_check = lo.saturating_add(CHECK_STRIDE);

    while pos <= last_start {
        if pos >= next_check {
            if is_stale() {
                return Err(SdkError::Cancelled);
            }
            next_check = pos.saturating_add(CHECK_STRIDE);
        }
        let window_end = (next_check).min(last_start + 1);
        let slice = &haystack[pos..window_end];
        if let Some(rel) = slice.iter().position(|&b| b == first) {
            let cand = pos + rel;
            if &haystack[cand..cand + needle.len()] == needle {
                return Ok(Some(cand));
            }
            pos = cand + 1;
        } else {
            pos = window_end;
        }
    }
    Ok(None)
}

struct ThreadParker {
    ready: Mutex<bool>,
    cv: Condvar,
}

impl Wake for ThreadParker {
    fn wake(self: Arc<Self>) {
        self.wake_by_ref();
    }

    fn wake_by_ref(self: &Arc<Self>) {
        let mut ready = self.ready.lock().unwrap_or_else(|e| e.into_inner());
        *ready = true;
        self.cv.notify_one();
    }
}

/// Runs any [`Future`] to completion on the current thread using pure `std` primitives
/// (zero external async runtime required).
///
/// Useful for tests, CLI tools, and synchronous hosts driving [`DreamRuntime`] futures.
pub fn block_on<F: Future>(fut: F) -> F::Output {
    let parker = Arc::new(ThreadParker {
        ready: Mutex::new(false),
        cv: Condvar::new(),
    });
    let waker = Waker::from(Arc::clone(&parker));
    let mut cx = Context::from_waker(&waker);
    let mut fut = std::pin::pin!(fut);

    loop {
        if let Poll::Ready(out) = fut.as_mut().poll(&mut cx) {
            return out;
        }
        let mut ready = parker.ready.lock().unwrap_or_else(|e| e.into_inner());
        while !*ready {
            ready = parker.cv.wait(ready).unwrap_or_else(|e| e.into_inner());
        }
        *ready = false;
    }
}
