//! QEmacs-style disk-backed lazy paged storage for files larger than
//! [`EditBuffer::MAX_LOAD_BYTES`](crate::EditBuffer::MAX_LOAD_BYTES) (256 MiB).
//!
//! - Uses shared positional reads (`dream_platform::read_at` — `pread` on Unix,
//!   `seek_read` on Windows) with `#![forbid(unsafe_code)]` and zero `mmap` SIGBUS risk.
//! - Enforces a strict 4 MiB LRU page cache (`64 × 64 KiB` pages) so opening, scrolling,
//!   hex-viewing, and searching multi-hundred-MiB or multi-GiB files cannot OOM.
//! - Builds a lazy sparse line-offset index (1 `u64` checkpoint every 256 lines) on demand
//!   as the user scrolls or jumps forward.

use crate::LineEnding;
use std::fs::File;
use std::io;
use std::path::Path;
use std::sync::{Arc, Mutex};

const PAGE_SIZE: usize = 64 * 1024;
const MAX_CACHED_PAGES: usize = 64; // 64 * 64 KiB = 4 MiB hard cache ceiling
const INITIAL_CHECKPOINT_STRIDE: usize = 256;
const MAX_CHECKPOINTS: usize = 65_536; // 65,536 * 8 B = 512 KiB hard line-index ceiling

struct PagedState {
    /// Bounded LRU cache of `(page_index, page_bytes)` (back = most recently used).
    cache: Vec<(u64, Arc<[u8]>)>,
    /// Byte offset of line `i * checkpoint_stride`. `checkpoints[0] == 0`.
    checkpoints: Vec<u64>,
    /// Current line stride between consecutive entries in `checkpoints` (doubles on thinning).
    checkpoint_stride: usize,
    /// Number of `\n` bytes seen within `0..scanned_bytes`.
    scanned_lines: usize,
    /// High-water mark of bytes scanned for newline checkpoints.
    scanned_bytes: u64,
}

impl PagedState {
    fn record_line(&mut self, next_byte_offset: u64) {
        self.scanned_lines += 1;
        if self.scanned_lines % self.checkpoint_stride == 0 {
            if self.checkpoints.len() >= MAX_CHECKPOINTS {
                // Thin checkpoints in-place (keep even indices) and double stride so
                // line-index memory stays strictly <= 512 KiB even on 10+ GiB files.
                let mut write = 0usize;
                for read in (0..self.checkpoints.len()).step_by(2) {
                    self.checkpoints[write] = self.checkpoints[read];
                    write += 1;
                }
                self.checkpoints.truncate(write);
                self.checkpoint_stride = self.checkpoint_stride.saturating_mul(2);
                if self.scanned_lines % self.checkpoint_stride != 0 {
                    return;
                }
            }
            self.checkpoints.push(next_byte_offset);
        }
    }
}

/// Read-only, disk-backed lazy paged file storage with a hard 4 MiB page cache.
#[derive(Debug)]
pub(crate) struct PagedFile {
    file: File,
    len: u64,
    line_ending: LineEnding,
    state: Mutex<PagedState>,
}

impl std::fmt::Debug for PagedState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PagedState")
            .field("cached_pages", &self.cache.len())
            .field("checkpoints", &self.checkpoints.len())
            .field("scanned_lines", &self.scanned_lines)
            .field("scanned_bytes", &self.scanned_bytes)
            .finish()
    }
}

impl PagedFile {
    /// Opens a regular file on disk in O(1) time by reading only its first 64 KiB page.
    pub(crate) fn open(path: &Path) -> io::Result<Self> {
        let meta = std::fs::metadata(path)?;
        if !meta.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("not a regular file: {}", path.display()),
            ));
        }
        let len = meta.len();
        let file = dream_platform::open_shared_read(path)?;

        let mut state = PagedState {
            cache: Vec::with_capacity(MAX_CACHED_PAGES),
            checkpoints: vec![0],
            checkpoint_stride: INITIAL_CHECKPOINT_STRIDE,
            scanned_lines: 0,
            scanned_bytes: 0,
        };

        // Read page 0 (up to 64 KiB) to sniff line endings and seed initial line checkpoints.
        let first_len = (len as usize).min(PAGE_SIZE);
        let mut first_page = vec![0u8; first_len];
        let filled = dream_platform::read_at_exact_or_eof(&file, 0, &mut first_page)?;
        first_page.truncate(filled);

        let mut lf = 0usize;
        let mut crlf = 0usize;
        for (i, &b) in first_page.iter().enumerate() {
            if b == b'\n' {
                if i > 0 && first_page[i - 1] == b'\r' {
                    crlf += 1;
                } else {
                    lf += 1;
                }
                state.record_line((i + 1) as u64);
            }
        }
        state.scanned_bytes = first_page.len() as u64;
        if !first_page.is_empty() {
            state.cache.push((0, Arc::from(first_page)));
        }

        let line_ending = match (lf, crlf) {
            (0, 0) => LineEnding::Lf,
            (_, 0) => LineEnding::Lf,
            (0, _) => LineEnding::CrLf,
            _ => LineEnding::Mixed,
        };

        Ok(Self {
            file,
            len,
            line_ending,
            state: Mutex::new(state),
        })
    }

    #[inline]
    pub(crate) fn len(&self) -> usize {
        usize::try_from(self.len).unwrap_or(usize::MAX)
    }

    #[inline]
    pub(crate) fn is_empty(&self) -> bool {
        self.len == 0
    }

    #[inline]
    pub(crate) fn line_ending(&self) -> LineEnding {
        self.line_ending
    }

    /// Reads page `page_idx` from the 4 MiB LRU cache or disk via positional `read_at`.
    fn get_page_locked(&self, state: &mut PagedState, page_idx: u64) -> Arc<[u8]> {
        if let Some(pos) = state.cache.iter().position(|(idx, _)| *idx == page_idx) {
            let entry = state.cache.remove(pos);
            let arc = Arc::clone(&entry.1);
            state.cache.push(entry);
            return arc;
        }
        let offset = page_idx.saturating_mul(PAGE_SIZE as u64);
        if offset >= self.len {
            return Arc::from(&[][..]);
        }
        let to_read = ((self.len - offset) as usize).min(PAGE_SIZE);
        let mut buf = vec![0u8; to_read];
        let filled = dream_platform::read_at_exact_or_eof(&self.file, offset, &mut buf).unwrap_or(0);
        buf.truncate(filled);
        let arc: Arc<[u8]> = Arc::from(buf);
        if state.cache.len() >= MAX_CACHED_PAGES {
            state.cache.remove(0);
        }
        state.cache.push((page_idx, Arc::clone(&arc)));
        arc
    }

    /// Copies bytes in `start..end` using the bounded LRU page cache (hard-capped at
    /// 16 MiB per call so a single range read on a multi-GiB file can never OOM).
    pub(crate) fn slice_bytes(&self, start: usize, end: usize) -> Vec<u8> {
        const MAX_SINGLE_SLICE: u64 = 16 * 1024 * 1024;
        let clamped_start = (start as u64).min(self.len);
        let clamped_end = (end as u64)
            .min(self.len)
            .min(clamped_start.saturating_add(MAX_SINGLE_SLICE))
            .max(clamped_start);
        let total = (clamped_end - clamped_start) as usize;
        if total == 0 {
            return Vec::new();
        }
        let mut out = Vec::with_capacity(total);
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let mut cursor = clamped_start;
        while cursor < clamped_end {
            let page_idx = cursor / PAGE_SIZE as u64;
            let in_page = (cursor % PAGE_SIZE as u64) as usize;
            let page = self.get_page_locked(&mut state, page_idx);
            if in_page >= page.len() {
                break;
            }
            let avail = page.len() - in_page;
            let take = avail.min((clamped_end - cursor) as usize);
            out.extend_from_slice(&page[in_page..in_page + take]);
            cursor += take as u64;
        }
        out
    }

    /// Streams forward from `state.scanned_bytes` in 64 KiB chunks (constant 64 KiB RAM)
    /// until either `state.scanned_lines >= target_line` (if `Some`),
    /// `state.scanned_bytes >= target_byte` (if `Some`), EOF, or `max_scan_bytes` is reached.
    fn scan_until_locked(
        &self,
        state: &mut PagedState,
        target_line: Option<usize>,
        target_byte: Option<u64>,
        max_scan_bytes: Option<u64>,
    ) {
        if state.scanned_bytes >= self.len {
            return;
        }
        let mut scratch = vec![0u8; PAGE_SIZE];
        let mut scanned_this_call = 0u64;
        while state.scanned_bytes < self.len {
            if let Some(limit) = max_scan_bytes
                && scanned_this_call >= limit
            {
                break;
            }
            if let Some(tl) = target_line
                && state.scanned_lines >= tl
            {
                break;
            }
            if let Some(tb) = target_byte
                && state.scanned_bytes >= tb
            {
                break;
            }
            let to_read = ((self.len - state.scanned_bytes) as usize).min(PAGE_SIZE);
            let filled = dream_platform::read_at_exact_or_eof(
                &self.file,
                state.scanned_bytes,
                &mut scratch[..to_read],
            )
            .unwrap_or(0);
            if filled == 0 {
                state.scanned_bytes = self.len;
                break;
            }
            let base = state.scanned_bytes;
            for (i, &b) in scratch[..filled].iter().enumerate() {
                if b == b'\n' {
                    state.record_line(base + i as u64 + 1);
                }
            }
            state.scanned_bytes += filled as u64;
            scanned_this_call += filled as u64;
        }
    }

    /// Reads at most `max_bytes` of `line` (stopping at `\n`) and returns
    /// `(line_bytes, ended_with_newline)`.
    ///
    /// Scans forward to `line` on demand (so far jumps like `read_lines(4_000_000, 40)`
    /// succeed in constant RAM), while returning `ended_with_newline = false` if the line
    /// hits `max_bytes` without a newline (so pathological 1 GiB single-line files never
    /// scan past the first 64 KiB on open).
    pub(crate) fn read_line_capped(&self, line: usize, max_bytes: usize) -> Option<(Vec<u8>, bool)> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let start = if line == 0 {
            0
        } else {
            self.scan_until_locked(&mut state, Some(line), None, None);
            if line > state.scanned_lines {
                return None;
            }
            self.line_start_locked(&mut state, line)
        };
        if start >= self.len {
            return None;
        }
        let end = start.saturating_add(max_bytes as u64).min(self.len);
        let mut out = Vec::with_capacity(((end - start) as usize).min(4096));
        let mut cursor = start;
        let mut ended_with_newline = false;
        while cursor < end {
            let page_idx = cursor / PAGE_SIZE as u64;
            let in_page = (cursor % PAGE_SIZE as u64) as usize;
            let page = self.get_page_locked(&mut state, page_idx);
            if in_page >= page.len() {
                break;
            }
            let avail = (page.len() - in_page).min((end - cursor) as usize);
            let slice = &page[in_page..in_page + avail];
            if let Some(nl) = slice.iter().position(|&b| b == b'\n') {
                out.extend_from_slice(&slice[..=nl]);
                ended_with_newline = true;
                break;
            }
            out.extend_from_slice(slice);
            cursor += avail as u64;
        }
        Some((out, ended_with_newline))
    }

    /// Returns the number of known lines (plus 1 sentinel line if unscanned bytes remain
    /// so viewports can scroll forward seamlessly on demand).
    pub(crate) fn line_count(&self) -> usize {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.scanned_bytes < self.len {
            state.scanned_lines.saturating_add(2)
        } else {
            state.scanned_lines.saturating_add(1)
        }
    }

    fn line_start_locked(&self, state: &mut PagedState, line: usize) -> u64 {
        if line == 0 {
            return 0;
        }
        self.scan_until_locked(state, Some(line), None, None);
        if line > state.scanned_lines {
            return self.len;
        }
        let stride = state.checkpoint_stride;
        let cp_idx = (line / stride).min(state.checkpoints.len() - 1);
        let mut cur_line = cp_idx * stride;
        let mut cursor = state.checkpoints[cp_idx];
        while cur_line < line && cursor < self.len {
            let page_idx = cursor / PAGE_SIZE as u64;
            let in_page = (cursor % PAGE_SIZE as u64) as usize;
            let page = self.get_page_locked(state, page_idx);
            if in_page >= page.len() {
                break;
            }
            for (rel, &b) in page[in_page..].iter().enumerate() {
                if b == b'\n' {
                    cur_line += 1;
                    cursor = page_idx * PAGE_SIZE as u64 + (in_page + rel + 1) as u64;
                    if cur_line == line {
                        return cursor;
                    }
                }
            }
            cursor = page_idx * PAGE_SIZE as u64 + page.len() as u64;
        }
        cursor.min(self.len)
    }

    pub(crate) fn line_col_to_byte(&self, line: usize, col: usize) -> usize {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let start = self.line_start_locked(&mut state, line);
        let next = self.line_start_locked(&mut state, line + 1);
        let line_len = next.saturating_sub(start) as usize;
        (start as usize).saturating_add(col.min(line_len)).min(self.len())
    }

    pub(crate) fn byte_to_line_col(&self, byte: usize) -> (usize, usize) {
        let target = (byte as u64).min(self.len);
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        self.scan_until_locked(&mut state, None, Some(target), None);

        let stride = state.checkpoint_stride;
        let cp_idx = match state.checkpoints.binary_search(&target) {
            Ok(i) => return (i * stride, 0),
            Err(i) => i.saturating_sub(1),
        };
        let mut cur_line = cp_idx * stride;
        let mut line_start = state.checkpoints[cp_idx];
        let mut cursor = line_start;
        while cursor < target {
            let page_idx = cursor / PAGE_SIZE as u64;
            let in_page = (cursor % PAGE_SIZE as u64) as usize;
            let page = self.get_page_locked(&mut state, page_idx);
            if in_page >= page.len() {
                break;
            }
            let limit = ((target - cursor) as usize).min(page.len() - in_page);
            for (rel, &b) in page[in_page..in_page + limit].iter().enumerate() {
                if b == b'\n' {
                    cur_line += 1;
                    line_start = cursor + rel as u64 + 1;
                }
            }
            cursor += limit as u64;
        }
        (cur_line, (target - line_start) as usize)
    }

    pub(crate) fn byte_to_utf16_pos(&self, byte: usize) -> (u32, u32) {
        let (line, col_bytes) = self.byte_to_line_col(byte);
        let start = self.line_col_to_byte(line, 0);
        let slice = self.slice_bytes(start, start.saturating_add(col_bytes));
        let text = String::from_utf8_lossy(&slice);
        let utf16_col: usize = text.chars().map(char::len_utf16).sum();
        (line as u32, utf16_col as u32)
    }

    pub(crate) fn utf16_pos_to_byte(&self, line: u32, col_utf16: u32) -> usize {
        let start = self.line_col_to_byte(line as usize, 0);
        let end = self.line_col_to_byte(line as usize + 1, 0);
        // Bound single-line UTF-16 scan to 1 MiB to avoid pathological single-line OOM.
        let capped_end = end.min(start.saturating_add(1024 * 1024));
        let slice = self.slice_bytes(start, capped_end);
        let text = String::from_utf8_lossy(&slice);
        let mut acc = 0u32;
        for (byte_idx, ch) in text.char_indices() {
            if acc >= col_utf16 {
                return start + byte_idx;
            }
            acc += ch.len_utf16() as u32;
        }
        start + slice.len()
    }

    /// Streams 64 KiB chunks directly from disk (constant ~64 KiB RAM) to find `needle`.
    pub(crate) fn find_bytes(&self, start_offset: usize, needle: &[u8], wrap: bool) -> Option<usize> {
        if needle.is_empty() || needle.len() as u64 > self.len {
            return None;
        }
        let start = (start_offset as u64).min(self.len);
        if let Some(pos) = self.scan_find_range(start, self.len, needle) {
            return Some(pos);
        }
        if wrap && start > 0 {
            let wrap_end = start
                .saturating_add(needle.len().saturating_sub(1) as u64)
                .min(self.len);
            return self.scan_find_range(0, wrap_end, needle);
        }
        None
    }

    fn scan_find_range(&self, start: u64, end: u64, needle: &[u8]) -> Option<usize> {
        let nlen = needle.len();
        if end.saturating_sub(start) < nlen as u64 {
            return None;
        }
        let overlap = nlen.saturating_sub(1);
        let chunk_cap = PAGE_SIZE.max(nlen);
        let mut buf = vec![0u8; overlap + chunk_cap];
        let mut carry = 0usize;
        let mut cursor = start;
        let first = needle[0];

        while cursor < end {
            let to_read = ((end - cursor) as usize).min(chunk_cap);
            let filled = dream_platform::read_at_exact_or_eof(
                &self.file,
                cursor,
                &mut buf[carry..carry + to_read],
            )
            .unwrap_or(0);
            if filled == 0 {
                break;
            }
            let total = carry + filled;
            let hay = &buf[..total];
            let base_offset = cursor - carry as u64;
            let mut pos = 0usize;
            while pos + nlen <= hay.len() {
                let Some(rel) = hay[pos..=hay.len() - nlen].iter().position(|&b| b == first) else {
                    break;
                };
                let idx = pos + rel;
                if &hay[idx..idx + nlen] == needle {
                    return usize::try_from(base_offset + idx as u64).ok();
                }
                pos = idx + 1;
            }
            cursor += filled as u64;
            if overlap > 0 {
                let keep = overlap.min(total);
                buf.copy_within(total - keep..total, 0);
                carry = keep;
            }
        }
        None
    }
}
