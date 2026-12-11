#![forbid(unsafe_code)]

//! Raw-byte, encoding-aware editing buffer with lossless line patching,
//! UTF-8/UTF-16 indexing, tracked marks, O(1) snapshot creation (copy-on-write
//! on subsequent edits), unified undo/redo DAG, and crash recovery journal.

pub mod charset;
pub mod hash;
pub mod history;
pub mod line_index;
pub mod marks;
#[cfg(not(target_arch = "wasm32"))]
pub mod recovery;

pub use charset::{
    BufferError, CharsetId, Editability, LineEnding, SOFT_HEAP_WARN_BYTES, TIER_A_MAX_BYTES,
    decode_bytes_lossless, detect_charset_and_editability, detect_line_ending, encode_str_lossless,
};
pub use history::{BufferRev, ByteEdit, CaretSnapshot, History};
pub use line_index::LineIndex;
pub use marks::{Bias, MarkId, MarkStore};

use serde::{Deserialize, Serialize};
use std::ops::Range;
use std::sync::Arc;

#[cfg(not(target_arch = "wasm32"))]
use std::io;
#[cfg(not(target_arch = "wasm32"))]
use std::path::Path;

/// Content fingerprint used to distinguish real external disk modifications from
/// no-op file-watcher events.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct DiskFingerprint {
    pub len: u64,
    pub sha256: [u8; 32],
}

impl DiskFingerprint {
    #[must_use]
    pub fn from_bytes(bytes: &[u8]) -> Self {
        Self {
            len: bytes.len() as u64,
            sha256: hash::sha256(bytes),
        }
    }
}

/// Immutable, thread-safe (`Send + Sync`) snapshot of buffer bytes at a specific revision.
///
/// Created in **O(1)** via `Arc::clone`; subsequent edits to the source [`EditBuffer`]
/// trigger copy-on-write (`Arc::make_mut`) without affecting live snapshots.
#[derive(Debug, Clone)]
pub struct BufferSnapshot {
    bytes: Arc<Vec<u8>>,
    rev: BufferRev,
}

impl BufferSnapshot {
    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.bytes.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.bytes.is_empty()
    }

    #[must_use]
    pub const fn rev(&self) -> BufferRev {
        self.rev
    }

    /// Returns the underlying `Arc` pointer for testing O(1) sharing / CoW isolation.
    #[must_use]
    pub fn as_ptr(&self) -> *const u8 {
        self.bytes.as_ptr()
    }
}

/// Raw-byte, encoding-aware editing buffer.
#[derive(Debug, Clone)]
pub struct EditBuffer {
    bytes: Arc<Vec<u8>>,
    charset: CharsetId,
    line_ending: LineEnding,
    editability: Editability,
    line_index: LineIndex,
    marks: MarkStore,
    history: History,
    rev: BufferRev,
    disk_fingerprint: Option<DiskFingerprint>,
}

impl EditBuffer {
    /// Creates an in-memory buffer from `raw` bytes, auto-detecting charset,
    /// editability, and line endings.
    #[must_use]
    pub fn from_bytes(raw: &[u8]) -> Self {
        let (charset, editability) = detect_charset_and_editability(raw);
        let line_ending = if editability == Editability::EditableText {
            decode_bytes_lossless(charset, raw)
                .map(|s| detect_line_ending(&s))
                .unwrap_or(LineEnding::Lf)
        } else {
            LineEnding::Lf
        };
        let line_index = LineIndex::build(raw);
        Self {
            bytes: Arc::new(raw.to_vec()),
            charset,
            line_ending,
            editability,
            line_index,
            marks: MarkStore::default(),
            history: History::new(),
            rev: BufferRev(0),
            disk_fingerprint: None,
        }
    }

    /// Loads a file from disk and records its [`DiskFingerprint`].
    #[cfg(not(target_arch = "wasm32"))]
    pub fn load_path(path: &Path) -> io::Result<Self> {
        let raw = std::fs::read(path)?;
        let fp = DiskFingerprint::from_bytes(&raw);
        let mut buf = Self::from_bytes(&raw);
        buf.disk_fingerprint = Some(fp);
        Ok(buf)
    }

    /// Atomically saves the buffer's raw bytes to `path`, updating the save-point
    /// dirty state and [`DiskFingerprint`].
    #[cfg(not(target_arch = "wasm32"))]
    pub fn save_to_path(&mut self, path: &Path) -> io::Result<()> {
        dream_platform::atomic_write_bytes(path, &self.bytes).map_err(|e| match e {
            dream_platform::SaveError::ReadOnlyTarget(p) => io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("read-only target: {}", p.display()),
            ),
            dream_platform::SaveError::InvalidTarget(p) => io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("invalid target: {}", p.display()),
            ),
            dream_platform::SaveError::Io(err) => err,
            other => io::Error::other(other.to_string()),
        })?;
        self.history.mark_saved();
        self.disk_fingerprint = Some(DiskFingerprint::from_bytes(&self.bytes));
        Ok(())
    }

    /// Returns an immutable, `Send + Sync` snapshot in **O(1)** time (`Arc::clone`).
    #[must_use]
    pub fn snapshot(&self) -> BufferSnapshot {
        BufferSnapshot {
            bytes: Arc::clone(&self.bytes),
            rev: self.rev,
        }
    }

    #[must_use]
    pub fn raw_bytes(&self) -> &[u8] {
        &self.bytes
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.bytes.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.bytes.is_empty()
    }

    #[must_use]
    pub const fn charset(&self) -> CharsetId {
        self.charset
    }

    #[must_use]
    pub const fn line_ending(&self) -> LineEnding {
        self.line_ending
    }

    #[must_use]
    pub const fn editability(&self) -> Editability {
        self.editability
    }

    #[must_use]
    pub const fn rev(&self) -> BufferRev {
        self.rev
    }

    #[must_use]
    pub fn is_dirty(&self) -> bool {
        self.history.is_dirty()
    }

    #[must_use]
    pub const fn disk_fingerprint(&self) -> Option<DiskFingerprint> {
        self.disk_fingerprint
    }

    /// Returns the decoded UTF-8 string if the buffer is [`Editability::EditableText`].
    #[must_use]
    pub fn decoded_utf8(&self) -> Option<String> {
        if self.editability != Editability::EditableText {
            return None;
        }
        decode_bytes_lossless(self.charset, &self.bytes).ok()
    }

    /// Returns the number of lines in the buffer (at least 1).
    #[must_use]
    pub fn line_count(&self) -> usize {
        self.line_index.line_count()
    }

    /// Converts a byte offset into `(line, col_utf8_bytes)`.
    #[must_use]
    pub fn byte_to_line_col(&self, byte: usize) -> (usize, usize) {
        self.line_index.byte_to_line_col(&self.bytes, byte)
    }

    /// Converts `(line, col_utf8_bytes)` into a byte offset (floored to a char boundary).
    #[must_use]
    pub fn line_col_to_byte(&self, line: usize, col: usize) -> usize {
        self.line_index.line_col_to_byte(&self.bytes, line, col)
    }

    /// Converts a byte offset into an LSP `(line, col_utf16)` position.
    #[must_use]
    pub fn byte_to_utf16_pos(&self, byte: usize) -> (u32, u32) {
        self.line_index.byte_to_utf16_pos(&self.bytes, byte)
    }

    /// Converts an LSP `(line, col_utf16)` position into a byte offset.
    #[must_use]
    pub fn utf16_pos_to_byte(&self, line: u32, col_utf16: u32) -> usize {
        self.line_index.utf16_pos_to_byte(&self.bytes, line, col_utf16)
    }

    /// Tracks a byte offset with `Left` or `Right` gravity across future edits.
    pub fn track_mark(&mut self, byte: usize, bias: Bias) -> MarkId {
        self.marks.track(byte.min(self.bytes.len()), bias)
    }

    /// Removes a tracked mark.
    pub fn untrack_mark(&mut self, id: MarkId) -> bool {
        self.marks.untrack(id)
    }

    /// Returns the current byte offset of a tracked mark.
    #[must_use]
    pub fn mark_offset(&self, id: MarkId) -> Option<usize> {
        self.marks.offset(id)
    }

    /// Applies an unrecorded raw-byte replacement (used for low-level mutations
    /// and tests; prefer [`Self::commit_transaction`] for undoable edits).
    pub fn replace_raw_bytes(&mut self, range: Range<usize>, inserted: &[u8]) -> ByteEdit {
        let len = self.bytes.len();
        let start = range.start.min(len);
        let end = range.end.min(len).max(start);

        let vec = Arc::make_mut(&mut self.bytes);
        let deleted_bytes: Vec<u8> = vec.splice(start..end, inserted.iter().copied()).collect();
        self.line_index.rebuild(vec);
        self.marks.apply_edit(start..end, inserted.len());
        self.rev = self.rev.next();

        ByteEdit {
            deleted_range: start..end,
            deleted_bytes,
            inserted_bytes: inserted.to_vec(),
        }
    }

    /// Commits a raw-byte replacement onto the unified undo/redo DAG.
    pub fn commit_transaction(
        &mut self,
        range: Range<usize>,
        inserted: &[u8],
        before: CaretSnapshot,
        after: CaretSnapshot,
    ) -> ByteEdit {
        let edit = self.replace_raw_bytes(range, inserted);
        self.history.push(edit.clone(), before, after);
        edit
    }

    /// Undoes the last committed transaction, restoring the previous bytes,
    /// marks, line index, and [`CaretSnapshot`].
    pub fn undo(&mut self) -> Option<CaretSnapshot> {
        let node = self.history.undo()?.clone();
        let inv_range =
            node.edit.deleted_range.start..node.edit.deleted_range.start + node.edit.inserted_bytes.len();
        self.replace_raw_bytes(inv_range, &node.edit.deleted_bytes);
        Some(node.before)
    }

    /// Re-applies the last undone transaction, restoring bytes, marks, line index,
    /// and [`CaretSnapshot`].
    pub fn redo(&mut self) -> Option<CaretSnapshot> {
        let node = self.history.redo()?.clone();
        self.replace_raw_bytes(node.edit.deleted_range.clone(), &node.edit.inserted_bytes);
        Some(node.after)
    }

    /// Patches edited LF-normalized UTF-8 text back into the raw-byte buffer:
    ///
    /// - Untouched lines keep their exact original raw bytes and line endings.
    /// - Modified lines keep their original line ending (`\r\n` vs `\n`).
    /// - Newly inserted lines inherit the preceding line's ending (or the
    ///   buffer's dominant ending when inserted at line 0).
    /// - UTF-8 deltas snap prefix/suffix boundaries to full UTF-8 char boundaries.
    /// - Commits through [`Self::commit_transaction`] so undo/redo and `is_dirty()`
    ///   stay unified.
    pub fn patch_edited_utf8(&mut self, new_utf8: &str) -> Result<ByteEdit, BufferError> {
        if self.editability != Editability::EditableText {
            return Err(BufferError::NotEditableText(self.editability));
        }

        // Fast path: UTF-8 LF-only buffer where new_utf8 has no \r
        let new_raw = if self.charset == CharsetId::Utf8
            && self.line_ending == LineEnding::Lf
            && !new_utf8.contains('\r')
        {
            new_utf8.as_bytes().to_vec()
        } else {
            self.build_patched_raw_bytes(new_utf8)?
        };

        let (deleted_range, inserted) = if self.charset == CharsetId::Utf8 {
            compute_minimal_utf8_delta(&self.bytes, &new_raw)
        } else {
            compute_minimal_byte_delta(&self.bytes, &new_raw)
        };

        if deleted_range.is_empty() && inserted.is_empty() {
            return Ok(ByteEdit {
                deleted_range,
                deleted_bytes: Vec::new(),
                inserted_bytes: Vec::new(),
            });
        }

        let before = CaretSnapshot {
            anchor: deleted_range.start,
            focus: deleted_range.end,
        };
        let after_pos = deleted_range.start + inserted.len();
        let after = CaretSnapshot {
            anchor: after_pos,
            focus: after_pos,
        };

        let edit = self.commit_transaction(deleted_range, &inserted, before, after);
        if let Ok(decoded) = decode_bytes_lossless(self.charset, &self.bytes) {
            self.line_ending = detect_line_ending(&decoded);
        }
        Ok(edit)
    }

    fn build_patched_raw_bytes(&self, new_utf8: &str) -> Result<Vec<u8>, BufferError> {
        let old_decoded = decode_bytes_lossless(self.charset, &self.bytes)?;
        let old_lines = split_lines_with_endings(&old_decoded);
        let new_lines = split_lf_normalized_lines(new_utf8);

        let crlf_count = old_lines.iter().filter(|l| l.ending == "\r\n").count();
        let lf_count = old_lines.iter().filter(|l| l.ending == "\n").count();
        let dominant_ending = if crlf_count >= lf_count && crlf_count > 0 {
            "\r\n"
        } else {
            "\n"
        };

        // Match unchanged prefix and suffix lines first
        let mut prefix = 0usize;
        while prefix < old_lines.len()
            && prefix < new_lines.len()
            && old_lines[prefix].content == new_lines[prefix].content
            && (!old_lines[prefix].ending.is_empty()) == new_lines[prefix].has_newline
        {
            prefix += 1;
        }

        let mut suffix = 0usize;
        while suffix < (old_lines.len() - prefix)
            && suffix < (new_lines.len() - prefix)
            && old_lines[old_lines.len() - 1 - suffix].content
                == new_lines[new_lines.len() - 1 - suffix].content
            && (!old_lines[old_lines.len() - 1 - suffix].ending.is_empty())
                == new_lines[new_lines.len() - 1 - suffix].has_newline
        {
            suffix += 1;
        }

        // For the middle region, compute LCS on line content so insertions/deletions
        // preserve unchanged lines' exact original endings.
        let old_mid = &old_lines[prefix..old_lines.len() - suffix];
        let new_mid = &new_lines[prefix..new_lines.len() - suffix];
        let mid_matches = lcs_line_matches(old_mid, new_mid);

        // Map each new_mid index to an optional matched old_mid index
        let mut new_to_old: Vec<Option<usize>> = vec![None; new_mid.len()];
        let mut old_matched: Vec<bool> = vec![false; old_mid.len()];
        for &(oi, ni) in &mid_matches {
            new_to_old[ni] = Some(oi);
            old_matched[oi] = true;
        }

        // Pair unmatched contiguous runs 1-to-1 so in-place line edits keep their original ending
        let mut o_cursor = 0usize;
        for (ni, slot) in new_to_old.iter_mut().enumerate() {
            if let Some(oi) = *slot {
                o_cursor = oi + 1;
            } else {
                while o_cursor < old_mid.len() && old_matched[o_cursor] {
                    o_cursor += 1;
                }
                // Only pair as a 1-to-1 replacement if an unmatched old line sits before the next anchor
                let next_anchor_old = mid_matches
                    .iter()
                    .find(|&&(_, m_ni)| m_ni > ni)
                    .map_or(old_mid.len(), |&(m_oi, _)| m_oi);
                if o_cursor < next_anchor_old {
                    *slot = Some(o_cursor);
                    old_matched[o_cursor] = true;
                    o_cursor += 1;
                }
            }
        }

        let mut out_text = String::with_capacity(new_utf8.len() + old_lines.len());
        let mut last_ending: Option<&str> = None;

        // 1. Unchanged prefix
        for line in &old_lines[..prefix] {
            out_text.push_str(line.content);
            out_text.push_str(line.ending);
            if !line.ending.is_empty() {
                last_ending = Some(line.ending);
            }
        }

        // 2. Middle region
        for (ni, new_line) in new_mid.iter().enumerate() {
            out_text.push_str(new_line.content);
            if new_line.has_newline {
                let ending = match new_to_old[ni] {
                    Some(oi) if !old_mid[oi].ending.is_empty() => old_mid[oi].ending,
                    _ => last_ending.unwrap_or(dominant_ending),
                };
                out_text.push_str(ending);
                last_ending = Some(ending);
            }
        }

        // 3. Unchanged suffix
        for line in &old_lines[old_lines.len() - suffix..] {
            out_text.push_str(line.content);
            out_text.push_str(line.ending);
        }

        encode_str_lossless(self.charset, &out_text)
    }
}

struct RawLine<'a> {
    content: &'a str,
    ending: &'a str,
}

struct EditedLine<'a> {
    content: &'a str,
    has_newline: bool,
}

fn split_lines_with_endings(s: &str) -> Vec<RawLine<'_>> {
    if s.is_empty() {
        return Vec::new();
    }
    let bytes = s.as_bytes();
    let mut lines = Vec::new();
    let mut start = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'\n' {
            if i > start && bytes[i - 1] == b'\r' {
                lines.push(RawLine {
                    content: &s[start..i - 1],
                    ending: "\r\n",
                });
            } else {
                lines.push(RawLine {
                    content: &s[start..i],
                    ending: "\n",
                });
            }
            start = i + 1;
        }
        i += 1;
    }
    if start < bytes.len() {
        lines.push(RawLine {
            content: &s[start..],
            ending: "",
        });
    }
    lines
}

fn split_lf_normalized_lines(s: &str) -> Vec<EditedLine<'_>> {
    if s.is_empty() {
        return Vec::new();
    }
    let bytes = s.as_bytes();
    let mut lines = Vec::new();
    let mut start = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'\n' {
            let content_end = if i > start && bytes[i - 1] == b'\r' {
                i - 1
            } else {
                i
            };
            lines.push(EditedLine {
                content: &s[start..content_end],
                has_newline: true,
            });
            start = i + 1;
        }
        i += 1;
    }
    if start < bytes.len() {
        lines.push(EditedLine {
            content: &s[start..],
            has_newline: false,
        });
    }
    lines
}

fn lcs_line_matches(old: &[RawLine<'_>], new: &[EditedLine<'_>]) -> Vec<(usize, usize)> {
    let m = old.len();
    let n = new.len();
    if m == 0 || n == 0 {
        return Vec::new();
    }
    // Guard against quadratic blowup on huge diffs
    if m.saturating_mul(n) > 250_000 {
        return Vec::new();
    }
    let mut dp = vec![0u32; (m + 1) * (n + 1)];
    let stride = n + 1;
    for i in (0..m).rev() {
        for j in (0..n).rev() {
            dp[i * stride + j] = if old[i].content == new[j].content {
                dp[(i + 1) * stride + (j + 1)] + 1
            } else {
                dp[(i + 1) * stride + j].max(dp[i * stride + (j + 1)])
            };
        }
    }
    let mut matches = Vec::new();
    let (mut i, mut j) = (0, 0);
    while i < m && j < n {
        if old[i].content == new[j].content {
            matches.push((i, j));
            i += 1;
            j += 1;
        } else if dp[(i + 1) * stride + j] >= dp[i * stride + (j + 1)] {
            i += 1;
        } else {
            j += 1;
        }
    }
    matches
}

fn is_utf8_char_boundary(bytes: &[u8], idx: usize) -> bool {
    if idx == 0 || idx >= bytes.len() {
        return idx == 0 || idx == bytes.len();
    }
    // UTF-8 continuation bytes have the bit pattern 10xxxxxx
    (bytes[idx] & 0xC0) != 0x80
}

fn compute_minimal_byte_delta(old: &[u8], new: &[u8]) -> (Range<usize>, Vec<u8>) {
    let min_len = old.len().min(new.len());
    let mut prefix = 0usize;
    while prefix < min_len && old[prefix] == new[prefix] {
        prefix += 1;
    }
    let max_suffix = (old.len() - prefix).min(new.len() - prefix);
    let mut suffix = 0usize;
    while suffix < max_suffix && old[old.len() - 1 - suffix] == new[new.len() - 1 - suffix] {
        suffix += 1;
    }
    let old_end = old.len() - suffix;
    let new_end = new.len() - suffix;
    (prefix..old_end, new[prefix..new_end].to_vec())
}

fn compute_minimal_utf8_delta(old: &[u8], new: &[u8]) -> (Range<usize>, Vec<u8>) {
    let min_len = old.len().min(new.len());
    let mut prefix = 0usize;
    while prefix < min_len && old[prefix] == new[prefix] {
        prefix += 1;
    }
    let max_suffix = (old.len() - prefix).min(new.len() - prefix);
    let mut suffix = 0usize;
    while suffix < max_suffix && old[old.len() - 1 - suffix] == new[new.len() - 1 - suffix] {
        suffix += 1;
    }

    // Snap prefix backward to a UTF-8 char boundary in both old and new
    while prefix > 0 && (!is_utf8_char_boundary(old, prefix) || !is_utf8_char_boundary(new, prefix))
    {
        prefix -= 1;
    }

    let mut old_end = old.len() - suffix;
    let mut new_end = new.len() - suffix;

    // Snap suffix start forward to a UTF-8 char boundary in both old and new
    while (old_end < old.len() && !is_utf8_char_boundary(old, old_end))
        || (new_end < new.len() && !is_utf8_char_boundary(new, new_end))
    {
        if old_end < old.len() {
            old_end += 1;
        }
        if new_end < new.len() {
            new_end += 1;
        }
    }

    // Ensure non-inverted ranges
    if old_end < prefix {
        old_end = prefix;
    }
    if new_end < prefix {
        new_end = prefix;
    }

    (prefix..old_end, new[prefix..new_end].to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn test_lossless_line_patch_preserves_crlf_and_raw_bytes() {
        // Mixed CRLF + LF rule: unchanged lines keep their own original ending;
        // a newly inserted line inherits the preceding line's ending (or dominant ending if inserted at line 0).
        let raw = b"first line\r\nsecond line\r\nthird line\n";
        let mut buf = EditBuffer::from_bytes(raw);
        assert_eq!(buf.line_ending(), LineEnding::Mixed);
        assert_eq!(buf.editability(), Editability::EditableText);

        buf.patch_edited_utf8(
            "top line\nfirst line\nSECOND LINE\ninserted line\nthird line\n",
        )
        .unwrap();
        assert_eq!(
            buf.raw_bytes(),
            b"top line\r\nfirst line\r\nSECOND LINE\r\ninserted line\r\nthird line\n"
        );

        // Insertion at EOF with no trailing newline keeps EOF without inventing an extra newline
        let mut no_eof_nl = EditBuffer::from_bytes(b"a\r\nb");
        no_eof_nl.patch_edited_utf8("a\nb\nc").unwrap();
        assert_eq!(no_eof_nl.raw_bytes(), b"a\r\nb\r\nc");
    }

    #[test]
    fn test_delta_snaps_to_utf8_char_boundaries() {
        // Prefix-snapping: '🦀' (F0 9F A6 80) -> '🦁' (F0 9F A6 81) share prefix F0 9F A6
        let mut buf = EditBuffer::from_bytes("a🦀b\n".as_bytes());
        let edit = buf.patch_edited_utf8("a🦁b\n").unwrap();
        assert_eq!(edit.deleted_range, 1..5);
        assert_eq!(edit.inserted_bytes, "🦁".as_bytes());

        // Prefix + shared trailing ASCII: 'é' (C3 A9) -> 'ê' (C3 AA) and '€' (E2 82 AC) -> '₽' (E2 82 BD)
        let mut buf2 = EditBuffer::from_bytes("aéb\n".as_bytes());
        let edit2 = buf2.patch_edited_utf8("aêb\n").unwrap();
        assert_eq!(edit2.deleted_range, 1..3);
        assert_eq!(edit2.inserted_bytes, "ê".as_bytes());

        let mut buf3 = EditBuffer::from_bytes("x€y\n".as_bytes());
        let edit3 = buf3.patch_edited_utf8("x₽y\n").unwrap();
        assert_eq!(edit3.deleted_range, 1..4);
        assert_eq!(edit3.inserted_bytes, "₽".as_bytes());

        // Suffix-snapping: 'Ā' (C4 80) -> 'Ȁ' (C8 80) share trailing continuation byte 0x80
        let mut buf4 = EditBuffer::from_bytes("a\u{0100}b\n".as_bytes());
        let edit4 = buf4.patch_edited_utf8("a\u{0200}b\n").unwrap();
        assert_eq!(edit4.deleted_range, 1..3);
        assert_eq!(edit4.inserted_bytes, "\u{0200}".as_bytes());
    }

    #[test]
    fn test_invalid_utf8_flagged_for_hex_or_readonly() {
        let raw = b"header: \x00\xff\xfe\nhello\n";
        let buf = EditBuffer::from_bytes(raw);
        assert_eq!(buf.editability(), Editability::InvalidBytesReadOnlyOrHex);
        assert_eq!(buf.raw_bytes(), raw);
    }

    #[test]
    fn test_utf16_surrogate_pair_and_mark_tracking() {
        let mut buf = EditBuffer::from_bytes("let x = \"🦀\";\nlet y = 1;\n".as_bytes());
        let mark = buf.track_mark(buf.line_col_to_byte(1, 4), Bias::Right);
        let semi = buf.line_col_to_byte(0, 14);
        assert_eq!(buf.byte_to_utf16_pos(semi), (0, 12));
        assert_eq!(buf.utf16_pos_to_byte(0, 12), semi);

        buf.replace_raw_bytes(0..0, b"// top\n");
        assert_eq!(buf.byte_to_line_col(buf.mark_offset(mark).unwrap()), (2, 4));
    }

    #[test]
    fn test_o1_snapshot_cow_isolation() {
        let mut buf = EditBuffer::from_bytes(b"hello world");
        let snap1 = buf.snapshot();
        let snap2 = buf.snapshot();
        // O(1) Arc clone shares identical backing memory pointer
        assert_eq!(snap1.as_ptr(), snap2.as_ptr());
        assert_eq!(snap1.as_ptr(), buf.raw_bytes().as_ptr());

        // Subsequent edit triggers CoW, leaving live snapshots untouched
        buf.commit_transaction(
            6..11,
            b"dream",
            CaretSnapshot { anchor: 6, focus: 11 },
            CaretSnapshot { anchor: 11, focus: 11 },
        );
        assert_eq!(snap1.as_bytes(), b"hello world");
        assert_eq!(buf.raw_bytes(), b"hello dream");
        assert_ne!(snap1.as_ptr(), buf.raw_bytes().as_ptr());
    }

    #[test]
    fn test_undo_redo_save_point_and_recovery_journal_roundtrip_and_cleanup() {
        let dir = tempfile::tempdir().unwrap();
        let mut buf = EditBuffer::from_bytes(b"hello");
        assert!(!buf.is_dirty());

        let c0 = CaretSnapshot { anchor: 5, focus: 5 };
        let c1 = CaretSnapshot { anchor: 11, focus: 11 };
        buf.commit_transaction(5..5, b" world", c0, c1);
        assert!(buf.is_dirty());

        let snap_path = recovery::write_snapshot(dir.path(), "doc-1", None, &buf).unwrap();
        let pending = recovery::scan_pending_recoveries(dir.path()).unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].bytes, b"hello world");

        assert_eq!(buf.undo(), Some(c0));
        assert!(!buf.is_dirty());
        assert_eq!(buf.redo(), Some(c1));
        assert!(buf.is_dirty());

        recovery::clear_snapshot(&snap_path).unwrap();
        assert!(recovery::scan_pending_recoveries(dir.path()).unwrap().is_empty());
    }

    #[derive(Debug, Clone)]
    enum Op {
        Edit { start: usize, len: usize, data: Vec<u8> },
        Undo,
        Redo,
        Snapshot,
    }

    fn arb_op() -> impl Strategy<Value = Op> {
        prop_oneof![
            4 => (0usize..64, 0usize..16, proptest::collection::vec(b'a'..=b'z', 0..16))
                .prop_map(|(start, len, data)| Op::Edit { start, len, data }),
            2 => Just(Op::Undo),
            2 => Just(Op::Redo),
            1 => Just(Op::Snapshot),
        ]
    }

    proptest! {
        #[test]
        fn prop_edit_undo_redo_matches_reference_model(
            initial in proptest::collection::vec(b'a'..=b'z', 0..32),
            ops in proptest::collection::vec(arb_op(), 1..60),
        ) {
            let mut buf = EditBuffer::from_bytes(&initial);
            let mut history: Vec<Vec<u8>> = vec![initial];
            let mut cursor = 0usize;
            let mut saved_snapshots: Vec<(BufferSnapshot, Vec<u8>)> = Vec::new();

            for op in ops {
                match op {
                    Op::Edit { start, len, data } => {
                        let cur = &history[cursor];
                        let s = if cur.is_empty() { 0 } else { start % (cur.len() + 1) };
                        let e = (s + len).min(cur.len());
                        let mut next = cur.clone();
                        next.splice(s..e, data.iter().copied());
                        history.truncate(cursor + 1);
                        history.push(next);
                        cursor += 1;

                        buf.commit_transaction(
                            s..e,
                            &data,
                            CaretSnapshot { anchor: s, focus: e },
                            CaretSnapshot { anchor: s + data.len(), focus: s + data.len() },
                        );
                    }
                    Op::Undo => {
                        if cursor > 0 {
                            cursor -= 1;
                            prop_assert!(buf.undo().is_some());
                        } else {
                            prop_assert!(buf.undo().is_none());
                        }
                    }
                    Op::Redo => {
                        if cursor + 1 < history.len() {
                            cursor += 1;
                            prop_assert!(buf.redo().is_some());
                        } else {
                            prop_assert!(buf.redo().is_none());
                        }
                    }
                    Op::Snapshot => {
                        saved_snapshots.push((buf.snapshot(), history[cursor].clone()));
                    }
                }
                prop_assert_eq!(buf.raw_bytes(), history[cursor].as_slice());
            }

            // Every snapshot taken earlier must still hold its exact bytes
            for (snap, expected) in saved_snapshots {
                prop_assert_eq!(snap.as_bytes(), expected.as_slice());
            }
        }
    }

    #[test]
    fn test_randomized_edit_save_crash_recovery_loses_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let file_path = dir.path().join("work.txt");
        let rec_dir = dir.path().join("recovery");

        let mut buf = EditBuffer::from_bytes(b"start\n");
        buf.save_to_path(&file_path).unwrap();
        assert!(!buf.is_dirty());

        // Deterministic PRNG sequence of edits, periodic saves, and crash-recovery snapshots
        let mut seed: u64 = 0xDEAD_BEEF_CAFE_BABE;
        let mut next_u64 = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };

        for step in 0..50 {
            let pos = (next_u64() as usize) % (buf.len() + 1);
            let del = ((next_u64() as usize) % 5).min(buf.len() - pos);
            let insert = format!("step{step}\n");
            buf.commit_transaction(
                pos..pos + del,
                insert.as_bytes(),
                CaretSnapshot { anchor: pos, focus: pos + del },
                CaretSnapshot { anchor: pos + insert.len(), focus: pos + insert.len() },
            );

            // Autosave recovery snapshot after every edit
            let snap_path =
                recovery::write_snapshot(&rec_dir, "work-doc", Some(&file_path), &buf).unwrap();

            // Periodically flush to disk and clear recovery snapshot
            if step % 15 == 0 {
                buf.save_to_path(&file_path).unwrap();
                recovery::clear_snapshot(&snap_path).unwrap();
            }
        }

        // Simulate abrupt crash while dirty (step 49 was not saved to file_path, only snapshotted)
        assert!(buf.is_dirty());
        let expected_before_crash = buf.raw_bytes().to_vec();
        drop(buf);

        // On restart: scan recovery journal and verify exact byte recovery
        let pending = recovery::scan_pending_recoveries(&rec_dir).unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].doc_id, "work-doc");
        assert_eq!(pending[0].original_path.as_deref(), Some(file_path.as_path()));
        assert_eq!(pending[0].bytes, expected_before_crash);

        // Save recovered buffer and clear snapshot
        let mut recovered = EditBuffer::from_bytes(&pending[0].bytes);
        recovered.save_to_path(&file_path).unwrap();
        recovery::clear_snapshot(&pending[0].snapshot_path).unwrap();

        let on_disk = EditBuffer::load_path(&file_path).unwrap();
        assert_eq!(on_disk.raw_bytes(), expected_before_crash.as_slice());
        assert!(recovery::scan_pending_recoveries(&rec_dir).unwrap().is_empty());
    }
}
