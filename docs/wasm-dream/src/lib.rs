//! Live WebAssembly (`wasm32-unknown-unknown`) runtime for Dream's documentation site.
//!
//! Runs the real pure-Rust `dream-sdk` (`Kernel` + `ByteRope` + undo/redo + O(1) snapshots +
//! `find_bytes` + raw-byte safety) together with `comp-markdown` (`pulldown-cmark`), `comp-csv`
//! (`csv`), and `comp-data` (16-byte Hex) directly in the visitor's browser.

use comp_markdown::{Block, Inline};
use dream_sdk::prelude::*;
use serde::Serialize;
use std::collections::HashMap;
use wasm_bindgen::prelude::*;

const INITIAL_README: &str = "\
# Scratchpad (dream-kernel in WebAssembly)

Every keystroke here calls real `Kernel::apply_edit` in Rust (`wasm32`), and this preview is parsed live by `comp-markdown` (`pulldown-cmark`).

- Press **Undo** / **Redo** to drive real `ByteRope` history
- Click **O(1) Snapshot** to clone the B-tree root (`Arc::clone`)
- Switch to `large_8mb.log` to generate a real 8 MiB `ByteRope` in WASM

```rust
let mut kernel = Kernel::new();
let id = kernel.open_buffer(BufferSource::from_bytes(\"doc.md\", b\"# Dream\\n\"))?;
```";

const INITIAL_CSV: &str = "\
workload,dream_ms,vim_ms,dream_rss_mb,vim_rss_mb
Empty startup,1.02,1.93,3.86,6.69
Open 1 MB,2.97,3.24,5.10,8.20
Open 10 MB,14.00,14.90,16.40,21.10
Open 50 MB,64.10,67.60,59.20,74.50
Open 100 MB (paged),1.33,137.00,4.15,122.40
Open 1 GB (paged),1.30,1396.00,4.15,1192.00
Search 1 GB EOF,644.00,2714.00,8.84,1192.00
Scroll 100 pages,2.86,5.70,24.80,33.10
Save 50 MB (atomic),61.30,106.00,59.20,102.40
Save 1 MB (Vim wins),5.77,4.89,5.10,8.20
";

const INITIAL_CODE: &str = "\
use dream_sdk::prelude::*;

fn main() -> Result<(), KernelError> {
    let mut kernel = Kernel::new();
    let id = kernel.open_buffer(BufferSource::from_bytes(
        \"hello.rs\",
        b\"fn main() {}\\n\",
    ))?;

    // O(log N) edit on the UI thread (zero async overhead)
    kernel.apply_edit(id, EditOp::ReplaceBytes {
        range: 10..11,
        bytes: b\" println!(\\\"dream\\\"); \".to_vec(),
    })?;
    assert!(kernel.buffer_info(id)?.is_dirty);

    kernel.undo(id)?;
    assert!(!kernel.buffer_info(id)?.is_dirty);
    Ok(())
}
";

const INITIAL_BINARY: &[u8] = b"\x7fELF\x02\x01\x01\x00DREAM-v0.5.7\x00\xff\xfe\x00raw-bytes-safe\x00\xde\xad\xbe\xefzero-U+FFFD-corruption!\x00\x01\x02\x03\x04\x05\x06\x07\x08";

const INITIAL_LARGE_PLACEHOLDER: &str = "\
2026-12-17T08:00:00Z [INFO] Click 'Generate 8 MiB Buffer in WASM' above to populate a real 8 MiB ByteRope inside dream-kernel.
2026-12-17T08:00:01Z [INFO] Every line read, mid-file edit, O(1) snapshot, and EOF search runs directly in WebAssembly.
";

#[derive(Serialize)]
struct JsBufferInfo {
    name: String,
    rev: u64,
    byte_len: usize,
    line_count: usize,
    is_dirty: bool,
    editability: String,
    line_ending: String,
    snapshot_count: usize,
}

#[derive(Serialize)]
struct JsFindResult {
    query: String,
    count: usize,
    first_offset: Option<usize>,
    first_line: Option<usize>,
    match_lines: Vec<usize>,
}

#[derive(Serialize)]
struct JsCsvViewport {
    delimiter: String,
    headers: Vec<String>,
    rows: Vec<(usize, Vec<String>)>,
    numeric_cols: Vec<bool>,
}

#[derive(Serialize)]
struct JsHexRow {
    offset: String,
    hex_bytes: String,
    ascii: String,
}

#[derive(Serialize)]
struct JsLineRow {
    line_no: usize,
    text: String,
}

#[derive(Serialize)]
struct JsStressSummary {
    byte_len: usize,
    line_count: usize,
    snapshot_rev: u64,
    eof_needle_offset: Option<usize>,
}

#[wasm_bindgen]
pub struct DreamWasm {
    kernel: Kernel,
    buffers: HashMap<String, BufferId>,
    snapshots: HashMap<String, Vec<KernelSnapshot>>,
}

#[wasm_bindgen]
impl DreamWasm {
    #[wasm_bindgen(constructor)]
    pub fn new() -> Result<DreamWasm, JsValue> {
        let mut kernel = Kernel::new();
        let mut buffers = HashMap::new();

        let entries: [(&str, &str, &[u8]); 5] = [
            ("readme", "README.md", INITIAL_README.as_bytes()),
            ("large", "large_8mb.log", INITIAL_LARGE_PLACEHOLDER.as_bytes()),
            ("csv", "metrics.csv", INITIAL_CSV.as_bytes()),
            ("hex", "binary.bin", INITIAL_BINARY),
            ("code", "main.rs", INITIAL_CODE.as_bytes()),
        ];

        for (key, name, bytes) in entries {
            let id = kernel
                .open_buffer(BufferSource::from_bytes(name, bytes))
                .map_err(|e| JsValue::from_str(&e.to_string()))?;
            buffers.insert(key.to_owned(), id);
        }

        Ok(Self {
            kernel,
            buffers,
            snapshots: HashMap::new(),
        })
    }

    pub fn version_banner(&self) -> String {
        let (km, kn, kp) = KERNEL_API_VERSION;
        let (sm, sn, sp) = SDK_API_VERSION;
        format!("dream-sdk {sm}.{sn}.{sp} · dream-kernel ABI {km}.{kn}.{kp} (wasm32)")
    }

    pub fn get_text(&self, key: &str) -> String {
        let Some(&id) = self.buffers.get(key) else {
            return String::new();
        };
        let Ok(info) = self.kernel.buffer_info(id) else {
            return String::new();
        };
        let cap = info.byte_len.min(512 * 1024);
        match self.kernel.read_bytes(id, None, 0..cap) {
            Ok(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
            Err(_) => String::new(),
        }
    }

    pub fn get_info_json(&self, key: &str) -> String {
        let Some(&id) = self.buffers.get(key) else {
            return "{}".to_owned();
        };
        let Ok(info) = self.kernel.buffer_info(id) else {
            return "{}".to_owned();
        };
        let out = JsBufferInfo {
            name: info.name,
            rev: info.rev.0,
            byte_len: info.byte_len,
            line_count: info.line_count,
            is_dirty: info.is_dirty,
            editability: format!("{:?}", info.editability),
            line_ending: format!("{:?}", info.line_ending),
            snapshot_count: self.snapshots.get(key).map_or(0, Vec::len),
        };
        serde_json::to_string(&out).unwrap_or_else(|_| "{}".to_owned())
    }

    /// Computes minimal byte diff against the current `ByteRope` and applies a real
    /// `Kernel::apply_edit(EditOp::ReplaceBytes)` so Undo/Redo tracks edits cleanly.
    pub fn replace_all(&mut self, key: &str, new_text: &str) -> String {
        let Some(&id) = self.buffers.get(key) else {
            return "{}".to_owned();
        };
        let Ok(info) = self.kernel.buffer_info(id) else {
            return "{}".to_owned();
        };
        let Ok(old_bytes) = self.kernel.read_bytes(id, None, 0..info.byte_len) else {
            return "{}".to_owned();
        };
        let new_bytes = new_text.as_bytes();
        if old_bytes == new_bytes {
            return self.get_info_json(key);
        }

        // Minimal common prefix & suffix for compact undo deltas
        let prefix = old_bytes
            .iter()
            .zip(new_bytes.iter())
            .take_while(|(a, b)| a == b)
            .count();
        let old_rem = &old_bytes[prefix..];
        let new_rem = &new_bytes[prefix..];
        let suffix = old_rem
            .iter()
            .rev()
            .zip(new_rem.iter().rev())
            .take_while(|(a, b)| a == b)
            .count();

        let old_end = old_bytes.len() - suffix;
        let new_end = new_bytes.len() - suffix;
        let _ = self.kernel.apply_edit(
            id,
            EditOp::ReplaceBytes {
                range: prefix..old_end,
                bytes: new_bytes[prefix..new_end].to_vec(),
            },
        );
        self.get_info_json(key)
    }

    pub fn undo(&mut self, key: &str) -> String {
        if let Some(&id) = self.buffers.get(key) {
            let _ = self.kernel.undo(id);
        }
        self.get_info_json(key)
    }

    pub fn redo(&mut self, key: &str) -> String {
        if let Some(&id) = self.buffers.get(key) {
            let _ = self.kernel.redo(id);
        }
        self.get_info_json(key)
    }

    pub fn take_snapshot(&mut self, key: &str) -> String {
        if let Some(&id) = self.buffers.get(key)
            && let Ok(snap) = self.kernel.snapshot_buffer(id)
        {
            let entry = self.snapshots.entry(key.to_owned()).or_default();
            if entry.len() >= 32 {
                entry.remove(0);
            }
            entry.push(snap);
        }
        self.get_info_json(key)
    }

    /// Searches the real `ByteRope` via `Kernel::find_bytes` and returns matching offsets/lines.
    pub fn find_all_json(&self, key: &str, needle: &str) -> String {
        let Some(&id) = self.buffers.get(key) else {
            return "{}".to_owned();
        };
        if needle.is_empty() {
            return serde_json::to_string(&JsFindResult {
                query: String::new(),
                count: 0,
                first_offset: None,
                first_line: None,
                match_lines: Vec::new(),
            })
            .unwrap_or_default();
        }
        let needle_bytes = needle.as_bytes();
        let mut offset = 0usize;
        let mut count = 0usize;
        let mut first_offset = None;
        let mut first_line = None;
        let mut match_lines = Vec::new();

        while let Ok(Some(pos)) = self.kernel.find_bytes(id, offset, needle_bytes, false) {
            count += 1;
            if first_offset.is_none() {
                first_offset = Some(pos);
            }
            if let Ok(tp) = self
                .kernel
                .byte_to_pos(id, pos, PositionEncoding::Utf8Bytes)
            {
                let ln = tp.line as usize + 1;
                if first_line.is_none() {
                    first_line = Some(ln);
                }
                if match_lines.len() < 128 && match_lines.last().copied() != Some(ln) {
                    match_lines.push(ln);
                }
            }
            offset = pos.saturating_add(needle_bytes.len().max(1));
            if count >= 2_000 {
                break;
            }
        }

        serde_json::to_string(&JsFindResult {
            query: needle.to_owned(),
            count,
            first_offset,
            first_line,
            match_lines,
        })
        .unwrap_or_default()
    }

    /// Parses the live Markdown buffer through real `comp-markdown` (`pulldown-cmark`).
    pub fn render_markdown_html(&self, key: &str) -> String {
        let text = self.get_text(key);
        let doc = comp_markdown::parse(&text);
        let mut html = String::with_capacity(text.len() + 256);
        for block in &doc.blocks {
            render_block(&mut html, block);
        }
        html
    }

    /// Parses visible CSV rows from `Kernel::read_lines` through real `comp-csv`.
    pub fn render_csv_json(&self, key: &str, start_row: usize, limit: usize) -> String {
        let Some(&id) = self.buffers.get(key) else {
            return "{}".to_owned();
        };
        let header = self
            .kernel
            .read_lines(id, None, 0, 1)
            .ok()
            .and_then(|mut v| v.pop())
            .map(line_text_to_string);
        let data_lines: Vec<String> = self
            .kernel
            .read_lines(id, None, start_row.saturating_add(1), limit.max(1))
            .unwrap_or_default()
            .into_iter()
            .map(line_text_to_string)
            .collect();
        let vp = comp_csv::build_viewport(
            header.as_deref(),
            &data_lines,
            start_row.saturating_add(1),
            Some("metrics.csv"),
        );
        let out = JsCsvViewport {
            delimiter: (vp.delimiter as char).to_string(),
            headers: vp.headers,
            rows: vp.rows,
            numeric_cols: vp.numeric_cols,
        };
        serde_json::to_string(&out).unwrap_or_else(|_| "{}".to_owned())
    }

    /// Formats raw bytes from `Kernel::read_bytes` through real `comp-data::format_hex_rows`.
    pub fn render_hex_json(&self, key: &str) -> String {
        let Some(&id) = self.buffers.get(key) else {
            return "[]".to_owned();
        };
        let Ok(info) = self.kernel.buffer_info(id) else {
            return "[]".to_owned();
        };
        let bytes = self
            .kernel
            .read_bytes(id, None, 0..info.byte_len.min(4096))
            .unwrap_or_default();
        let rows: Vec<JsHexRow> = comp_data::format_hex_rows(0, &bytes)
            .into_iter()
            .map(|r| JsHexRow {
                offset: format!("{:08x}", r.offset),
                hex_bytes: r.hex_bytes,
                ascii: r.ascii,
            })
            .collect();
        serde_json::to_string(&rows).unwrap_or_else(|_| "[]".to_owned())
    }

    /// Reads exact lines from the real `ByteRope` via `Kernel::read_lines`.
    pub fn read_lines_json(&self, key: &str, start_line_0based: usize, count: usize) -> String {
        let Some(&id) = self.buffers.get(key) else {
            return "[]".to_owned();
        };
        let lines = self
            .kernel
            .read_lines(id, None, start_line_0based, count.min(64))
            .unwrap_or_default();
        let rows: Vec<JsLineRow> = lines
            .into_iter()
            .enumerate()
            .map(|(i, l)| JsLineRow {
                line_no: start_line_0based + i + 1,
                text: line_text_to_string(l)
                    .trim_end_matches(['\r', '\n'])
                    .to_owned(),
            })
            .collect();
        serde_json::to_string(&rows).unwrap_or_else(|_| "[]".to_owned())
    }

    /// Generates a real multi-MiB log buffer inside `dream-kernel`'s `ByteRope` in WASM,
    /// applies a mid-file `O(log N)` edit, takes an `O(1)` snapshot, and searches to EOF.
    pub fn generate_large_buffer(&mut self, megabytes: usize) -> String {
        let target_bytes = megabytes.clamp(1, 16) * 1024 * 1024;
        let mut data = Vec::with_capacity(target_bytes + 256);
        let levels = ["INFO", "INFO", "WARN", "DEBUG", "INFO"];
        let mut line_no = 1usize;
        while data.len() < target_bytes {
            let lvl = levels[line_no % levels.len()];
            let line = format!(
                "2026-12-17T08:{:02}:{:02}Z [{lvl}] shard={} req={} latency={:.1}ms bytes=4096\n",
                (line_no / 60) % 60,
                line_no % 60,
                line_no % 16,
                line_no,
                ((line_no * 17) % 94) as f32 / 10.0
            );
            data.extend_from_slice(line.as_bytes());
            line_no += 1;
        }
        data.extend_from_slice(b"2026-12-17T08:59:59Z [INFO] DREAM_EOF_NEEDLE_VERIFIED\n");

        if let Some(old_id) = self.buffers.remove("large") {
            let _ = self.kernel.close_buffer(old_id);
        }
        // Release any retained snapshots from the previous large buffer so repeated
        // clicks never leak 8–16 MiB `Arc<ByteRope>` roots in WASM linear memory.
        self.snapshots.remove("large");
        let Ok(id) = self
            .kernel
            .open_buffer(BufferSource::from_bytes("large_8mb.log", &data))
        else {
            return "{}".to_owned();
        };
        self.buffers.insert("large".to_owned(), id);

        // Real mid-file O(log N) edit + real O(1) snapshot + real EOF find_bytes
        let mid = data.len() / 2;
        let _ = self.kernel.apply_edit(
            id,
            EditOp::ReplaceBytes {
                range: mid..mid,
                bytes: b"/* mid-file ByteRope edit in WASM */ ".to_vec(),
            },
        );
        let snap_rev = self
            .kernel
            .snapshot_buffer(id)
            .map(|s| {
                let rev = s.rev.0;
                let entry = self.snapshots.entry("large".to_owned()).or_default();
                if entry.len() >= 32 {
                    entry.remove(0);
                }
                entry.push(s);
                rev
            })
            .unwrap_or(0);
        let eof_needle_offset = self
            .kernel
            .find_bytes(id, 0, b"DREAM_EOF_NEEDLE_VERIFIED", false)
            .ok()
            .flatten();
        let info = self.kernel.buffer_info(id).ok();
        let out = JsStressSummary {
            byte_len: info.as_ref().map_or(0, |i| i.byte_len),
            line_count: info.as_ref().map_or(0, |i| i.line_count),
            snapshot_rev: snap_rev,
            eof_needle_offset,
        };
        serde_json::to_string(&out).unwrap_or_else(|_| "{}".to_owned())
    }
}

fn line_text_to_string(line: LineText) -> String {
    match line {
        LineText::Utf8(s) => s,
        LineText::Raw(b) => String::from_utf8_lossy(&b).into_owned(),
        _ => String::new(),
    }
}

fn escape_html(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            _ => out.push(ch),
        }
    }
    out
}

fn render_inlines(out: &mut String, spans: &[Inline]) {
    for span in spans {
        match span {
            Inline::Text(t) => out.push_str(&escape_html(t)),
            Inline::Bold(t) => {
                out.push_str("<strong>");
                out.push_str(&escape_html(t));
                out.push_str("</strong>");
            }
            Inline::Italic(t) => {
                out.push_str("<em>");
                out.push_str(&escape_html(t));
                out.push_str("</em>");
            }
            Inline::BoldItalic(t) => {
                out.push_str("<strong><em>");
                out.push_str(&escape_html(t));
                out.push_str("</em></strong>");
            }
            Inline::Strikethrough(t) => {
                out.push_str("<del>");
                out.push_str(&escape_html(t));
                out.push_str("</del>");
            }
            Inline::Code(t) => {
                out.push_str("<code>");
                out.push_str(&escape_html(t));
                out.push_str("</code>");
            }
            Inline::Kbd(t) => {
                out.push_str("<kbd>");
                out.push_str(&escape_html(t));
                out.push_str("</kbd>");
            }
            Inline::Link { label, url } => {
                let safe_url = if url.starts_with("https://") || url.starts_with("http://") {
                    escape_html(url)
                } else {
                    "#".to_owned()
                };
                out.push_str(&format!(
                    "<a href=\"{safe_url}\" target=\"_blank\" rel=\"noopener\">{}</a>",
                    escape_html(label)
                ));
            }
            Inline::Image { alt, url } => {
                let label = if alt.is_empty() { url } else { alt };
                out.push_str("<code>[IMG: ");
                out.push_str(&escape_html(label));
                out.push_str("]</code>");
            }
            Inline::Badge { label, message, .. } => {
                out.push_str("<code>");
                out.push_str(&escape_html(label));
                if !message.is_empty() {
                    out.push_str(": ");
                    out.push_str(&escape_html(message));
                }
                out.push_str("</code>");
            }
        }
    }
}

fn render_block(out: &mut String, block: &Block) {
    match block {
        Block::Heading { level, spans } => {
            let lvl = (*level).clamp(1, 6);
            out.push_str(&format!("<h{lvl}>"));
            render_inlines(out, spans);
            out.push_str(&format!("</h{lvl}>"));
        }
        Block::Paragraph(spans) => {
            out.push_str("<p>");
            render_inlines(out, spans);
            out.push_str("</p>");
        }
        Block::CodeBlock { language, code } => {
            let lang = if language.is_empty() { "text" } else { language };
            let encoded = escape_html(code);
            out.push_str(&format!(
                "<div class=\"md-code-block\"><div class=\"md-code-head\"><span>{}</span><button type=\"button\" class=\"mini-pill copy-md-code\">Copy</button></div><pre>{}</pre></div>",
                escape_html(lang),
                encoded
            ));
        }
        Block::BlockQuote(children) => {
            out.push_str("<blockquote>");
            for child in children {
                render_block(out, child);
            }
            out.push_str("</blockquote>");
        }
        Block::Alert { kind, blocks } => {
            out.push_str(&format!("<blockquote><p><strong>{kind:?}</strong></p>"));
            for child in blocks {
                render_block(out, child);
            }
            out.push_str("</blockquote>");
        }
        Block::List {
            ordered_start,
            items,
        } => {
            let tag = if ordered_start.is_some() { "ol" } else { "ul" };
            out.push_str(&format!("<{tag}>"));
            for item in items {
                out.push_str("<li>");
                if let Some(checked) = item.checked {
                    out.push_str(if checked { "[x] " } else { "[ ] " });
                }
                render_inlines(out, &item.spans);
                for child in &item.children {
                    render_block(out, child);
                }
                out.push_str("</li>");
            }
            out.push_str(&format!("</{tag}>"));
        }
        Block::Table { headers, rows, .. } => {
            out.push_str("<table class=\"csv-table\"><thead><tr>");
            for h in headers {
                out.push_str("<th>");
                render_inlines(out, h);
                out.push_str("</th>");
            }
            out.push_str("</tr></thead><tbody>");
            for r in rows {
                out.push_str("<tr>");
                for cell in r {
                    out.push_str("<td>");
                    render_inlines(out, cell);
                    out.push_str("</td>");
                }
                out.push_str("</tr>");
            }
            out.push_str("</tbody></table>");
        }
        Block::HtmlImage { src, alt, .. } => {
            let label = if alt.is_empty() { src } else { alt };
            out.push_str("<p><code>[IMG: ");
            out.push_str(&escape_html(label));
            out.push_str("]</code></p>");
        }
        Block::Details { summary, blocks } => {
            out.push_str("<details><summary>");
            out.push_str(&escape_html(summary));
            out.push_str("</summary>");
            for child in blocks {
                render_block(out, child);
            }
            out.push_str("</details>");
        }
        Block::ThematicBreak => out.push_str("<hr />"),
    }
}
