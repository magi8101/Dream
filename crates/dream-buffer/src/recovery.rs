use crate::{DiskFingerprint, EditBuffer};
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

const MAGIC: &[u8; 8] = b"DRMRCV01";
const MAGIC_JOURNAL: &[u8; 8] = b"DRMJRN01";

/// Maximum single recovery snapshot file size scanned on startup (64 MiB).
pub const MAX_RECOVERY_SNAPSHOT_BYTES: u64 = 64 * 1024 * 1024;

/// Maximum aggregate bytes read across all snapshots during [`scan_pending_recoveries`] (128 MiB).
pub const MAX_TOTAL_RECOVERY_BYTES: u64 = 128 * 1024 * 1024;

#[derive(Debug, Serialize, Deserialize)]
struct RecoveryMeta {
    doc_id: String,
    original_path: Option<PathBuf>,
}

#[derive(Debug, Serialize, Deserialize)]
struct JournalHeader {
    doc_id: String,
    original_path: PathBuf,
    base_fingerprint: DiskFingerprint,
}

#[derive(Debug, Serialize, Deserialize)]
struct JournalDelta {
    start: usize,
    end: usize,
    inserted: Vec<u8>,
}

/// Appends only the unflushed byte deltas for `buf` to an incremental, checksummed
/// crash-recovery journal (`DRMJRN01`) — writing bytes instead of megabytes on
/// large files. Falls back to [`write_snapshot`] for untitled buffers without a
/// disk backing file.
pub fn flush_incremental_journal(
    recovery_dir: &Path,
    doc_id: &str,
    original_path: Option<&Path>,
    buf: &mut EditBuffer,
) -> io::Result<PathBuf> {
    let (Some(orig_path), Some(base_fp)) = (original_path, buf.disk_fingerprint()) else {
        let _ = buf.take_pending_journal_edits();
        return write_snapshot(recovery_dir, doc_id, original_path, buf);
    };
    if buf.journal_force_snapshot() {
        // Base file on disk diverged (e.g. KeepInMemory conflict resolution): remove any
        // stale delta journal and write a full checksummed snapshot instead.
        let stale_jrn = recovery_dir.join(expected_journal_filename(doc_id));
        let _ = clear_snapshot(&stale_jrn);
        let _ = buf.take_pending_journal_edits();
        return write_snapshot(recovery_dir, doc_id, original_path, buf);
    }

    if let Ok(meta) = fs::symlink_metadata(recovery_dir)
        && meta.file_type().is_symlink()
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "refusing to write recovery journal into symlink directory",
        ));
    }
    fs::create_dir_all(recovery_dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(recovery_dir, fs::Permissions::from_mode(0o700));
    }

    let jrn_path = recovery_dir.join(expected_journal_filename(doc_id));
    let (needs_reset, pending_edits) = buf.take_pending_journal_edits();

    if needs_reset || !jrn_path.exists() {
        let header = JournalHeader {
            doc_id: doc_id.to_owned(),
            original_path: orig_path.to_path_buf(),
            base_fingerprint: base_fp,
        };
        let header_bytes = serde_json::to_vec(&header)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        let header_len = u32::try_from(header_bytes.len())
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "journal header too large"))?;
        let header_len_bytes = header_len.to_le_bytes();
        let mut hasher = crate::hash::Sha256::new();
        hasher.update(&header_len_bytes);
        hasher.update(&header_bytes);
        let digest = hasher.finalize();

        let chunks: [&[u8]; 4] = [MAGIC_JOURNAL, &digest, &header_len_bytes, &header_bytes];
        dream_platform::atomic_write_chunks(&jrn_path, chunks).map_err(|e| match e {
            dream_platform::SaveError::Io(err) => err,
            other => io::Error::other(other.to_string()),
        })?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&jrn_path, fs::Permissions::from_mode(0o600));
        }
    }

    if !pending_edits.is_empty() {
        let deltas: Vec<JournalDelta> = pending_edits
            .into_iter()
            .map(|e| JournalDelta {
                start: e.deleted_range.start,
                end: e.deleted_range.end,
                inserted: e.inserted_bytes,
            })
            .collect();
        let payload = serde_json::to_vec(&deltas)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        let rec_len = u32::try_from(payload.len())
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "journal record too large"))?;
        let rec_digest = crate::hash::sha256(&payload);

        let mut file = fs::OpenOptions::new().append(true).open(&jrn_path)?;
        file.write_all(&rec_len.to_le_bytes())?;
        file.write_all(&rec_digest)?;
        file.write_all(&payload)?;
        file.sync_data()?;
    }

    Ok(jrn_path)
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
///
/// Uses a SHA-256 hash of `doc_id` for the filename (preventing empty/colliding/too-long
/// filenames) and enforces `0o700` directory / `0o600` file permissions on Unix.
pub fn write_snapshot(
    recovery_dir: &Path,
    doc_id: &str,
    original_path: Option<&Path>,
    buf: &EditBuffer,
) -> io::Result<PathBuf> {
    if let Ok(meta) = fs::symlink_metadata(recovery_dir) {
        if meta.file_type().is_symlink() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "refusing to write recovery snapshot into symlink directory",
            ));
        }
    }
    fs::create_dir_all(recovery_dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(recovery_dir, fs::Permissions::from_mode(0o700));
    }

    let meta = RecoveryMeta {
        doc_id: doc_id.to_owned(),
        original_path: original_path.map(Path::to_path_buf),
    };
    let meta_bytes = serde_json::to_vec(&meta)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    let meta_len = u32::try_from(meta_bytes.len())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "recovery metadata too large"))?;
    let meta_len_bytes = meta_len.to_le_bytes();

    let mut hasher = crate::hash::Sha256::new();
    hasher.update(&meta_len_bytes);
    hasher.update(&meta_bytes);
    for chunk in buf.chunks() {
        hasher.update(chunk);
    }
    let digest = hasher.finalize();

    // Collision-free, fixed-length filename derived from SHA-256(doc_id)
    let snap_path = recovery_dir.join(expected_snapshot_filename(doc_id));

    let header_chunks: [&[u8]; 4] = [MAGIC, &digest, &meta_len_bytes, &meta_bytes];
    dream_platform::atomic_write_chunks(
        &snap_path,
        header_chunks.into_iter().chain(buf.chunks()),
    )
    .map_err(|e| match e {
        dream_platform::SaveError::Io(err) => err,
        other => io::Error::other(other.to_string()),
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&snap_path, fs::Permissions::from_mode(0o600));
    }
    Ok(snap_path)
}

/// Scans `recovery_dir` and returns all valid, checksum-verified recovery snapshots
/// (skipping symlinks and files larger than [`MAX_RECOVERY_SNAPSHOT_BYTES`]).
pub fn scan_pending_recoveries(recovery_dir: &Path) -> io::Result<Vec<PendingRecovery>> {
    let Ok(dir_meta) = fs::symlink_metadata(recovery_dir) else {
        return Ok(Vec::new());
    };
    if !dir_meta.file_type().is_dir() {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    let mut total_read = 0u64;
    for entry in fs::read_dir(recovery_dir)? {
        let entry = entry?;
        let path = entry.path();
        let ext = path.extension().and_then(|e| e.to_str());
        if ext != Some("dream-recovery") && ext != Some("dream-journal") {
            continue;
        }
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if !meta.file_type().is_file() || meta.len() > MAX_RECOVERY_SNAPSHOT_BYTES {
            continue;
        }
        // Reject world/group-accessible planted snapshot files (Emacs 0600 auto-save rule)
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if meta.permissions().mode() & 0o077 != 0 {
                continue;
            }
        }
        if total_read.saturating_add(meta.len()) > MAX_TOTAL_RECOVERY_BYTES {
            continue;
        }
        total_read += meta.len();
        let Ok(data) = fs::read(&path) else {
            continue;
        };
        let parsed = if ext == Some("dream-journal") {
            parse_and_replay_journal(&data, path)
        } else {
            parse_snapshot(&data, path)
        };
        if let Some(rec) = parsed {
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

fn expected_snapshot_filename(doc_id: &str) -> String {
    let id_hash = crate::hash::sha256(doc_id.as_bytes());
    let hex_id: String = id_hash[..16].iter().map(|b| format!("{b:02x}")).collect();
    format!("rec-{hex_id}.dream-recovery")
}

fn expected_journal_filename(doc_id: &str) -> String {
    let id_hash = crate::hash::sha256(doc_id.as_bytes());
    let hex_id: String = id_hash[..16].iter().map(|b| format!("{b:02x}")).collect();
    format!("rec-{hex_id}.dream-journal")
}

fn parse_and_replay_journal(data: &[u8], journal_path: PathBuf) -> Option<PendingRecovery> {
    if data.len() < MAGIC_JOURNAL.len() + 32 + 4 || &data[..8] != MAGIC_JOURNAL {
        return None;
    }
    let stored_hdr_hash = &data[8..40];
    let hdr_len = u32::from_le_bytes(data[40..44].try_into().ok()?) as usize;
    let hdr_end = 44usize.checked_add(hdr_len)?;
    if data.len() < hdr_end {
        return None;
    }
    if crate::hash::sha256(&data[40..hdr_end]) != stored_hdr_hash {
        return None;
    }
    let header: JournalHeader = serde_json::from_slice(&data[44..hdr_end]).ok()?;
    let actual_name = journal_path.file_name().and_then(|n| n.to_str())?;
    if actual_name != expected_journal_filename(&header.doc_id) {
        return None;
    }
    // Verify base file on disk still matches base_fingerprint so stale offsets never corrupt
    let on_disk_fp = DiskFingerprint::from_path(&header.original_path).ok()?;
    if on_disk_fp != header.base_fingerprint {
        return None;
    }

    let mut buf = EditBuffer::load_path(&header.original_path).ok()?;
    let mut pos = hdr_end;
    let mut applied_any = false;
    while pos + 36 <= data.len() {
        let rec_len = u32::from_le_bytes(data[pos..pos + 4].try_into().ok()?) as usize;
        let rec_digest = &data[pos + 4..pos + 36];
        let payload_start = pos + 36;
        let Some(payload_end) = payload_start.checked_add(rec_len) else {
            break;
        };
        if payload_end > data.len() {
            // Cleanly stop at a truncated tail record after a mid-write crash
            break;
        }
        let payload = &data[payload_start..payload_end];
        if crate::hash::sha256(payload) != rec_digest {
            break;
        }
        let Ok(deltas) = serde_json::from_slice::<Vec<JournalDelta>>(payload) else {
            break;
        };
        for d in deltas {
            if buf.replace_raw_bytes(d.start..d.end, &d.inserted).is_err() {
                return None;
            }
            applied_any = true;
        }
        pos = payload_end;
    }

    if !applied_any {
        return None;
    }
    Some(PendingRecovery {
        doc_id: header.doc_id,
        original_path: Some(header.original_path),
        bytes: buf.raw_bytes(),
        snapshot_path: journal_path,
    })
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
    // Verify filename matches SHA-256(doc_id) so arbitrarily named planted files are rejected
    let actual_name = snapshot_path.file_name().and_then(|n| n.to_str())?;
    if actual_name != expected_snapshot_filename(&meta.doc_id) {
        return None;
    }
    let bytes = payload[4 + meta_len..].to_vec();
    Some(PendingRecovery {
        doc_id: meta.doc_id,
        original_path: meta.original_path,
        bytes,
        snapshot_path,
    })
}
