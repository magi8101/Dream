#![forbid(unsafe_code)]

//! Pure-Rust, zero-`cc`, `#![forbid(unsafe_code)]` PDF reader component for Dream,
//! powered by [`lopdf`].
//!
//! Handles real-world PDFs (XRef streams, ObjStm compressed object streams, `/FlateDecode`,
//! `/Info` metadata, CMap/ToUnicode text extraction via `lopdf::Document::extract_text`) with
//! strict file-size & page-count bounds.

use lopdf::{Document, Object};
use std::path::Path;

/// Maximum PDF file size loaded into memory for reading (64 MiB).
pub const MAX_PDF_FILE_BYTES: u64 = 64 * 1024 * 1024;
/// Maximum pages extracted per document.
pub const MAX_PAGES: usize = 2_000;
/// Maximum allowed PDF array/dictionary nesting depth before rejecting as adversarial.
pub const MAX_PDF_NESTING_DEPTH: usize = 128;

/// Extracted `/Info` dictionary metadata.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PdfMetadata {
    pub title: Option<String>,
    pub author: Option<String>,
    pub subject: Option<String>,
    pub creator: Option<String>,
    pub producer: Option<String>,
}

/// One extracted PDF page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PdfPage {
    pub page_number: usize,
    pub text: String,
}

/// Complete parsed PDF document summary and extracted pages.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PdfDocument {
    pub version: String,
    pub file_bytes: usize,
    pub encrypted: bool,
    pub metadata: PdfMetadata,
    pub pages: Vec<PdfPage>,
    pub warnings: Vec<String>,
}

/// Reads and parses a PDF from `path` with strict size bounds.
pub fn read_pdf_file(path: &Path) -> Result<PdfDocument, String> {
    let meta = std::fs::metadata(path).map_err(|e| format!("Cannot read PDF metadata: {e}"))?;
    if meta.len() > MAX_PDF_FILE_BYTES {
        return Err(format!(
            "PDF exceeds {} MiB reader cap ({} MiB)",
            MAX_PDF_FILE_BYTES / (1024 * 1024),
            meta.len() / (1024 * 1024)
        ));
    }
    let bytes = std::fs::read(path).map_err(|e| format!("Cannot read PDF file: {e}"))?;
    parse_pdf_bytes(&bytes)
}

/// Pre-scans raw PDF bytes in O(N) time (skipping binary stream bodies) to reject
/// pathologically nested `[` / `<<` structures before handing them to `lopdf`.
fn check_pdf_nesting_depth(data: &[u8]) -> Result<(), String> {
    let mut depth: usize = 0;
    let mut i = 0;
    let mut in_paren_string: usize = 0;
    while i < data.len() {
        let b = data[i];
        if in_paren_string > 0 {
            if b == b'\\' {
                i = i.saturating_add(2);
                continue;
            }
            if b == b'(' {
                in_paren_string += 1;
            } else if b == b')' {
                in_paren_string -= 1;
            }
            i += 1;
            continue;
        }
        // Skip binary `stream ... endstream` payloads so arbitrary compressed bytes don't trip nesting checks.
        if data[i..].starts_with(b"stream")
            && (i == 0 || data[i - 1].is_ascii_whitespace())
            && data
                .get(i + 6)
                .is_some_and(|c| *c == b'\r' || *c == b'\n')
        {
            if let Some(pos) = data[i + 6..]
                .windows(9)
                .position(|w| w == b"endstream")
            {
                i = i + 6 + pos + 9;
                continue;
            }
            break;
        }
        match b {
            b'(' => in_paren_string = 1,
            b'%' => {
                while i < data.len() && data[i] != b'\n' && data[i] != b'\r' {
                    i += 1;
                }
                continue;
            }
            b'[' => {
                depth += 1;
                if depth > MAX_PDF_NESTING_DEPTH {
                    return Err(format!(
                        "PDF rejected: nesting depth exceeds {MAX_PDF_NESTING_DEPTH} levels"
                    ));
                }
            }
            b']' => depth = depth.saturating_sub(1),
            b'<' if data.get(i + 1) == Some(&b'<') => {
                depth += 1;
                if depth > MAX_PDF_NESTING_DEPTH {
                    return Err(format!(
                        "PDF rejected: nesting depth exceeds {MAX_PDF_NESTING_DEPTH} levels"
                    ));
                }
                i += 2;
                continue;
            }
            b'>' if data.get(i + 1) == Some(&b'>') => {
                depth = depth.saturating_sub(1);
                i += 2;
                continue;
            }
            _ => {}
        }
        i += 1;
    }
    Ok(())
}

/// Parses raw PDF bytes using `lopdf` into a [`PdfDocument`].
pub fn parse_pdf_bytes(data: &[u8]) -> Result<PdfDocument, String> {
    check_pdf_nesting_depth(data)?;
    let doc = Document::load_mem(data).map_err(|e| format!("Failed to parse PDF: {e}"))?;
    let encrypted = doc.is_encrypted();
    let mut warnings = Vec::new();
    if encrypted {
        warnings.push("PDF is encrypted — locked streams may appear blank".to_owned());
    }

    let metadata = extract_metadata(&doc);
    let page_map = doc.get_pages();
    let mut page_nums: Vec<u32> = page_map.keys().copied().collect();
    page_nums.sort_unstable();
    if page_nums.len() > MAX_PAGES {
        warnings.push(format!(
            "Document has {} pages; showing first {MAX_PAGES}",
            page_nums.len()
        ));
        page_nums.truncate(MAX_PAGES);
    }

    let mut pages = Vec::with_capacity(page_nums.len().max(1));
    for page_num in page_nums {
        let text = doc
            .extract_text(&[page_num])
            .unwrap_or_default()
            .trim()
            .to_owned();
        pages.push(PdfPage {
            page_number: page_num as usize,
            text,
        });
    }

    if pages.is_empty() {
        warnings.push("PDF contains no page entries".to_owned());
        pages.push(PdfPage {
            page_number: 1,
            text: String::new(),
        });
    } else if pages.iter().all(|p| p.text.is_empty()) {
        warnings.push(
            "No selectable text found (this may be a scanned/image-only PDF)".to_owned(),
        );
    }

    Ok(PdfDocument {
        version: doc.version,
        file_bytes: data.len(),
        encrypted,
        metadata,
        pages,
        warnings,
    })
}

fn extract_metadata(doc: &Document) -> PdfMetadata {
    let mut meta = PdfMetadata::default();
    let Ok(info_obj) = doc.trailer.get(b"Info") else {
        return meta;
    };
    let info_dict = match info_obj {
        Object::Reference(id) => doc.get_dictionary(*id).ok(),
        Object::Dictionary(d) => Some(d),
        _ => None,
    };
    let Some(dict) = info_dict else {
        return meta;
    };

    let get_str = |key: &[u8]| -> Option<String> {
        let obj = dict.get(key).ok()?;
        let bytes = match obj {
            Object::String(b, _) => b.as_slice(),
            Object::Reference(id) => match doc.get_object(*id).ok()? {
                Object::String(b, _) => b.as_slice(),
                _ => return None,
            },
            _ => return None,
        };
        let s = decode_pdf_string(bytes);
        let t = s.trim().to_owned();
        (!t.is_empty()).then_some(t)
    };

    meta.title = get_str(b"Title");
    meta.author = get_str(b"Author");
    meta.subject = get_str(b"Subject");
    meta.creator = get_str(b"Creator");
    meta.producer = get_str(b"Producer");
    meta
}

fn decode_pdf_string(raw: &[u8]) -> String {
    if raw.len() >= 2 && raw[0] == 0xFE && raw[1] == 0xFF {
        let (chunks, _) = raw[2..].as_chunks::<2>();
        let u16s: Vec<u16> = chunks.iter().map(|&c| u16::from_be_bytes(c)).collect();
        return String::from_utf16_lossy(&u16s);
    }
    String::from_utf8(raw.to_vec())
        .unwrap_or_else(|_| raw.iter().map(|&b| b as char).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use lopdf::content::{Content, Operation};
    use lopdf::{Dictionary, Stream, dictionary};

    #[test]
    fn extracts_metadata_and_page_text_via_lopdf() {
        let mut doc = Document::with_version("1.7");
        let pages_id = doc.new_object_id();
        let font_id = doc.add_object(dictionary! {
            "Type" => "Font",
            "Subtype" => "Type1",
            "BaseFont" => "Helvetica",
        });
        let resources_id = doc.add_object(dictionary! {
            "Font" => dictionary! { "F1" => font_id },
        });
        let content = Content {
            operations: vec![
                Operation::new("BT", vec![]),
                Operation::new("Tf", vec!["F1".into(), 12.into()]),
                Operation::new("Td", vec![72.into(), 720.into()]),
                Operation::new("Tj", vec![Object::string_literal("Hello Dream PDF")]),
                Operation::new("ET", vec![]),
            ],
        };
        let content_id = doc.add_object(Stream::new(dictionary! {}, content.encode().unwrap()));
        let page_id = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "Contents" => content_id,
            "Resources" => resources_id,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
        });
        let pages = dictionary! {
            "Type" => "Pages",
            "Kids" => vec![page_id.into()],
            "Count" => 1,
        };
        doc.objects.insert(pages_id, Object::Dictionary(pages));
        let catalog_id = doc.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => pages_id,
        });
        let info_id = doc.add_object(Dictionary::from_iter(vec![
            ("Title", Object::string_literal("Dream Spec")),
            ("Author", Object::string_literal("Magi")),
        ]));
        doc.trailer.set("Root", catalog_id);
        doc.trailer.set("Info", info_id);
        doc.compress();

        let mut bytes = Vec::new();
        doc.save_to(&mut bytes).unwrap();

        let parsed = parse_pdf_bytes(&bytes).unwrap();
        assert_eq!(parsed.version, "1.7");
        assert!(!parsed.encrypted);
        assert_eq!(parsed.metadata.title.as_deref(), Some("Dream Spec"));
        assert_eq!(parsed.metadata.author.as_deref(), Some("Magi"));
        assert_eq!(parsed.pages.len(), 1);
        assert!(parsed.pages[0].text.contains("Hello Dream PDF"));
    }

    #[test]
    fn rejects_deeply_nested_pdf_arrays_and_dicts_without_stack_overflow() {
        let mut nested_arrays = b"%PDF-1.7\n1 0 obj\n".to_vec();
        nested_arrays.extend(std::iter::repeat_n(b'[', MAX_PDF_NESTING_DEPTH + 128));
        nested_arrays.extend(std::iter::repeat_n(b']', MAX_PDF_NESTING_DEPTH + 128));
        nested_arrays.extend_from_slice(b"\nendobj\n%%EOF\n");
        let err = parse_pdf_bytes(&nested_arrays).unwrap_err();
        assert!(err.contains("nesting depth"), "unexpected error: {err}");

        let mut nested_dicts = b"%PDF-1.7\n1 0 obj\n".to_vec();
        for _ in 0..(MAX_PDF_NESTING_DEPTH + 128) {
            nested_dicts.extend_from_slice(b"<< /A ");
        }
        nested_dicts.extend_from_slice(b"1");
        for _ in 0..(MAX_PDF_NESTING_DEPTH + 128) {
            nested_dicts.extend_from_slice(b" >>");
        }
        nested_dicts.extend_from_slice(b"\nendobj\n%%EOF\n");
        let err = parse_pdf_bytes(&nested_dicts).unwrap_err();
        assert!(err.contains("nesting depth"), "unexpected error: {err}");
    }

    #[test]
    fn ignores_brackets_inside_binary_streams_and_strings() {
        let mut payload = b"%PDF-1.7\n1 0 obj\n<< /Length 300 >>\nstream\n".to_vec();
        payload.extend(std::iter::repeat_n(b'[', 300));
        payload.extend_from_slice(b"\nendstream\nendobj\n");
        assert!(check_pdf_nesting_depth(&payload).is_ok());

        let mut in_string = b"%PDF-1.7\n1 0 obj\n(".to_vec();
        in_string.extend(std::iter::repeat_n(b'[', 300));
        in_string.extend_from_slice(b")\nendobj\n");
        assert!(check_pdf_nesting_depth(&in_string).is_ok());
    }
}
