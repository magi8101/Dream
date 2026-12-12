use std::ops::Range;

/// Line-start byte index for fast line/column and UTF-16 LSP coordinate lookups.
#[derive(Debug, Clone, Default)]
pub struct LineIndex {
    line_starts: Vec<usize>,
}

impl LineIndex {
    /// Builds a line index from `bytes`.
    #[must_use]
    pub fn build(bytes: &[u8]) -> Self {
        let mut idx = Self::default();
        idx.rebuild(bytes);
        idx
    }

    /// Rebuilds the line-start table in a single linear pass.
    pub fn rebuild(&mut self, bytes: &[u8]) {
        self.line_starts.clear();
        self.line_starts.push(0);
        for (i, &b) in bytes.iter().enumerate() {
            if b == b'\n' {
                self.line_starts.push(i + 1);
            }
        }
    }

    /// Returns the number of lines (at least 1).
    #[must_use]
    pub fn line_count(&self) -> usize {
        self.line_starts.len().max(1)
    }

    /// Returns the byte range of `line` (including its line terminator if any).
    #[must_use]
    pub fn line_range(&self, line: usize, total_len: usize) -> Range<usize> {
        let line = line.min(self.line_starts.len().saturating_sub(1));
        let start = self.line_starts.get(line).copied().unwrap_or(0);
        let end = self
            .line_starts
            .get(line + 1)
            .copied()
            .unwrap_or(total_len)
            .min(total_len);
        start..end
    }

    /// Converts a byte offset into `(line, col_utf8_bytes)`.
    #[must_use]
    pub fn byte_to_line_col(&self, bytes: &[u8], byte: usize) -> (usize, usize) {
        if self.line_starts.is_empty() {
            return (0, byte.min(bytes.len()));
        }
        let clamped = byte.min(bytes.len());
        let line = match self.line_starts.binary_search(&clamped) {
            Ok(i) => i,
            Err(i) => i.saturating_sub(1),
        };
        let line_start = self.line_starts[line];
        (line, clamped - line_start)
    }

    /// Converts `(line, col_utf8_bytes)` into a byte offset, floored to a valid
    /// UTF-8 character boundary when the line is valid UTF-8.
    #[must_use]
    pub fn line_col_to_byte(&self, bytes: &[u8], line: usize, col: usize) -> usize {
        let range = self.line_range(line, bytes.len());
        let mut target = range.start.saturating_add(col).min(range.end);
        if let Ok(line_str) = std::str::from_utf8(&bytes[range.clone()]) {
            let mut rel = target - range.start;
            while rel > 0 && !line_str.is_char_boundary(rel) {
                rel -= 1;
            }
            target = range.start + rel;
        }
        target
    }

    /// Converts a byte offset into an LSP `(line, col_utf16)` position.
    #[must_use]
    pub fn byte_to_utf16_pos(&self, bytes: &[u8], byte: usize) -> (u32, u32) {
        let (line, col_bytes) = self.byte_to_line_col(bytes, byte);
        let line_start = self.line_starts[line];
        let slice = &bytes[line_start..line_start + col_bytes];
        let utf16: usize = match std::str::from_utf8(slice) {
            Ok(s) => s.chars().map(char::len_utf16).sum(),
            Err(_) => String::from_utf8_lossy(slice)
                .chars()
                .map(char::len_utf16)
                .sum(),
        };
        (line as u32, utf16 as u32)
    }

    /// Converts an LSP `(line, col_utf16)` position into a byte offset.
    #[must_use]
    pub fn utf16_pos_to_byte(&self, bytes: &[u8], line: u32, col_utf16: u32) -> usize {
        let range = self.line_range(line as usize, bytes.len());
        let Ok(line_str) = std::str::from_utf8(&bytes[range.clone()]) else {
            return range.start.saturating_add(col_utf16 as usize).min(range.end);
        };
        let mut acc_utf16 = 0u32;
        for (byte_idx, ch) in line_str.char_indices() {
            if acc_utf16 >= col_utf16 {
                return range.start + byte_idx;
            }
            acc_utf16 = acc_utf16.saturating_add(ch.len_utf16() as u32);
        }
        range.end
    }
}
