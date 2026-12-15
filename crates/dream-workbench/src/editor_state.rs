//! Pure-Rust editor presentation state: multi-caret selections, atomic multi-caret undo
//! grouping, non-mutating IME preedit overlay, byte-bounded (`16–32 MiB`) content-hashed
//! line-shaping LRU cache, and 120 Hz dev frame-time telemetry.

use crate::theme::metrics;
use std::collections::{HashMap, VecDeque};
use std::hash::{Hash, Hasher};
use std::time::{Duration, Instant};

/// A single caret or selection range (`anchor` = fixed end, `focus` = moving caret end).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Selection {
    pub anchor: usize,
    pub focus: usize,
}

impl Selection {
    #[must_use]
    pub const fn caret(offset: usize) -> Self {
        Self {
            anchor: offset,
            focus: offset,
        }
    }

    #[must_use]
    pub const fn start(self) -> usize {
        if self.anchor <= self.focus {
            self.anchor
        } else {
            self.focus
        }
    }

    #[must_use]
    pub const fn end(self) -> usize {
        if self.anchor >= self.focus {
            self.anchor
        } else {
            self.focus
        }
    }

    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.anchor == self.focus
    }
}

/// Non-mutating IME composition overlay state.
///
/// While active, `preedit` is spliced visually during `shape_line` without ever calling
/// `Kernel::apply_edit` — zero undo entries, zero `DRMJRN03` journal deltas, zero dirty
/// flag flips until IME commits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreeditState {
    pub anchor_byte: usize,
    pub text: String,
    /// Byte offset inside `text` where the IME cursor sits.
    pub cursor_in_preedit: usize,
}

/// Tracks logical undo boundaries (multi-caret atomic batches + Emacs-style typing grouping).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UndoGroupKind {
    InsertText,
    DeleteText,
    Other,
}

/// Per-buffer presentation & multi-caret state owned by `dream-workbench`.
#[derive(Debug, Clone)]
pub struct EditorViewState {
    /// Sorted, non-overlapping selections (always contains at least 1 primary selection).
    pub selections: Vec<Selection>,
    /// Active IME preedit overlay (never mutates kernel buffer until committed).
    pub preedit: Option<PreeditState>,
    /// Top visible 0-based line index.
    pub scroll_line: usize,
    /// Horizontal scroll offset in logical pixels.
    pub scroll_x_px: f32,
    /// Number of underlying kernel undo transactions grouped into each logical `Ctrl+Z`.
    undo_groups: Vec<usize>,
    redo_groups: Vec<usize>,
    last_group_kind: Option<UndoGroupKind>,
    last_group_at: Option<Instant>,
    /// Preferred visual byte-column for vertical Up/Down cursor movement.
    pub desired_col_bytes: Option<usize>,
}

impl Default for EditorViewState {
    fn default() -> Self {
        Self::new()
    }
}

impl EditorViewState {
    #[must_use]
    pub fn new() -> Self {
        Self {
            selections: vec![Selection::caret(0)],
            preedit: None,
            scroll_line: 0,
            scroll_x_px: 0.0,
            undo_groups: Vec::new(),
            redo_groups: Vec::new(),
            last_group_kind: None,
            last_group_at: None,
            desired_col_bytes: None,
        }
    }

    /// Primary selection (always exists).
    #[must_use]
    pub fn primary(&self) -> Selection {
        self.selections
            .first()
            .copied()
            .unwrap_or(Selection::caret(0))
    }

    /// Collapses to a single caret at `offset` and breaks the active typing undo group.
    pub fn set_caret(&mut self, offset: usize) {
        self.selections.clear();
        self.selections.push(Selection::caret(offset));
        self.break_undo_group();
    }

    /// Adds a secondary caret and merges/deduplicates overlapping selections.
    pub fn add_caret(&mut self, offset: usize) {
        self.selections.push(Selection::caret(offset));
        self.normalize_selections(usize::MAX);
        self.break_undo_group();
    }

    /// Sorts, clamps to `max_len`, and merges any overlapping/duplicate selections.
    pub fn normalize_selections(&mut self, max_len: usize) {
        if self.selections.is_empty() {
            self.selections.push(Selection::caret(0));
            return;
        }
        for s in &mut self.selections {
            s.anchor = s.anchor.min(max_len);
            s.focus = s.focus.min(max_len);
        }
        self.selections.sort_by_key(|s| (s.start(), s.end()));
        let mut merged: Vec<Selection> = Vec::with_capacity(self.selections.len());
        for s in self.selections.drain(..) {
            if let Some(last) = merged.last_mut()
                && (s.start() < last.end() || (s.start() == last.start() && s.end() == last.end()))
            {
                let new_start = last.start().min(s.start());
                let new_end = last.end().max(s.end());
                *last = Selection {
                    anchor: new_start,
                    focus: new_end,
                };
                continue;
            }
            merged.push(s);
        }
        self.selections = merged;
    }

    /// Sets or updates the IME preedit overlay without mutating `Kernel`.
    pub fn set_preedit(&mut self, text: String, cursor_in_preedit: usize) {
        if text.is_empty() {
            self.preedit = None;
            return;
        }
        let anchor_byte = self.primary().start();
        let clamped = cursor_in_preedit.min(text.len());
        self.preedit = Some(PreeditState {
            anchor_byte,
            text,
            cursor_in_preedit: clamped,
        });
    }

    /// Cancels any active IME preedit overlay (zero buffer edits).
    pub fn clear_preedit(&mut self) {
        self.preedit = None;
    }

    /// Explicitly seals the current typing undo group (e.g. on cursor jump, newline, paste).
    pub fn break_undo_group(&mut self) {
        self.last_group_kind = None;
        self.last_group_at = None;
    }

    /// Records `tx_count` kernel edit transactions (e.g. 1 per caret) under a single logical
    /// undo step, coalescing consecutive plain typing within 400 ms (`coalesce_with_prev`).
    pub fn record_edit_group(
        &mut self,
        tx_count: usize,
        kind: UndoGroupKind,
        coalesce_with_prev: bool,
        now: Instant,
    ) {
        if tx_count == 0 {
            return;
        }
        self.redo_groups.clear();
        let within_window = self
            .last_group_at
            .is_some_and(|t| now.saturating_duration_since(t) <= Duration::from_millis(400));
        if coalesce_with_prev
            && within_window
            && self.last_group_kind == Some(kind)
            && let Some(last) = self.undo_groups.last_mut()
        {
            *last = last.saturating_add(tx_count);
            self.last_group_at = Some(now);
            return;
        }
        self.undo_groups.push(tx_count);
        self.last_group_kind = Some(kind);
        self.last_group_at = Some(now);
    }

    /// Pops the number of underlying kernel `undo()` calls needed to undo 1 logical group.
    pub fn pop_undo_group(&mut self) -> usize {
        self.break_undo_group();
        if let Some(n) = self.undo_groups.pop() {
            self.redo_groups.push(n);
            n
        } else {
            1
        }
    }

    /// Pops the number of underlying kernel `redo()` calls needed to redo 1 logical group.
    pub fn pop_redo_group(&mut self) -> usize {
        self.break_undo_group();
        if let Some(n) = self.redo_groups.pop() {
            self.undo_groups.push(n);
            n
        } else {
            1
        }
    }

    /// Resets undo/redo group tracking (e.g. after buffer reload).
    pub fn clear_undo_groups(&mut self) {
        self.undo_groups.clear();
        self.redo_groups.clear();
        self.break_undo_group();
    }
}

/// Content-hashed cache key for shaped editor lines (NEVER keyed by global `BufferRev`).
///
/// Editing 1 line preserves ~59/60 cache hits across the visible viewport.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ShapeCacheKey {
    pub line_content_hash: u64,
    pub style_runs_hash: u64,
    pub font_family_hash: u64,
    pub font_size_bits: u32,
    pub font_features_hash: u64,
    pub tab_width: u8,
    pub wrap_width_px: u32,
}

impl ShapeCacheKey {
    /// Computes a deterministic 64-bit FNV-1a hash for `bytes` (zero external deps).
    #[must_use]
    pub fn hash_bytes(bytes: &[u8]) -> u64 {
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
        for &b in bytes {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0100_0000_01b3);
        }
        h
    }

    /// Helper for building a line shaping cache key.
    #[must_use]
    pub fn for_line(
        line_bytes: &[u8],
        style_runs_hash: u64,
        font_family: &str,
        font_size_px: f32,
        font_features: &str,
        tab_width: u8,
        wrap_width_px: Option<f32>,
    ) -> Self {
        Self {
            line_content_hash: Self::hash_bytes(line_bytes),
            style_runs_hash,
            font_family_hash: Self::hash_bytes(font_family.as_bytes()),
            font_size_bits: font_size_px.to_bits(),
            font_features_hash: Self::hash_bytes(font_features.as_bytes()),
            tab_width,
            wrap_width_px: wrap_width_px.map_or(0, |w| w.max(0.0).round() as u32),
        }
    }
}

/// Slices a potentially giant/minified line to a UTF-8-safe visible horizontal window
/// capped at [`metrics::MAX_SHAPE_LINE_BYTES`] (`8 KiB`) so `shape_line` stays under 8.33 ms.
#[must_use]
pub fn cap_line_for_shaping(line: &str, approx_start_byte: usize) -> (&str, usize) {
    if line.len() <= metrics::MAX_SHAPE_LINE_BYTES {
        return (line, 0);
    }
    let mut start = approx_start_byte.min(line.len());
    while start > 0 && !line.is_char_boundary(start) {
        start -= 1;
    }
    let mut end = start
        .saturating_add(metrics::MAX_SHAPE_LINE_BYTES)
        .min(line.len());
    while end > start && !line.is_char_boundary(end) {
        end -= 1;
    }
    (&line[start..end], start)
}

/// Byte-bounded LRU cache (`16 MiB` default, `32 MiB` ceiling) for shaped lines.
#[derive(Debug)]
pub struct ByteLruCache<K, V> {
    max_bytes: usize,
    used_bytes: usize,
    map: HashMap<K, (V, usize)>,
    order: VecDeque<K>,
    hits: u64,
    misses: u64,
}

impl<K, V> ByteLruCache<K, V>
where
    K: Eq + Hash + Clone,
{
    /// Creates a cache bounded strictly by `max_bytes` (clamped to `<= 32 MiB`).
    #[must_use]
    pub fn new(max_bytes: usize) -> Self {
        Self {
            max_bytes: max_bytes.clamp(64 * 1024, metrics::MAX_SHAPE_CACHE_BYTES),
            used_bytes: 0,
            map: HashMap::new(),
            order: VecDeque::new(),
            hits: 0,
            misses: 0,
        }
    }

    #[must_use]
    pub fn with_default_budget() -> Self {
        Self::new(metrics::DEFAULT_SHAPE_CACHE_MAX_BYTES)
    }

    pub fn get(&mut self, key: &K) -> Option<&V> {
        if self.map.contains_key(key) {
            self.hits += 1;
            if let Some(pos) = self.order.iter().position(|k| k == key) {
                self.order.remove(pos);
            }
            self.order.push_back(key.clone());
            self.map.get(key).map(|(v, _)| v)
        } else {
            self.misses += 1;
            None
        }
    }

    /// Inserts `value` with estimated heap size `entry_bytes`.
    /// Entries larger than `max_bytes / 4` are never cached so one huge line cannot flush the cache.
    pub fn insert(&mut self, key: K, value: V, entry_bytes: usize) {
        let entry_bytes = entry_bytes.max(64);
        if entry_bytes > self.max_bytes / 4 {
            return;
        }
        if let Some((_, old_bytes)) = self.map.remove(&key) {
            self.used_bytes = self.used_bytes.saturating_sub(old_bytes);
            if let Some(pos) = self.order.iter().position(|k| k == &key) {
                self.order.remove(pos);
            }
        }
        while self.used_bytes.saturating_add(entry_bytes) > self.max_bytes {
            let Some(oldest) = self.order.pop_front() else {
                break;
            };
            if let Some((_, b)) = self.map.remove(&oldest) {
                self.used_bytes = self.used_bytes.saturating_sub(b);
            }
        }
        self.used_bytes = self.used_bytes.saturating_add(entry_bytes);
        self.order.push_back(key.clone());
        self.map.insert(key, (value, entry_bytes));
    }

    pub fn clear(&mut self) {
        self.map.clear();
        self.order.clear();
        self.used_bytes = 0;
    }

    #[must_use]
    pub fn used_bytes(&self) -> usize {
        self.used_bytes
    }

    #[must_use]
    pub fn max_bytes(&self) -> usize {
        self.max_bytes
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.map.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    #[must_use]
    pub fn hits(&self) -> u64 {
        self.hits
    }

    #[must_use]
    pub fn misses(&self) -> u64 {
        self.misses
    }
}

/// Single frame timing sample broken down by `shape`, `layout`, and `paint` (microseconds).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct FrameSample {
    pub shape_us: u64,
    pub layout_us: u64,
    pub paint_us: u64,
}

impl FrameSample {
    #[must_use]
    pub const fn total_us(self) -> u64 {
        self.shape_us
            .saturating_add(self.layout_us)
            .saturating_add(self.paint_us)
    }
}

/// Summary percentiles computed from [`FrameTimeHistogram`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct FrameStats {
    pub samples: usize,
    pub p50_total_us: u64,
    pub p95_total_us: u64,
    pub p99_total_us: u64,
    pub p95_shape_us: u64,
    pub p95_layout_us: u64,
    pub p95_paint_us: u64,
    pub over_120hz_count: usize,
}

/// Rolling ring-buffer histogram for proving the `< 8.33 ms` (120 Hz) frame budget in dev builds.
#[derive(Debug, Clone)]
pub struct FrameTimeHistogram {
    cap: usize,
    ring: VecDeque<FrameSample>,
}

impl Default for FrameTimeHistogram {
    fn default() -> Self {
        Self::new(256)
    }
}

impl FrameTimeHistogram {
    #[must_use]
    pub fn new(capacity: usize) -> Self {
        let cap = capacity.max(16);
        Self {
            cap,
            ring: VecDeque::with_capacity(cap),
        }
    }

    pub fn record(&mut self, sample: FrameSample) {
        if self.ring.len() >= self.cap {
            self.ring.pop_front();
        }
        self.ring.push_back(sample);
    }

    #[must_use]
    pub fn stats(&self) -> FrameStats {
        if self.ring.is_empty() {
            return FrameStats::default();
        }
        let mut totals: Vec<u64> = self.ring.iter().map(|s| s.total_us()).collect();
        let mut shapes: Vec<u64> = self.ring.iter().map(|s| s.shape_us).collect();
        let mut layouts: Vec<u64> = self.ring.iter().map(|s| s.layout_us).collect();
        let mut paints: Vec<u64> = self.ring.iter().map(|s| s.paint_us).collect();
        totals.sort_unstable();
        shapes.sort_unstable();
        layouts.sort_unstable();
        paints.sort_unstable();

        let pct = |v: &[u64], p: usize| -> u64 {
            let idx = (v.len().saturating_sub(1) * p) / 100;
            v[idx]
        };
        let over_120hz_count = totals
            .iter()
            .filter(|&&t| t > metrics::TARGET_FRAME_BUDGET_US)
            .count();

        FrameStats {
            samples: totals.len(),
            p50_total_us: pct(&totals, 50),
            p95_total_us: pct(&totals, 95),
            p99_total_us: pct(&totals, 99),
            p95_shape_us: pct(&shapes, 95),
            p95_layout_us: pct(&layouts, 95),
            p95_paint_us: pct(&paints, 95),
            over_120hz_count,
        }
    }
}

/// Computes a fast 64-bit hash over a slice of any `Hash` items (e.g. style/decoration runs).
#[must_use]
pub fn hash_style_runs<T: Hash>(items: &[T]) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    items.hash(&mut hasher);
    hasher.finish()
}
