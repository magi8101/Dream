#![forbid(unsafe_code)]

//! Pure-Rust, zero-`cc` streaming RFC 4180 CSV / TSV table reader for Dream,
//! powered by BurntSushi's [`csv`] crate.
//!
//! Designed for `O(viewport)` memory on multi-gigabyte CSVs: pass only the header row and
//! the currently visible viewport lines from `dream-kernel` (`read_lines`), and `comp-csv`
//! produces a structured [`CsvViewport`] with auto-detected delimiter, column widths, and
//! numeric right-alignment hints.

use csv::ReaderBuilder;

/// Maximum columns rendered per row to keep giant malformed rows bounded at 120 Hz.
pub const MAX_VISIBLE_COLUMNS: usize = 128;

/// Maximum characters displayed per cell preview.
pub const MAX_CELL_DISPLAY_CHARS: usize = 96;

/// Parsed visible slice of a CSV/TSV file ready for virtualized table rendering.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CsvViewport {
    pub delimiter: u8,
    pub headers: Vec<String>,
    /// `(1_based_row_number, cells)` for each visible data row.
    pub rows: Vec<(usize, Vec<String>)>,
    /// Suggested column widths in character counts (clamped `6..=36`).
    pub col_char_widths: Vec<usize>,
    /// Heuristic flag per column: `true` if visible non-empty values look numeric.
    pub numeric_cols: Vec<bool>,
}

/// Auto-detects delimiter (`,`, `\t`, `;`, or `|`) from a few sample lines.
#[must_use]
pub fn detect_delimiter(sample_lines: &[&str], filename_hint: Option<&str>) -> u8 {
    if let Some(name) = filename_hint
        && name.to_ascii_lowercase().ends_with(".tsv")
    {
        return b'\t';
    }
    let candidates = *b",\t;|";
    let mut best = b',';
    let mut best_score = 0usize;
    for &delim in &candidates {
        let counts: Vec<usize> = sample_lines
            .iter()
            .filter(|l| !l.trim().is_empty())
            .take(8)
            .map(|l| parse_row(l, delim).len())
            .collect();
        if counts.is_empty() {
            continue;
        }
        let first = counts[0];
        if first <= 1 {
            continue;
        }
        let consistent = counts.iter().filter(|&&c| c == first).count();
        let score = first * 10 + consistent * 50;
        if score > best_score {
            best_score = score;
            best = delim;
        }
    }
    best
}

/// Parses a single RFC 4180 CSV/TSV line into fields using [`csv::ReaderBuilder`].
#[must_use]
pub fn parse_row(line: &str, delimiter: u8) -> Vec<String> {
    let trimmed = line.trim_end_matches(['\r', '\n']);
    if trimmed.is_empty() {
        return Vec::new();
    }
    let mut rdr = ReaderBuilder::new()
        .has_headers(false)
        .flexible(true)
        .delimiter(delimiter)
        .from_reader(trimmed.as_bytes());
    let mut record = csv::StringRecord::new();
    if matches!(rdr.read_record(&mut record), Ok(true)) {
        record
            .iter()
            .take(MAX_VISIBLE_COLUMNS)
            .map(|field| truncate_cell(field.to_owned()))
            .collect()
    } else {
        vec![truncate_cell(trimmed.to_owned())]
    }
}

fn truncate_cell(s: String) -> String {
    if s.chars().count() <= MAX_CELL_DISPLAY_CHARS {
        return s;
    }
    let mut out: String = s.chars().take(MAX_CELL_DISPLAY_CHARS - 1).collect();
    out.push('…');
    out
}

/// Builds a [`CsvViewport`] from line 0 (header) and `visible_data_lines` starting at
/// 1-based `first_data_row_1based`.
#[must_use]
pub fn build_viewport(
    header_line: Option<&str>,
    visible_data_lines: &[String],
    first_data_row_1based: usize,
    filename_hint: Option<&str>,
) -> CsvViewport {
    let mut samples: Vec<&str> = Vec::with_capacity(8);
    if let Some(h) = header_line {
        samples.push(h);
    }
    for l in visible_data_lines.iter().take(7) {
        samples.push(l.as_str());
    }
    let delimiter = detect_delimiter(&samples, filename_hint);

    let mut headers = header_line
        .map(|h| parse_row(h, delimiter))
        .unwrap_or_default();
    let mut rows = Vec::with_capacity(visible_data_lines.len());
    let mut col_count = headers.len();

    for (idx, line) in visible_data_lines.iter().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        let parsed = parse_row(line, delimiter);
        col_count = col_count.max(parsed.len());
        rows.push((first_data_row_1based + idx, parsed));
    }

    while headers.len() < col_count {
        headers.push(format!("Col {}", headers.len() + 1));
    }

    let mut col_char_widths = vec![6usize; col_count];
    let mut numeric_seen = vec![0usize; col_count];
    let mut non_empty_seen = vec![0usize; col_count];

    for (c, h) in headers.iter().enumerate() {
        col_char_widths[c] = col_char_widths[c].max(h.chars().count().min(36));
    }
    for (_, r) in &rows {
        for (c, val) in r.iter().enumerate() {
            if c < col_count {
                let len = val.chars().count();
                col_char_widths[c] = col_char_widths[c].max(len.min(36));
                let t = val.trim();
                if !t.is_empty() {
                    non_empty_seen[c] += 1;
                    if looks_numeric(t) {
                        numeric_seen[c] += 1;
                    }
                }
            }
        }
    }

    let numeric_cols = (0..col_count)
        .map(|c| non_empty_seen[c] > 0 && numeric_seen[c] == non_empty_seen[c])
        .collect();

    CsvViewport {
        delimiter,
        headers,
        rows,
        col_char_widths,
        numeric_cols,
    }
}

fn looks_numeric(s: &str) -> bool {
    let cleaned = s
        .trim_start_matches(['$', '€', '£', '¥'])
        .trim_end_matches('%');
    let without_commas = cleaned.replace(',', "");
    without_commas.parse::<f64>().is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_rfc4180_quotes_and_numeric_columns_via_csv_crate() {
        let header = "id,name,price,note";
        let lines = vec![
            "1,\"Widget, Pro\",$19.99,\"Has \"\"quotes\"\"\"".to_owned(),
            "2,Gadget,42.50,Simple".to_owned(),
        ];
        let vp = build_viewport(Some(header), &lines, 1, Some("sales.csv"));
        assert_eq!(vp.delimiter, b',');
        assert_eq!(vp.headers, vec!["id", "name", "price", "note"]);
        assert_eq!(vp.rows[0].1[1], "Widget, Pro");
        assert_eq!(vp.rows[0].1[3], "Has \"quotes\"");
        assert_eq!(vp.numeric_cols, vec![true, false, true, false]);
    }
}
