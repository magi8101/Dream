//! LSP `Content-Length` JSON-RPC 2.0 wire framing (pure Rust, zero `unsafe`).

use serde::Deserialize;
use serde::de::{IgnoredAny, SeqAccess, Visitor};
use serde_json::Value;
use std::fmt;
use std::io::{self, BufRead, Read, Write};

/// Maximum single LSP JSON-RPC payload accepted from a language server (16 MiB).
pub const MAX_LSP_MESSAGE_BYTES: usize = 16 * 1024 * 1024;

/// Maximum single HTTP-style header line length (8 KiB) to prevent unbounded line reads.
pub const MAX_HEADER_LINE_BYTES: u64 = 8 * 1024;

/// Maximum diagnostics materialized during JSON deserialization (excess items are
/// skipped with zero heap allocation via `IgnoredAny`).
pub const MAX_STREAM_DIAGNOSTICS: usize = 10_000;

#[derive(Debug, Deserialize)]
pub struct RawLspPos {
    pub line: u32,
    pub character: u32,
}

#[derive(Debug, Deserialize)]
pub struct RawLspRange {
    pub start: RawLspPos,
    pub end: RawLspPos,
}

#[derive(Debug, Deserialize)]
pub struct RawLspDiagnostic {
    pub range: RawLspRange,
    pub severity: Option<u64>,
    pub message: Option<String>,
}

fn deserialize_bounded_diagnostics<'de, D>(
    deserializer: D,
) -> Result<Vec<RawLspDiagnostic>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    struct BoundedVecVisitor;
    impl<'de> Visitor<'de> for BoundedVecVisitor {
        type Value = Vec<RawLspDiagnostic>;
        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("a sequence of LSP diagnostics")
        }
        fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
            let cap = seq.size_hint().unwrap_or(0).min(MAX_STREAM_DIAGNOSTICS);
            let mut out = Vec::with_capacity(cap);
            while out.len() < MAX_STREAM_DIAGNOSTICS {
                match seq.next_element::<RawLspDiagnostic>()? {
                    Some(item) => out.push(item),
                    None => return Ok(out),
                }
            }
            // Drain remaining elements without allocating any DOM or structs
            while seq.next_element::<IgnoredAny>()?.is_some() {}
            Ok(out)
        }
    }
    deserializer.deserialize_seq(BoundedVecVisitor)
}

#[derive(Debug, Deserialize)]
pub struct BoundedPublishDiagnosticsParams {
    pub uri: String,
    pub version: Option<u64>,
    #[serde(default, deserialize_with = "deserialize_bounded_diagnostics")]
    pub diagnostics: Vec<RawLspDiagnostic>,
}

#[derive(Debug, Deserialize)]
struct PublishDiagnosticsEnvelope {
    method: Option<String>,
    params: Option<BoundedPublishDiagnosticsParams>,
}

/// Result of reading one LSP wire frame.
#[derive(Debug)]
pub enum FrameRead {
    /// Successfully parsed JSON-RPC message.
    Message(Value),
    /// Fast-path bounded `textDocument/publishDiagnostics` (avoids full JSON DOM on 100k floods).
    PublishDiagnostics(BoundedPublishDiagnosticsParams),
    /// Frame had valid `Content-Length` framing, but the JSON body was malformed
    /// or exceeded [`MAX_LSP_MESSAGE_BYTES`] and was drained safely (reader stays synchronized).
    Skipped,
    /// Clean EOF on transport.
    Eof,
}

/// Writes a single LSP JSON-RPC message with `Content-Length` framing.
pub fn write_message<W: Write>(writer: &mut W, msg: &Value) -> io::Result<()> {
    let body = serde_json::to_vec(msg)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    write!(writer, "Content-Length: {}\r\n\r\n", body.len())?;
    writer.write_all(&body)?;
    writer.flush()
}

/// Reads the next LSP frame with bounded header lines and recoverable JSON body errors.
pub fn read_frame<R: BufRead>(reader: &mut R) -> io::Result<FrameRead> {
    let mut content_length: Option<usize> = None;
    let mut line = String::new();

    loop {
        line.clear();
        let n = reader.take(MAX_HEADER_LINE_BYTES).read_line(&mut line)?;
        if n == 0 {
            return Ok(FrameRead::Eof);
        }
        if !line.ends_with('\n') && (n as u64) >= MAX_HEADER_LINE_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "LSP header line exceeds 8 KiB limit",
            ));
        }
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            break;
        }
        if let Some((key, val)) = trimmed.split_once(':')
            && key.eq_ignore_ascii_case("Content-Length")
        {
            let parsed = val.trim().parse::<usize>().map_err(|_| {
                io::Error::new(io::ErrorKind::InvalidData, "invalid Content-Length header")
            })?;
            content_length = Some(parsed);
        }
    }

    let len = content_length.ok_or_else(|| {
        io::Error::new(io::ErrorKind::InvalidData, "missing Content-Length header")
    })?;
    if len > MAX_LSP_MESSAGE_BYTES {
        // Drain oversized frame without allocating and keep reader synchronized for later frames
        let drained = io::copy(&mut reader.take(len as u64), &mut io::sink())?;
        if drained < len as u64 {
            return Ok(FrameRead::Eof);
        }
        return Ok(FrameRead::Skipped);
    }
    let mut body = vec![0u8; len];
    reader.read_exact(&mut body)?;
    // Fast-path bounded deserialization for `publishDiagnostics` so 100k-diagnostic
    // floods never materialize a 300+ MB `serde_json::Value` DOM in RAM.
    if body.windows(18).any(|w| w == b"publishDiagnostics")
        && let Ok(env) = serde_json::from_slice::<PublishDiagnosticsEnvelope>(&body)
        && env.method.as_deref() == Some("textDocument/publishDiagnostics")
        && let Some(params) = env.params
    {
        return Ok(FrameRead::PublishDiagnostics(params));
    }
    match serde_json::from_slice(&body) {
        Ok(val) => Ok(FrameRead::Message(val)),
        Err(_) => Ok(FrameRead::Skipped),
    }
}

/// Reads the next LSP JSON-RPC message from `reader`, returning `Ok(None)` on clean EOF.
pub fn read_message<R: BufRead>(reader: &mut R) -> io::Result<Option<Value>> {
    match read_frame(reader)? {
        FrameRead::Message(v) => Ok(Some(v)),
        FrameRead::PublishDiagnostics(p) => Ok(Some(serde_json::json!({
            "jsonrpc": "2.0",
            "method": "textDocument/publishDiagnostics",
            "params": {
                "uri": p.uri,
                "version": p.version,
                "diagnostics": []
            }
        }))),
        FrameRead::Eof => Ok(None),
        FrameRead::Skipped => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "malformed or oversized LSP frame",
        )),
    }
}
