use crate::EditBuffer;
use serde::{Deserialize, Serialize};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

const MAGIC: &[u8; 8] = b"DRMRCV01";

#[derive(Debug, Serialize, Deserialize)]
struct RecoveryMeta {
    doc_id: String,
    original_path: Option<PathBuf>,
}

/// A validated pending crash-recovery snapshot loaded from disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingRecovery {
    pub doc_id: String,
    pub original_path: Option<PathBuf>,
    pub bytes: Vec<u8>,
    pub snapshot_path: PathBuf,
}

/// Atomically writes a full checksummed crash-recovery snapshot for `buf` inside
/// `recovery_dir` by streaming 4 KiB rope chunks (O(N) write cost, zero full-buffer
/// contiguous allocation).
pub fn write_snapshot(
    recovery_dir: &Path,
    doc_id: &str,
    original_path: Option<&Path>,
    buf: &EditBuffer,
) -> io::Result<PathBuf> {
    fs::create_dir_all(recovery_dir)?;

    let meta = RecoveryMeta {
        doc_id: doc_id.to_owned(),
        original_path: original_path.map(Path::to_path_buf),
    };
    let meta_bytes = serde_json::to_vec(&meta)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    let meta_len = u32::try_from(meta_bytes.len())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "recovery metadata too large"))?;
    let meta_len_bytes = meta_len.to_le_bytes();

    // Stream metadata + rope chunks through SHA-256 without flattening large buffers
    let mut hasher = crate::hash::Sha256::new();
    hasher.update(&meta_len_bytes);
    hasher.update(&meta_bytes);
    for chunk in buf.chunks() {
        hasher.update(chunk);
    }
    let digest = hasher.finalize();

    let sanitized: String = doc_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let snap_path = recovery_dir.join(format!("{sanitized}.dream-recovery"));
    let header_chunks: [&[u8]; 4] = [MAGIC, &digest, &meta_len_bytes, &meta_bytes];
    dream_platform::atomic_write_chunks(
        &snap_path,
        header_chunks.into_iter().chain(buf.chunks()),
    )
    .map_err(|e| match e {
        dream_platform::SaveError::Io(err) => err,
        other => io::Error::other(other.to_string()),
    })?;
    Ok(snap_path)
}

/// Scans `recovery_dir` and returns all valid, checksum-verified recovery snapshots.
pub fn scan_pending_recoveries(recovery_dir: &Path) -> io::Result<Vec<PendingRecovery>> {
    if !recovery_dir.exists() {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    for entry in fs::read_dir(recovery_dir)? {
        let entry = entry?;
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("dream-recovery") {
            continue;
        }
        let Ok(data) = fs::read(&path) else {
            continue;
        };
        if let Some(rec) = parse_snapshot(&data, path) {
            out.push(rec);
        }
    }
    out.sort_by(|a, b| a.doc_id.cmp(&b.doc_id));
    Ok(out)
}

/// Removes a recovery snapshot once the buffer is saved or discarded.
pub fn clear_snapshot(snapshot_path: &Path) -> io::Result<()> {
    match fs::remove_file(snapshot_path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

fn parse_snapshot(data: &[u8], snapshot_path: PathBuf) -> Option<PendingRecovery> {
    if data.len() < MAGIC.len() + 32 + 4 || &data[..8] != MAGIC {
        return None;
    }
    let stored_hash = &data[8..40];
    let payload = &data[40..];
    if crate::hash::sha256(payload) != stored_hash {
        return None;
    }
    let meta_len = u32::from_le_bytes(payload[..4].try_into().ok()?) as usize;
    if payload.len() < 4 + meta_len {
        return None;
    }
    let meta: RecoveryMeta = serde_json::from_slice(&payload[4..4 + meta_len]).ok()?;
    let bytes = payload[4 + meta_len..].to_vec();
    Some(PendingRecovery {
        doc_id: meta.doc_id,
        original_path: meta.original_path,
        bytes,
        snapshot_path,
    })
}
