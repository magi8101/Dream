//! Fast UTF-16 `(line, col_utf16)` to byte-offset mapping over immutable buffer
//! snapshots (`Arc<[u8]>`) for off-thread LSP diagnostic and semantic-token workers.

/// Pre-indexed line start byte offsets enabling O(1) line lookup + O(col) UTF-16
/// mapping across thousands of diagnostics or semantic tokens without O(D * N) scans.
pub struct LineOffsetIndex {
    starts: Vec<usize>,
}

impl LineOffsetIndex {
    /// Builds a line-start index in a single O(N) pass over `bytes`.
    #[must_use]
    pub fn build(bytes: &[u8]) -> Self {
        let mut starts = vec![0usize];
        for (idx, &b) in bytes.iter().enumerate() {
            if b == b'\n' {
                starts.push(idx + 1);
            }
        }
        Self { starts }
    }

    /// Maps a 0-based LSP `(line, col_utf16)` position to a byte offset in O(1 + col).
    #[must_use]
    pub fn utf16_pos_to_byte(
        &self,
        bytes: &[u8],
        target_line: u32,
        target_col_utf16: u32,
    ) -> usize {
        let line_idx = target_line as usize;
        let Some(&line_start) = self.starts.get(line_idx) else {
            return bytes.len();
        };
        let line_end = self
            .starts
            .get(line_idx + 1)
            .map(|&next_start| next_start.saturating_sub(1))
            .unwrap_or(bytes.len());
        map_col_on_line(bytes, line_start, line_end, target_col_utf16)
    }
}

/// Converts a 0-based LSP `(line, col_utf16)` position into a byte offset inside `bytes`.
///
/// Handles multi-byte UTF-8 characters and UTF-16 surrogate pairs (e.g. emoji)
/// accurately, clamping mid-surrogate columns to the character start boundary.
#[must_use]
pub fn utf16_pos_to_byte(bytes: &[u8], target_line: u32, target_col_utf16: u32) -> usize {
    let mut line = 0u32;
    let mut line_start = 0usize;

    if target_line > 0 {
        for (idx, &b) in bytes.iter().enumerate() {
            if b == b'\n' {
                line += 1;
                line_start = idx + 1;
                if line == target_line {
                    break;
                }
            }
        }
        if line < target_line {
            return bytes.len();
        }
    }

    let line_end = bytes[line_start..]
        .iter()
        .position(|&b| b == b'\n')
        .map_or(bytes.len(), |rel| line_start + rel);
    map_col_on_line(bytes, line_start, line_end, target_col_utf16)
}

fn map_col_on_line(
    bytes: &[u8],
    line_start: usize,
    line_end: usize,
    target_col_utf16: u32,
) -> usize {
    let line_slice = &bytes[line_start..line_end];
    let Ok(text) = std::str::from_utf8(line_slice) else {
        return (line_start + target_col_utf16 as usize).min(line_end);
    };

    let mut utf16_units = 0u32;
    for (byte_rel, ch) in text.char_indices() {
        let ch_units = ch.len_utf16() as u32;
        if utf16_units >= target_col_utf16 || utf16_units.saturating_add(ch_units) > target_col_utf16
        {
            // Clamp mid-surrogate UTF-16 columns cleanly to the char start boundary
            return line_start + byte_rel;
        }
        utf16_units = utf16_units.saturating_add(ch_units);
    }
    line_end
}
