use encoding_rs::{EUC_JP, SHIFT_JIS, UTF_16BE, UTF_16LE, WINDOWS_1252};
use serde::{Deserialize, Serialize};
use std::fmt;

/// Default Tier A full-charset-detection file-size cutoff (2 MiB).
pub const TIER_A_MAX_BYTES: usize = 2 * 1024 * 1024;

/// Soft warning threshold and streaming UTF-8 editable cutoff (64 MiB).
///
/// Files between [`TIER_A_MAX_BYTES`] and `SOFT_HEAP_WARN_BYTES` stream directly
/// into 4 KiB `ByteRope` leaves without allocating a contiguous buffer; valid
/// NUL-free UTF-8 files open directly as [`Editability::EditableText`].
pub const SOFT_HEAP_WARN_BYTES: usize = 64 * 1024 * 1024;

/// Streaming UTF-8 + NUL + line-ending validator over arbitrary byte chunks (zero
/// full-file allocation). Returns `Some(LineEnding)` if all chunks form valid
/// NUL-free UTF-8, or `None` if binary/invalid UTF-8 is encountered.
pub fn validate_utf8_and_line_ending_chunks<'a, I>(chunks: I) -> Option<LineEnding>
where
    I: IntoIterator<Item = &'a [u8]>,
{
    let mut carry = [0u8; 4];
    let mut carry_len = 0usize;
    let mut prev_cr = false;
    let mut saw_lf = false;
    let mut saw_crlf = false;

    for chunk in chunks {
        if chunk.contains(&0) {
            return None;
        }
        // Scan line endings across chunk boundaries
        for &b in chunk {
            if b == b'\n' {
                if prev_cr {
                    saw_crlf = true;
                } else {
                    saw_lf = true;
                }
                prev_cr = false;
            } else {
                prev_cr = b == b'\r';
            }
        }

        // Incremental UTF-8 validation with up to 3-byte carry across 4 KiB leaf boundaries
        let mut slice = chunk;
        if carry_len > 0 {
            let need = (4 - carry_len).min(slice.len());
            carry[carry_len..carry_len + need].copy_from_slice(&slice[..need]);
            let combined = &carry[..carry_len + need];
            match std::str::from_utf8(combined) {
                Ok(_) => {
                    slice = &slice[need..];
                    carry_len = 0;
                }
                Err(e) => {
                    let valid = e.valid_up_to();
                    if valid > 0 {
                        let consumed_from_slice = valid.saturating_sub(carry_len);
                        if valid < carry_len {
                            return None;
                        }
                        slice = &slice[consumed_from_slice..];
                        carry_len = 0;
                    } else if e.error_len().is_none() {
                        // Incomplete multi-byte sequence still fits in carry
                        carry_len += need;
                        continue;
                    } else {
                        return None;
                    }
                }
            }
        }

        match std::str::from_utf8(slice) {
            Ok(_) => {}
            Err(e) => {
                if e.error_len().is_some() {
                    return None;
                }
                let rem = &slice[e.valid_up_to()..];
                if rem.len() > 3 {
                    return None;
                }
                carry[..rem.len()].copy_from_slice(rem);
                carry_len = rem.len();
            }
        }
    }

    if carry_len != 0 {
        return None;
    }

    let eol = match (saw_lf, saw_crlf) {
        (true, true) => LineEnding::Mixed,
        (false, true) => LineEnding::CrLf,
        _ => LineEnding::Lf,
    };
    Some(eol)
}

/// Detected or selected character encoding for a buffer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[non_exhaustive]
pub enum CharsetId {
    Utf8,
    Utf16Le,
    Utf16Be,
    Latin1,
    Windows1252,
    ShiftJis,
    EucJp,
    RawBinary,
}

/// Line ending style detected in a text buffer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum LineEnding {
    Lf,
    CrLf,
    Mixed,
}

/// Whether a buffer can be safely edited as text without corrupting raw bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[non_exhaustive]
pub enum Editability {
    EditableText,
    InvalidBytesReadOnlyOrHex,
    LargeFileReadOnly,
}

/// Errors returned by buffer encoding/decoding or editing operations.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum BufferError {
    /// Buffer is not editable as text (invalid bytes, binary, or large-file read-only).
    NotEditableText(Editability),
    /// Text contains characters that cannot be losslessly represented in the active charset.
    UnencodableForCharset(CharsetId),
    /// Bytes cannot be losslessly decoded in the active charset.
    InvalidBytesForCharset(CharsetId),
    /// Byte range is inverted or extends beyond the buffer length.
    InvalidRange {
        start: usize,
        end: usize,
        len: usize,
    },
    /// Disk-paged buffer dirty memory ceiling would be exceeded by this edit (atomically refused).
    DirtyMemoryLimitExceeded { limit_bytes: usize },
    /// Operation requires an in-memory buffer and is unsupported on disk-paged (`>64 MiB`) buffers.
    PagedBufferUnsupported,
}

impl fmt::Display for BufferError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotEditableText(e) => write!(f, "buffer is not editable as text ({e:?})"),
            Self::UnencodableForCharset(c) => {
                write!(f, "text cannot be losslessly encoded in {c:?}")
            }
            Self::InvalidBytesForCharset(c) => {
                write!(f, "bytes are not valid for {c:?}")
            }
            Self::InvalidRange { start, end, len } => {
                write!(f, "invalid byte range {start}..{end} for buffer length {len}")
            }
            Self::DirtyMemoryLimitExceeded { limit_bytes } => {
                write!(
                    f,
                    "dirty memory limit exceeded ({} MiB); save (Ctrl+S) before more edits",
                    limit_bytes / (1024 * 1024)
                )
            }
            Self::PagedBufferUnsupported => {
                write!(
                    f,
                    "operation requires an in-memory buffer and is unsupported on disk-paged (>64 MiB) buffers; use slice_bytes() or streaming paged APIs"
                )
            }
        }
    }
}

impl std::error::Error for BufferError {}

/// Detects the character encoding and editability of `raw`.
///
/// Guarantees that any buffer classified as [`Editability::EditableText`]
/// passes strict lossless decode -> encode byte equality.
#[must_use]
pub fn detect_charset_and_editability(raw: &[u8]) -> (CharsetId, Editability) {
    if raw.len() > SOFT_HEAP_WARN_BYTES {
        return (CharsetId::RawBinary, Editability::LargeFileReadOnly);
    }
    if raw.len() > TIER_A_MAX_BYTES {
        return match validate_utf8_and_line_ending_chunks([raw]) {
            Some(_) => (CharsetId::Utf8, Editability::EditableText),
            None => (CharsetId::RawBinary, Editability::InvalidBytesReadOnlyOrHex),
        };
    }

    // Check UTF-8 BOM
    if raw.starts_with(&[0xEF, 0xBB, 0xBF]) {
        return if std::str::from_utf8(raw).is_ok() {
            (CharsetId::Utf8, Editability::EditableText)
        } else {
            (CharsetId::RawBinary, Editability::InvalidBytesReadOnlyOrHex)
        };
    }

    // Check UTF-16LE / UTF-16BE BOM: detected accurately, routed to read-only/Hex
    // until full UTF-16 editing is wired so typing never corrupts UTF-16 byte encoding.
    if raw.starts_with(&[0xFF, 0xFE]) {
        return if is_lossless(CharsetId::Utf16Le, raw) {
            (CharsetId::Utf16Le, Editability::InvalidBytesReadOnlyOrHex)
        } else {
            (CharsetId::RawBinary, Editability::InvalidBytesReadOnlyOrHex)
        };
    }
    if raw.starts_with(&[0xFE, 0xFF]) {
        return if is_lossless(CharsetId::Utf16Be, raw) {
            (CharsetId::Utf16Be, Editability::InvalidBytesReadOnlyOrHex)
        } else {
            (CharsetId::RawBinary, Editability::InvalidBytesReadOnlyOrHex)
        };
    }

    // Binary NUL byte without UTF-16 BOM -> binary
    if raw.contains(&0x00) {
        return (CharsetId::RawBinary, Editability::InvalidBytesReadOnlyOrHex);
    }

    // Stateful ISO-2022-JP escape sequences -> never Tier A text
    if raw.windows(2).any(|w| w == [0x1B, 0x24] || w == [0x1B, 0x28]) {
        return (CharsetId::RawBinary, Editability::InvalidBytesReadOnlyOrHex);
    }

    // Strict UTF-8 (fast path)
    if std::str::from_utf8(raw).is_ok() {
        return (CharsetId::Utf8, Editability::EditableText);
    }

    // Reject control-heavy binary blobs (control bytes other than \t, \n, \r, \x0C)
    if raw
        .iter()
        .any(|&b| b < 0x20 && !matches!(b, b'\t' | b'\n' | b'\r' | 0x0C))
    {
        return (CharsetId::RawBinary, Editability::InvalidBytesReadOnlyOrHex);
    }

    // Try stateless legacy encodings with strict lossless round-trip verification
    for candidate in [CharsetId::ShiftJis, CharsetId::EucJp, CharsetId::Windows1252] {
        if is_lossless(candidate, raw) {
            return (candidate, Editability::EditableText);
        }
    }

    (CharsetId::RawBinary, Editability::InvalidBytesReadOnlyOrHex)
}

/// Checks whether decoding `raw` with `charset` and re-encoding produces `raw` verbatim.
#[must_use]
pub fn is_lossless(charset: CharsetId, raw: &[u8]) -> bool {
    let Ok(decoded) = decode_bytes_lossless(charset, raw) else {
        return false;
    };
    let Ok(reencoded) = encode_str_lossless(charset, &decoded) else {
        return false;
    };
    reencoded == raw
}

/// Decodes `raw` into a Rust `String` using `charset`, returning an error on any
/// malformed or unmapped byte sequence.
pub fn decode_bytes_lossless(charset: CharsetId, raw: &[u8]) -> Result<String, BufferError> {
    match charset {
        CharsetId::Utf8 => std::str::from_utf8(raw)
            .map(str::to_owned)
            .map_err(|_| BufferError::InvalidBytesForCharset(charset)),
        CharsetId::Utf16Le => decode_utf16(raw, true, charset),
        CharsetId::Utf16Be => decode_utf16(raw, false, charset),
        CharsetId::Latin1 => Ok(raw.iter().map(|&b| char::from(b)).collect()),
        CharsetId::Windows1252 => decode_encoding_rs(WINDOWS_1252, raw, charset),
        CharsetId::ShiftJis => decode_encoding_rs(SHIFT_JIS, raw, charset),
        CharsetId::EucJp => decode_encoding_rs(EUC_JP, raw, charset),
        CharsetId::RawBinary => Err(BufferError::InvalidBytesForCharset(charset)),
    }
}

/// Encodes `text` into bytes using `charset`, failing if any character cannot be
/// represented without replacement.
pub fn encode_str_lossless(charset: CharsetId, text: &str) -> Result<Vec<u8>, BufferError> {
    match charset {
        CharsetId::Utf8 => Ok(text.as_bytes().to_vec()),
        CharsetId::Utf16Le => {
            let mut out = Vec::with_capacity(text.len() * 2);
            for u in text.encode_utf16() {
                out.extend_from_slice(&u.to_le_bytes());
            }
            Ok(out)
        }
        CharsetId::Utf16Be => {
            let mut out = Vec::with_capacity(text.len() * 2);
            for u in text.encode_utf16() {
                out.extend_from_slice(&u.to_be_bytes());
            }
            Ok(out)
        }
        CharsetId::Latin1 => {
            let mut out = Vec::with_capacity(text.len());
            for ch in text.chars() {
                let code = ch as u32;
                if code > 0xFF {
                    return Err(BufferError::UnencodableForCharset(charset));
                }
                out.push(code as u8);
            }
            Ok(out)
        }
        CharsetId::Windows1252 => encode_encoding_rs(WINDOWS_1252, text, charset),
        CharsetId::ShiftJis => encode_encoding_rs(SHIFT_JIS, text, charset),
        CharsetId::EucJp => encode_encoding_rs(EUC_JP, text, charset),
        CharsetId::RawBinary => Err(BufferError::UnencodableForCharset(charset)),
    }
}

fn decode_utf16(raw: &[u8], little_endian: bool, charset: CharsetId) -> Result<String, BufferError> {
    if !raw.len().is_multiple_of(2) {
        return Err(BufferError::InvalidBytesForCharset(charset));
    }
    let encoding = if little_endian { UTF_16LE } else { UTF_16BE };
    let (cow, had_errors) = encoding.decode_without_bom_handling(raw);
    if had_errors {
        return Err(BufferError::InvalidBytesForCharset(charset));
    }
    Ok(cow.into_owned())
}

fn decode_encoding_rs(
    encoding: &'static encoding_rs::Encoding,
    raw: &[u8],
    charset: CharsetId,
) -> Result<String, BufferError> {
    let (cow, had_errors) = encoding.decode_without_bom_handling(raw);
    if had_errors {
        return Err(BufferError::InvalidBytesForCharset(charset));
    }
    Ok(cow.into_owned())
}

fn encode_encoding_rs(
    encoding: &'static encoding_rs::Encoding,
    text: &str,
    charset: CharsetId,
) -> Result<Vec<u8>, BufferError> {
    let (cow, _, had_unmappable) = encoding.encode(text);
    if had_unmappable {
        return Err(BufferError::UnencodableForCharset(charset));
    }
    Ok(cow.into_owned())
}

/// Detects whether `text` uses `LF`, `CRLF`, or `Mixed` line endings.
#[must_use]
pub fn detect_line_ending(text: &str) -> LineEnding {
    let bytes = text.as_bytes();
    let mut lf_count = 0usize;
    let mut crlf_count = 0usize;
    for (i, &b) in bytes.iter().enumerate() {
        if b == b'\n' {
            if i > 0 && bytes[i - 1] == b'\r' {
                crlf_count += 1;
            } else {
                lf_count += 1;
            }
        }
    }
    match (lf_count, crlf_count) {
        (0, 0) => LineEnding::Lf,
        (_, 0) => LineEnding::Lf,
        (0, _) => LineEnding::CrLf,
        _ => LineEnding::Mixed,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    proptest! {
        #[test]
        fn prop_editable_text_always_roundtrips_losslessly(raw in proptest::collection::vec(any::<u8>(), 0..512)) {
            let (charset, editability) = detect_charset_and_editability(&raw);
            if editability == Editability::EditableText {
                let decoded = decode_bytes_lossless(charset, &raw).expect("editable text must decode");
                let reencoded = encode_str_lossless(charset, &decoded).expect("editable text must re-encode");
                prop_assert_eq!(reencoded, raw);
            }
        }
    }

    #[test]
    fn test_iso_2022_jp_routed_to_invalid_or_hex() {
        let iso = b"\x1b$B$3$s$K$A$O\x1b(B\n";
        let (_, editability) = detect_charset_and_editability(iso);
        assert_eq!(editability, Editability::InvalidBytesReadOnlyOrHex);
    }
}
