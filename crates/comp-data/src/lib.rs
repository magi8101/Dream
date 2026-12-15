#![forbid(unsafe_code)]

//! Pure-Rust, zero-`cc` structured JSON / TOML tree inspector and Hex dump viewer for Dream,
//! powered by [`serde_json`] and [`toml`].

use serde_json::Value;

/// Maximum flattened tree rows produced for live structured preview.
pub const MAX_TREE_PREVIEW_ROWS: usize = 2_000;

/// Semantic value kind for syntax-colored tree rendering.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DataKind {
    Object,
    Array,
    String,
    Number,
    Bool,
    Null,
}

/// One flattened row of a parsed JSON or TOML tree ready for virtualized GUI rendering.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DataRow {
    pub depth: usize,
    pub key: Option<String>,
    pub value_preview: String,
    pub kind: DataKind,
}

/// Parses `input` as JSON and flattens it into color-coded [`DataRow`]s.
pub fn parse_json_tree(input: &str) -> Result<(Vec<DataRow>, bool), String> {
    let val: Value = serde_json::from_str(input).map_err(|e| format!("Invalid JSON: {e}"))?;
    let mut rows = Vec::new();
    let mut truncated = false;
    flatten_json(&val, None, 0, &mut rows, &mut truncated);
    Ok((rows, truncated))
}

/// Parses `input` as TOML (e.g. `Cargo.toml`) and flattens it into color-coded [`DataRow`]s.
pub fn parse_toml_tree(input: &str) -> Result<(Vec<DataRow>, bool), String> {
    let val: toml::Value = toml::from_str(input).map_err(|e| format!("Invalid TOML: {e}"))?;
    let json_val =
        serde_json::to_value(val).map_err(|e| format!("TOML conversion error: {e}"))?;
    let mut rows = Vec::new();
    let mut truncated = false;
    flatten_json(&json_val, None, 0, &mut rows, &mut truncated);
    Ok((rows, truncated))
}

fn flatten_json(
    val: &Value,
    key: Option<String>,
    depth: usize,
    rows: &mut Vec<DataRow>,
    truncated: &mut bool,
) {
    if rows.len() >= MAX_TREE_PREVIEW_ROWS {
        *truncated = true;
        return;
    }
    match val {
        Value::Object(map) => {
            rows.push(DataRow {
                depth,
                key,
                value_preview: format!("{{ {} keys }}", map.len()),
                kind: DataKind::Object,
            });
            for (k, v) in map {
                flatten_json(v, Some(k.clone()), depth + 1, rows, truncated);
                if *truncated {
                    break;
                }
            }
        }
        Value::Array(arr) => {
            rows.push(DataRow {
                depth,
                key,
                value_preview: format!("[ {} items ]", arr.len()),
                kind: DataKind::Array,
            });
            for (idx, v) in arr.iter().enumerate() {
                flatten_json(v, Some(format!("[{idx}]")), depth + 1, rows, truncated);
                if *truncated {
                    break;
                }
            }
        }
        Value::String(s) => {
            let preview = if s.chars().count() > 120 {
                let head: String = s.chars().take(119).collect();
                format!("\"{head}…\"")
            } else {
                format!("\"{s}\"")
            };
            rows.push(DataRow {
                depth,
                key,
                value_preview: preview,
                kind: DataKind::String,
            });
        }
        Value::Number(n) => rows.push(DataRow {
            depth,
            key,
            value_preview: n.to_string(),
            kind: DataKind::Number,
        }),
        Value::Bool(b) => rows.push(DataRow {
            depth,
            key,
            value_preview: b.to_string(),
            kind: DataKind::Bool,
        }),
        Value::Null => rows.push(DataRow {
            depth,
            key,
            value_preview: "null".to_owned(),
            kind: DataKind::Null,
        }),
    }
}

/// One 16-byte formatted Hex + ASCII dump row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HexRow {
    pub offset: usize,
    pub hex_bytes: String,
    pub ascii: String,
}

/// Formats `bytes` starting at document offset `base_offset` into 16-byte [`HexRow`]s.
#[must_use]
pub fn format_hex_rows(base_offset: usize, bytes: &[u8]) -> Vec<HexRow> {
    let mut rows = Vec::with_capacity(bytes.len().div_ceil(16));
    for (i, chunk) in bytes.chunks(16).enumerate() {
        let mut hex = String::with_capacity(49);
        let mut ascii = String::with_capacity(16);
        for (j, &b) in chunk.iter().enumerate() {
            if j == 8 {
                hex.push(' ');
            }
            hex.push_str(&format!("{b:02X} "));
            ascii.push(if (0x20..=0x7E).contains(&b) {
                b as char
            } else {
                '.'
            });
        }
        rows.push(HexRow {
            offset: base_offset.saturating_add(i * 16),
            hex_bytes: hex,
            ascii,
        });
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_json_and_toml_trees_and_formats_hex() {
        let (rows, trunc) =
            parse_json_tree(r#"{"name":"Dream","fast":true,"ports":[80,443]}"#).unwrap();
        assert!(!trunc);
        assert_eq!(rows[0].kind, DataKind::Object);
        assert!(rows.iter().any(|r| r.key.as_deref() == Some("name") && r.kind == DataKind::String));

        let (trows, _) = parse_toml_tree("[package]\nname = \"dream\"\nversion = \"0.5.0\"").unwrap();
        assert!(trows.iter().any(|r| r.key.as_deref() == Some("package") && r.kind == DataKind::Object));

        let hex = format_hex_rows(0, b"Hello\x00World!");
        assert_eq!(hex.len(), 1);
        assert_eq!(hex[0].ascii, "Hello.World!");
    }
}
