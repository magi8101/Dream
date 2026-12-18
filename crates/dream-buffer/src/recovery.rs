use crate::{BufferSnapshot, DiskFingerprint, EditBuffer, PendingJournalEdit};
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

const MAGIC: &[u8; 8] = b"DRMRCV01";
const MAGIC_JOURNAL_V1: &[u8; 8] = b"DRMJRN01";
const MAGIC_JOURNAL_V2: &[u8; 8] = b"DRMJRN02";
/// V3 journal: compact binary deltas + 128-bit `FastHash128` base fingerprint
/// (accidental-change check; per-record payload checksums remain SHA-256).
const MAGIC_JOURNAL_V3: &[u8; 8] = b"DRMJRN03";

#[derive(Debug, Deserialize)]
struct LegacySha256Fingerprint {
    len: u64,
    sha256: [u8; 32],
}

#[derive(Debug, Deserialize)]
struct LegacyJournalHeader {
    doc_id: String,
    original_path: PathBuf,
    base_fingerprint: LegacySha256Fingerprint,
}

/// Maximum single recovery snapshot file size scanned on startup (64 MiB).
pub const MAX_RECOVERY_SNAPSHOT_BYTES: u64 = 64 * 1024 * 1024;

/// Maximum single streamed delta journal file size scanned on startup (512 MiB).
pub const MAX_RECOVERY_JOURNAL_BYTES: u64 = 512 * 1024 * 1024;

/// Maximum aggregate bytes read across all full snapshots during [`scan_pending_recoveries`] (128 MiB).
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
    let Some(orig_path) = original_path else {
        if buf.is_file_backed() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "cannot journal file-backed buffer without original path",
            ));
        }
        let _ = buf.take_pending_journal_edits();
        return write_snapshot(recovery_dir, doc_id, original_path, buf);
    };
    let base_fp = match buf.disk_fingerprint() {
        Some(fp) => fp,
        None if buf.is_file_backed() => {
            // Compute the 128-bit FastHash128 base fingerprint once on the first journal
            // flush (64 KiB streaming, zero OOM) so replay verifies the backing file.
            let fp = DiskFingerprint::from_path(orig_path)?;
            buf.set_initial_disk_fingerprint(fp);
            fp
        }
        None => {
            let _ = buf.take_pending_journal_edits();
            return write_snapshot(recovery_dir, doc_id, original_path, buf);
        }
    };
    if buf.journal_force_snapshot() && !buf.is_file_backed() {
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

        let chunks: [&[u8]; 4] = [MAGIC_JOURNAL_V3, &digest, &header_len_bytes, &header_bytes];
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
        /// Maximum raw inserted payload per single `DRMJRN03` delta chunk (16 MiB).
        /// Edits larger than this are split into sequential `<=16 MiB` records streamed
        /// directly from the shared `Arc<[u8]>` with zero extra RAM copy.
        const MAX_JOURNAL_CHUNK_BYTES: usize = 16 * 1024 * 1024;

        let estimated_payload_bytes: u64 = pending_edits
            .iter()
            .map(|e| 20u64 + e.inserted.len() as u64)
            .sum::<u64>()
            .saturating_add(4);

        // Compaction: if journal growth exceeds 2x the buffer size (min 256 KiB threshold)
        // for <= 8 MiB buffers, compact into a single clean DRMRCV01 snapshot.
        let existing_len = fs::metadata(&jrn_path).map(|m| m.len()).unwrap_or(0);
        let compact_threshold = (buf.len() as u64).saturating_mul(2).max(256 * 1024);
        if buf.len() <= 8 * 1024 * 1024
            && existing_len.saturating_add(estimated_payload_bytes) > compact_threshold
        {
            let _ = clear_snapshot(&jrn_path);
            buf.set_journal_force_snapshot();
            return write_snapshot(recovery_dir, doc_id, original_path, buf);
        }

        let mut file = dream_platform::open_append_nofollow(&jrn_path)?;

        // Fast path for small batches (typical typing): single compact binary record
        // [count: u32 LE] + count * ([start: u64 LE][end: u64 LE][ins_len: u32 LE][raw bytes]).
        // Large inserts (>16 MiB) stream directly from their shared `Arc<[u8]>` in <=16 MiB
        // sequential chunks with zero extra heap allocation.
        let has_large_edit = pending_edits
            .iter()
            .any(|e| e.inserted.len() > MAX_JOURNAL_CHUNK_BYTES)
            || estimated_payload_bytes > MAX_JOURNAL_CHUNK_BYTES as u64;

        if !has_large_edit {
            let count = u32::try_from(pending_edits.len())
                .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "too many journal deltas"))?;
            let count_bytes = count.to_le_bytes();
            let rec_len = u32::try_from(estimated_payload_bytes)
                .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "journal record too large"))?;

            let mut hasher = crate::hash::Sha256::new();
            hasher.update(&count_bytes);
            for e in &pending_edits {
                hasher.update(&(e.deleted_range.start as u64).to_le_bytes());
                hasher.update(&(e.deleted_range.end as u64).to_le_bytes());
                hasher.update(&(e.inserted.len() as u32).to_le_bytes());
                hasher.update(&e.inserted);
            }
            let rec_digest = hasher.finalize();

            file.write_all(&rec_len.to_le_bytes())?;
            file.write_all(&rec_digest)?;
            file.write_all(&count_bytes)?;
            for e in &pending_edits {
                file.write_all(&(e.deleted_range.start as u64).to_le_bytes())?;
                file.write_all(&(e.deleted_range.end as u64).to_le_bytes())?;
                file.write_all(&(e.inserted.len() as u32).to_le_bytes())?;
                file.write_all(&e.inserted)?;
            }
        } else {
            let one_bytes = 1u32.to_le_bytes();
            for e in &pending_edits {
                if e.inserted.is_empty() {
                    let rec_len = 24u32;
                    let start_b = (e.deleted_range.start as u64).to_le_bytes();
                    let end_b = (e.deleted_range.end as u64).to_le_bytes();
                    let ins_b = 0u32.to_le_bytes();
                    let mut hasher = crate::hash::Sha256::new();
                    hasher.update(&one_bytes);
                    hasher.update(&start_b);
                    hasher.update(&end_b);
                    hasher.update(&ins_b);
                    let rec_digest = hasher.finalize();
                    file.write_all(&rec_len.to_le_bytes())?;
                    file.write_all(&rec_digest)?;
                    file.write_all(&one_bytes)?;
                    file.write_all(&start_b)?;
                    file.write_all(&end_b)?;
                    file.write_all(&ins_b)?;
                    continue;
                }
                let mut offset = 0usize;
                while offset < e.inserted.len() {
                    let chunk_end = (offset + MAX_JOURNAL_CHUNK_BYTES).min(e.inserted.len());
                    let slice = &e.inserted[offset..chunk_end];
                    let chunk_start = e.deleted_range.start + offset;
                    let chunk_del_end = if offset == 0 {
                        e.deleted_range.end
                    } else {
                        chunk_start
                    };
                    let start_b = (chunk_start as u64).to_le_bytes();
                    let end_b = (chunk_del_end as u64).to_le_bytes();
                    let ins_b = (slice.len() as u32).to_le_bytes();
                    let rec_len = (24 + slice.len()) as u32;

                    let mut hasher = crate::hash::Sha256::new();
                    hasher.update(&one_bytes);
                    hasher.update(&start_b);
                    hasher.update(&end_b);
                    hasher.update(&ins_b);
                    hasher.update(slice);
                    let rec_digest = hasher.finalize();

                    file.write_all(&rec_len.to_le_bytes())?;
                    file.write_all(&rec_digest)?;
                    file.write_all(&one_bytes)?;
                    file.write_all(&start_b)?;
                    file.write_all(&end_b)?;
                    file.write_all(&ins_b)?;
                    file.write_all(slice)?;

                    offset = chunk_end;
                }
            }
        }
        file.sync_data()?;
    }

    Ok(jrn_path)
}

/// Self-contained payload prepared on the UI thread in µs for off-thread crash-recovery
/// journaling on `dream-sdk`'s reserved durable lane.
#[doc(hidden)]
#[derive(Debug)]
pub enum AsyncJournalPayload {
    Snapshot {
        recovery_dir: PathBuf,
        doc_id: String,
        original_path: Option<PathBuf>,
        snapshot: BufferSnapshot,
        stale_journal: Option<PathBuf>,
    },
    Delta {
        recovery_dir: PathBuf,
        doc_id: String,
        original_path: PathBuf,
        base_fp: Option<DiskFingerprint>,
        needs_reset: bool,
        pending_edits: Vec<PendingJournalEdit>,
        buf_len: usize,
        compact_snapshot: Option<BufferSnapshot>,
    },
}

/// Prepares an [`AsyncJournalPayload`] on the UI thread by draining `pending_journal_edits`
/// (zero-copy `Arc<[u8]>`) or taking an O(1) CoW [`BufferSnapshot`], so all disk I/O runs
/// off-thread on `DreamRuntime`'s durable lane.
#[doc(hidden)]
pub fn prepare_async_journal_flush(
    recovery_dir: PathBuf,
    doc_id: String,
    original_path: Option<PathBuf>,
    buf: &mut EditBuffer,
) -> io::Result<AsyncJournalPayload> {
    let Some(orig_path) = original_path else {
        if buf.is_file_backed() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "cannot journal file-backed buffer without original path",
            ));
        }
        let _ = buf.take_pending_journal_edits();
        return Ok(AsyncJournalPayload::Snapshot {
            recovery_dir,
            doc_id,
            original_path: None,
            snapshot: buf.snapshot(),
            stale_journal: None,
        });
    };

    if buf.disk_fingerprint().is_none() && !buf.is_file_backed() {
        let _ = buf.take_pending_journal_edits();
        return Ok(AsyncJournalPayload::Snapshot {
            recovery_dir,
            doc_id,
            original_path: Some(orig_path),
            snapshot: buf.snapshot(),
            stale_journal: None,
        });
    }

    if buf.journal_force_snapshot() && !buf.is_file_backed() {
        let stale_jrn = recovery_dir.join(expected_journal_filename(&doc_id));
        let _ = buf.take_pending_journal_edits();
        return Ok(AsyncJournalPayload::Snapshot {
            recovery_dir,
            doc_id,
            original_path: Some(orig_path),
            snapshot: buf.snapshot(),
            stale_journal: Some(stale_jrn),
        });
    }

    let (needs_reset, pending_edits) = buf.take_pending_journal_edits();
    let buf_len = buf.len();
    let compact_snapshot = if !buf.is_file_backed() && buf_len <= 8 * 1024 * 1024 {
        Some(buf.snapshot())
    } else {
        None
    };

    Ok(AsyncJournalPayload::Delta {
        recovery_dir,
        doc_id,
        original_path: orig_path,
        base_fp: buf.disk_fingerprint(),
        needs_reset,
        pending_edits,
        buf_len,
        compact_snapshot,
    })
}

impl AsyncJournalPayload {
    /// Executes the recovery snapshot or incremental `DRMJRN03` journal write off-thread.
    pub fn execute(self) -> io::Result<PathBuf> {
        match self {
            Self::Snapshot {
                recovery_dir,
                doc_id,
                original_path,
                snapshot,
                stale_journal,
            } => {
                if let Some(stale) = stale_journal {
                    let _ = clear_snapshot(&stale);
                }
                write_snapshot_from_snapshot(
                    &recovery_dir,
                    &doc_id,
                    original_path.as_deref(),
                    &snapshot,
                )
            }
            Self::Delta {
                recovery_dir,
                doc_id,
                original_path,
                base_fp,
                needs_reset,
                pending_edits,
                buf_len,
                compact_snapshot,
            } => {
                let base_fp = match base_fp {
                    Some(fp) => fp,
                    None => DiskFingerprint::from_path(&original_path)?,
                };
                if let Ok(meta) = fs::symlink_metadata(&recovery_dir)
                    && meta.file_type().is_symlink()
                {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "refusing to write recovery journal into symlink directory",
                    ));
                }
                fs::create_dir_all(&recovery_dir)?;
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let _ = fs::set_permissions(&recovery_dir, fs::Permissions::from_mode(0o700));
                }

                let jrn_path = recovery_dir.join(expected_journal_filename(&doc_id));
                if needs_reset || !jrn_path.exists() {
                    let header = JournalHeader {
                        doc_id: doc_id.clone(),
                        original_path: original_path.clone(),
                        base_fingerprint: base_fp,
                    };
                    let header_bytes = serde_json::to_vec(&header)
                        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
                    let header_len = u32::try_from(header_bytes.len()).map_err(|_| {
                        io::Error::new(io::ErrorKind::InvalidData, "journal header too large")
                    })?;
                    let header_len_bytes = header_len.to_le_bytes();
                    let mut hasher = crate::hash::Sha256::new();
                    hasher.update(&header_len_bytes);
                    hasher.update(&header_bytes);
                    let digest = hasher.finalize();

                    let chunks: [&[u8]; 4] =
                        [MAGIC_JOURNAL_V3, &digest, &header_len_bytes, &header_bytes];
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
                    const MAX_JOURNAL_CHUNK_BYTES: usize = 16 * 1024 * 1024;
                    let estimated_payload_bytes: u64 = pending_edits
                        .iter()
                        .map(|e| 20u64 + e.inserted.len() as u64)
                        .sum::<u64>()
                        .saturating_add(4);
                    let existing_len = fs::metadata(&jrn_path).map(|m| m.len()).unwrap_or(0);
                    let compact_threshold = (buf_len as u64).saturating_mul(2).max(256 * 1024);
                    if let Some(ref snap) = compact_snapshot
                        && existing_len.saturating_add(estimated_payload_bytes) > compact_threshold
                    {
                        let _ = clear_snapshot(&jrn_path);
                        return write_snapshot_from_snapshot(
                            &recovery_dir,
                            &doc_id,
                            Some(&original_path),
                            snap,
                        );
                    }

                    let mut file = dream_platform::open_append_nofollow(&jrn_path)?;
                    let has_large_edit = pending_edits
                        .iter()
                        .any(|e| e.inserted.len() > MAX_JOURNAL_CHUNK_BYTES)
                        || estimated_payload_bytes > MAX_JOURNAL_CHUNK_BYTES as u64;
                    if !has_large_edit {
                        let count = u32::try_from(pending_edits.len()).map_err(|_| {
                            io::Error::new(io::ErrorKind::InvalidData, "too many journal deltas")
                        })?;
                        let count_bytes = count.to_le_bytes();
                        let rec_len = u32::try_from(estimated_payload_bytes).map_err(|_| {
                            io::Error::new(io::ErrorKind::InvalidData, "journal record too large")
                        })?;
                        let mut hasher = crate::hash::Sha256::new();
                        hasher.update(&count_bytes);
                        for e in &pending_edits {
                            hasher.update(&(e.deleted_range.start as u64).to_le_bytes());
                            hasher.update(&(e.deleted_range.end as u64).to_le_bytes());
                            hasher.update(&(e.inserted.len() as u32).to_le_bytes());
                            hasher.update(&e.inserted);
                        }
                        let rec_digest = hasher.finalize();
                        file.write_all(&rec_len.to_le_bytes())?;
                        file.write_all(&rec_digest)?;
                        file.write_all(&count_bytes)?;
                        for e in &pending_edits {
                            file.write_all(&(e.deleted_range.start as u64).to_le_bytes())?;
                            file.write_all(&(e.deleted_range.end as u64).to_le_bytes())?;
                            file.write_all(&(e.inserted.len() as u32).to_le_bytes())?;
                            file.write_all(&e.inserted)?;
                        }
                    } else {
                        let one_bytes = 1u32.to_le_bytes();
                        for e in &pending_edits {
                            if e.inserted.is_empty() {
                                let rec_len = 24u32;
                                let start_b = (e.deleted_range.start as u64).to_le_bytes();
                                let end_b = (e.deleted_range.end as u64).to_le_bytes();
                                let ins_b = 0u32.to_le_bytes();
                                let mut hasher = crate::hash::Sha256::new();
                                hasher.update(&one_bytes);
                                hasher.update(&start_b);
                                hasher.update(&end_b);
                                hasher.update(&ins_b);
                                let rec_digest = hasher.finalize();
                                file.write_all(&rec_len.to_le_bytes())?;
                                file.write_all(&rec_digest)?;
                                file.write_all(&one_bytes)?;
                                file.write_all(&start_b)?;
                                file.write_all(&end_b)?;
                                file.write_all(&ins_b)?;
                                continue;
                            }
                            let mut offset = 0usize;
                            while offset < e.inserted.len() {
                                let chunk_end =
                                    (offset + MAX_JOURNAL_CHUNK_BYTES).min(e.inserted.len());
                                let slice = &e.inserted[offset..chunk_end];
                                let chunk_start = e.deleted_range.start + offset;
                                let chunk_del_end = if offset == 0 {
                                    e.deleted_range.end
                                } else {
                                    chunk_start
                                };
                                let start_b = (chunk_start as u64).to_le_bytes();
                                let end_b = (chunk_del_end as u64).to_le_bytes();
                                let ins_b = (slice.len() as u32).to_le_bytes();
                                let rec_len = (24 + slice.len()) as u32;
                                let mut hasher = crate::hash::Sha256::new();
                                hasher.update(&one_bytes);
                                hasher.update(&start_b);
                                hasher.update(&end_b);
                                hasher.update(&ins_b);
                                hasher.update(slice);
                                let rec_digest = hasher.finalize();
                                file.write_all(&rec_len.to_le_bytes())?;
                                file.write_all(&rec_digest)?;
                                file.write_all(&one_bytes)?;
                                file.write_all(&start_b)?;
                                file.write_all(&end_b)?;
                                file.write_all(&ins_b)?;
                                file.write_all(slice)?;
                                offset = chunk_end;
                            }
                        }
                    }
                    file.sync_data()?;
                }
                Ok(jrn_path)
            }
        }
    }
}

fn write_snapshot_from_snapshot(
    recovery_dir: &Path,
    doc_id: &str,
    original_path: Option<&Path>,
    snapshot: &BufferSnapshot,
) -> io::Result<PathBuf> {
    if let Ok(meta) = fs::symlink_metadata(recovery_dir)
        && meta.file_type().is_symlink()
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "refusing to write recovery snapshot into symlink directory",
        ));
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
    let meta_bytes =
        serde_json::to_vec(&meta).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    let meta_len = u32::try_from(meta_bytes.len())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "recovery metadata too large"))?;
    let meta_len_bytes = meta_len.to_le_bytes();

    let mut hasher = crate::hash::Sha256::new();
    hasher.update(&meta_len_bytes);
    hasher.update(&meta_bytes);
    for chunk in snapshot.chunks() {
        hasher.update(chunk);
    }
    let digest = hasher.finalize();

    let snap_path = recovery_dir.join(expected_snapshot_filename(doc_id));
    let header_chunks: [&[u8]; 4] = [MAGIC, &digest, &meta_len_bytes, &meta_bytes];
    dream_platform::atomic_write_chunks(
        &snap_path,
        header_chunks.into_iter().chain(snapshot.chunks()),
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

/// A validated pending crash-recovery snapshot or delta journal loaded from disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingRecovery {
    pub doc_id: String,
    pub original_path: Option<PathBuf>,
    pub bytes: Vec<u8>,
    /// For `>64 MiB` disk-backed Piece-Table files, stores validated `(start, end, inserted)`
    /// deltas instead of materializing hundreds of MiB into `bytes` (zero OOM recovery!).
    pub replayed_deltas: Option<Vec<(usize, usize, Vec<u8>)>>,
    pub snapshot_path: PathBuf,
    /// `true` when a delta journal stopped early at a truncated or checksum-corrupted tail
    /// record so frontends can warn the user that the latest unsaved edits may be missing.
    pub partial_recovery: bool,
    /// Number of trailing journal bytes discarded when `partial_recovery` is `true`.
    pub discarded_tail_bytes: u64,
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
    if buf.is_file_backed() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "cannot snapshot read-only file-backed buffer",
        ));
    }
    if let Ok(meta) = fs::symlink_metadata(recovery_dir)
        && meta.file_type().is_symlink() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "refusing to write recovery snapshot into symlink directory",
            ));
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
        if !meta.file_type().is_file() {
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
        let parsed = if ext == Some("dream-journal") {
            if meta.len() > MAX_RECOVERY_JOURNAL_BYTES {
                continue;
            }
            parse_and_replay_journal_from_file(&path, meta.len())
        } else {
            if meta.len() > MAX_RECOVERY_SNAPSHOT_BYTES {
                continue;
            }
            if total_read.saturating_add(meta.len()) > MAX_TOTAL_RECOVERY_BYTES {
                continue;
            }
            total_read += meta.len();
            let Ok(data) = fs::read(&path) else {
                continue;
            };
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

fn decode_binary_deltas(payload: &[u8]) -> Option<Vec<JournalDelta>> {
    if payload.len() < 4 {
        return None;
    }
    let count = u32::from_le_bytes(payload[..4].try_into().ok()?) as usize;
    let mut pos = 4usize;
    let mut out = Vec::with_capacity(count.min(4096));
    for _ in 0..count {
        if pos + 20 > payload.len() {
            return None;
        }
        let start = u64::from_le_bytes(payload[pos..pos + 8].try_into().ok()?) as usize;
        let end = u64::from_le_bytes(payload[pos + 8..pos + 16].try_into().ok()?) as usize;
        let ins_len = u32::from_le_bytes(payload[pos + 16..pos + 20].try_into().ok()?) as usize;
        pos += 20;
        let ins_end = pos.checked_add(ins_len)?;
        if ins_end > payload.len() {
            return None;
        }
        out.push(JournalDelta {
            start,
            end,
            inserted: payload[pos..ins_end].to_vec(),
        });
        pos = ins_end;
    }
    if pos != payload.len() {
        return None;
    }
    Some(out)
}

fn legacy_sha256_path(path: &Path) -> io::Result<(u64, [u8; 32])> {
    use std::io::Read;
    let file = std::fs::File::open(path)?;
    let mut reader = io::BufReader::with_capacity(64 * 1024, file);
    let mut hasher = crate::hash::Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    let mut total = 0u64;
    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        total += n as u64;
    }
    Ok((total, hasher.finalize()))
}

fn parse_and_replay_journal_from_file(
    journal_path: &Path,
    file_len: u64,
) -> Option<PendingRecovery> {
    use std::io::Read;
    const MAX_HEADER_BYTES: usize = 1024 * 1024;
    const MAX_RECORD_BYTES: usize = 32 * 1024 * 1024;

    if file_len < (8 + 32 + 4) as u64 {
        return None;
    }
    let file = fs::File::open(journal_path).ok()?;
    let mut reader = io::BufReader::with_capacity(64 * 1024, file);

    let mut prefix = [0u8; 44];
    reader.read_exact(&mut prefix).ok()?;
    let is_v3 = &prefix[..8] == MAGIC_JOURNAL_V3;
    let is_v2 = &prefix[..8] == MAGIC_JOURNAL_V2;
    let is_v1 = &prefix[..8] == MAGIC_JOURNAL_V1;
    if !is_v3 && !is_v2 && !is_v1 {
        return None;
    }
    let stored_hdr_hash = &prefix[8..40];
    let hdr_len = u32::from_le_bytes(prefix[40..44].try_into().ok()?) as usize;
    if hdr_len > MAX_HEADER_BYTES || (44u64).saturating_add(hdr_len as u64) > file_len {
        return None;
    }
    let mut hdr_buf = vec![0u8; 4 + hdr_len];
    hdr_buf[..4].copy_from_slice(&prefix[40..44]);
    reader.read_exact(&mut hdr_buf[4..]).ok()?;
    if crate::hash::sha256(&hdr_buf) != stored_hdr_hash {
        return None;
    }
    let hdr_json = &hdr_buf[4..];
    let mut pos: u64 = 44 + hdr_len as u64;

    let (doc_id, original_path) = if is_v3 {
        let header: JournalHeader = serde_json::from_slice(hdr_json).ok()?;
        let actual_name = journal_path.file_name().and_then(|n| n.to_str())?;
        if actual_name != expected_journal_filename(&header.doc_id) {
            return None;
        }
        // Verify base file on disk matches 128-bit fast fingerprint; only delete orphans
        // when `original_path` is absolute (never destroy relative journals from another cwd).
        let Ok(on_disk_fp) = DiskFingerprint::from_path(&header.original_path) else {
            if header.original_path.is_absolute() {
                let _ = clear_snapshot(journal_path);
            }
            return None;
        };
        if on_disk_fp != header.base_fingerprint {
            if header.original_path.is_absolute() {
                let _ = clear_snapshot(journal_path);
            }
            return None;
        }
        (header.doc_id, header.original_path)
    } else {
        let header: LegacyJournalHeader = serde_json::from_slice(hdr_json).ok()?;
        let actual_name = journal_path.file_name().and_then(|n| n.to_str())?;
        if actual_name != expected_journal_filename(&header.doc_id) {
            return None;
        }
        let Ok((len, sha)) = legacy_sha256_path(&header.original_path) else {
            if header.original_path.is_absolute() {
                let _ = clear_snapshot(journal_path);
            }
            return None;
        };
        if len != header.base_fingerprint.len || sha != header.base_fingerprint.sha256 {
            if header.original_path.is_absolute() {
                let _ = clear_snapshot(journal_path);
            }
            return None;
        }
        (header.doc_id, header.original_path)
    };

    let mut buf = EditBuffer::load_path(&original_path).ok()?;
    let is_paged = buf.is_file_backed();
    if is_paged {
        buf.allow_large_file_editing();
    }
    let mut applied_any = false;
    let mut partial_recovery = false;
    let mut paged_deltas: Vec<(usize, usize, Vec<u8>)> = Vec::new();
    let is_binary_deltas = is_v3 || is_v2;
    while pos < file_len {
        if file_len - pos < 36 {
            // Truncated trailing record header after a mid-write crash
            partial_recovery = true;
            break;
        }
        let mut rec_hdr = [0u8; 36];
        if reader.read_exact(&mut rec_hdr).is_err() {
            partial_recovery = true;
            break;
        }
        let rec_len = u32::from_le_bytes(rec_hdr[..4].try_into().ok()?) as usize;
        let rec_digest = &rec_hdr[4..36];
        let payload_end = match pos.checked_add(36).and_then(|p| p.checked_add(rec_len as u64)) {
            Some(end) if rec_len <= MAX_RECORD_BYTES && end <= file_len => end,
            _ => {
                // Cleanly stop at a truncated or oversized corrupt tail record
                partial_recovery = true;
                break;
            }
        };
        let mut payload = vec![0u8; rec_len];
        if reader.read_exact(&mut payload).is_err() {
            partial_recovery = true;
            break;
        }
        if crate::hash::sha256(&payload) != rec_digest {
            partial_recovery = true;
            break;
        }
        let Some(deltas) = (if is_binary_deltas {
            decode_binary_deltas(&payload)
        } else {
            serde_json::from_slice::<Vec<JournalDelta>>(&payload).ok()
        }) else {
            partial_recovery = true;
            break;
        };
        for d in deltas {
            if is_paged {
                let caret = crate::CaretSnapshot {
                    anchor: d.start,
                    focus: d.start,
                };
                if buf
                    .commit_transaction(d.start..d.end, &d.inserted, caret, caret)
                    .is_err()
                {
                    return None;
                }
                paged_deltas.push((d.start, d.end, d.inserted));
            } else if buf.replace_raw_bytes(d.start..d.end, &d.inserted).is_err() {
                return None;
            }
            applied_any = true;
        }
        pos = payload_end;
    }

    if !applied_any {
        return None;
    }
    let discarded_tail_bytes = if partial_recovery {
        file_len.saturating_sub(pos)
    } else {
        0
    };
    if is_paged {
        Some(PendingRecovery {
            doc_id,
            original_path: Some(original_path),
            bytes: Vec::new(),
            replayed_deltas: Some(paged_deltas),
            snapshot_path: journal_path.to_path_buf(),
            partial_recovery,
            discarded_tail_bytes,
        })
    } else {
        Some(PendingRecovery {
            doc_id,
            original_path: Some(original_path),
            bytes: buf.raw_bytes(),
            replayed_deltas: None,
            snapshot_path: journal_path.to_path_buf(),
            partial_recovery,
            discarded_tail_bytes,
        })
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
        replayed_deltas: None,
        snapshot_path,
        partial_recovery: false,
        discarded_tail_bytes: 0,
    })
}
