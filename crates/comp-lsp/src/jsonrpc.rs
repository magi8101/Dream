//! LSP `Content-Length` JSON-RPC 2.0 wire framing (pure Rust, zero `unsafe`).

use serde_json::Value;
use std::io::{self, BufRead, Read, Write};

/// Maximum single LSP JSON-RPC payload accepted from a language server (16 MiB).
pub const MAX_LSP_MESSAGE_BYTES: usize = 16 * 1024 * 1024;

/// Maximum single HTTP-style header line length (8 KiB) to prevent unbounded line reads.
pub const MAX_HEADER_LINE_BYTES: u64 = 8 * 1024;

/// Result of reading one LSP wire frame.
#[derive(Debug)]
pub enum FrameRead {
    /// Successfully parsed JSON-RPC message.
    Message(Value),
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
    match serde_json::from_slice(&body) {
        Ok(val) => Ok(FrameRead::Message(val)),
        Err(_) => Ok(FrameRead::Skipped),
    }
}

/// Reads the next LSP JSON-RPC message from `reader`, returning `Ok(None)` on clean EOF.
pub fn read_message<R: BufRead>(reader: &mut R) -> io::Result<Option<Value>> {
    match read_frame(reader)? {
        FrameRead::Message(v) => Ok(Some(v)),
        FrameRead::Eof => Ok(None),
        FrameRead::Skipped => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "malformed or oversized LSP frame",
        )),
    }
}
