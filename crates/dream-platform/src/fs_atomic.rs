use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};

#[cfg(not(target_arch = "wasm32"))]
use std::fmt;
#[cfg(not(target_arch = "wasm32"))]
use std::fs::{self, File, OpenOptions};
#[cfg(not(target_arch = "wasm32"))]
use std::io::Write;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::atomic::{AtomicU64, Ordering};

/// Errors returned by [`atomic_write_bytes`].
#[cfg(not(target_arch = "wasm32"))]
#[derive(Debug)]
#[non_exhaustive]
pub enum SaveError {
    /// Target file is marked read-only; refusing to silently overwrite permissions.
    ReadOnlyTarget(PathBuf),
    /// Target path has no valid parent directory.
    InvalidTarget(PathBuf),
    /// Underlying I/O error.
    Io(io::Error),
}

#[cfg(not(target_arch = "wasm32"))]
impl fmt::Display for SaveError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ReadOnlyTarget(p) => write!(f, "target file is read-only: {}", p.display()),
            Self::InvalidTarget(p) => write!(f, "invalid target path: {}", p.display()),
            Self::Io(e) => write!(f, "I/O error: {e}"),
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl std::error::Error for SaveError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(e) => Some(e),
            _ => None,
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl From<io::Error> for SaveError {
    fn from(err: io::Error) -> Self {
        Self::Io(err)
    }
}

#[cfg(not(target_arch = "wasm32"))]
static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Atomically writes `data` to `target` using a sibling temp file, `sync_all`,
/// permission preservation, atomic rename, and parent-directory `fsync` (Unix).
///
/// - Refuses read-only targets with [`SaveError::ReadOnlyTarget`].
/// - Follows existing symlinks so the symlink target is updated rather than
///   replacing the symlink itself.
/// - Prioritizes crash-atomicity over preserving hard links on all OSes.
#[cfg(not(target_arch = "wasm32"))]
pub fn atomic_write_bytes(target: &Path, data: &[u8]) -> Result<(), SaveError> {
    atomic_write_chunks(target, [data])
}

/// Atomically writes a stream of byte chunks to `target` without requiring a
/// single contiguous allocation.
#[cfg(not(target_arch = "wasm32"))]
pub fn atomic_write_chunks<'a>(
    target: &Path,
    chunks: impl IntoIterator<Item = &'a [u8]>,
) -> Result<(), SaveError> {
    let resolved = resolve_symlink_if_present(target)?;
    let parent = match resolved.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        Some(_) => Path::new("."),
        None => return Err(SaveError::InvalidTarget(resolved)),
    };

    let _existing_meta = match fs::metadata(&resolved) {
        Ok(meta) => {
            if meta.permissions().readonly() {
                return Err(SaveError::ReadOnlyTarget(resolved));
            }
            Some(meta)
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => return Err(SaveError::Io(e)),
    };

    let pid = std::process::id();
    let file_name = resolved
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("dream");

    // Create temp file with 0o600 permissions before writing any bytes, retrying
    // with fresh entropy on AlreadyExists to prevent pre-planted temp-name DoS.
    let (mut tmp, tmp_path) = {
        let mut created = None;
        let mut last_err = None;
        for attempt in 0u64..64 {
            let seq = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos() as u64)
                .unwrap_or(0);
            let nonce = nanos.wrapping_mul(6364136223846793005).wrapping_add(seq ^ attempt);
            let candidate = parent.join(format!(".{file_name}.dream-tmp-{pid}-{nonce:016x}"));
            let mut opts = OpenOptions::new();
            opts.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                opts.mode(0o600);
            }
            match opts.open(&candidate) {
                Ok(f) => {
                    created = Some((f, candidate));
                    break;
                }
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                    last_err = Some(e);
                    continue;
                }
                Err(e) => return Err(SaveError::Io(e)),
            }
        }
        match created {
            Some(pair) => pair,
            None => {
                return Err(SaveError::Io(last_err.unwrap_or_else(|| {
                    io::Error::new(io::ErrorKind::AlreadyExists, "could not allocate temp file")
                })));
            }
        }
    };

    let write_res = (|| -> io::Result<()> {
        for chunk in chunks {
            tmp.write_all(chunk)?;
        }
        tmp.sync_all()?;

        #[cfg(unix)]
        if let Some(meta) = &_existing_meta {
            use std::os::unix::fs::PermissionsExt;
            let mode = meta.permissions().mode() & 0o777;
            fs::set_permissions(&tmp_path, fs::Permissions::from_mode(mode))?;
        }

        drop(tmp);
        rename_with_windows_sharing_retry(&tmp_path, &resolved)?;

        #[cfg(unix)]
        if let Ok(dir) = File::open(parent) {
            let _ = dir.sync_all();
        }
        Ok(())
    })();

    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(SaveError::Io(err));
    }

    Ok(())
}

/// Renames `from` over `to`. On Windows, retries up to 3 times with short backoff ONLY
/// for transient file-sharing/lock violations (`ERROR_SHARING_VIOLATION = 32`,
/// `ERROR_LOCK_VIOLATION = 33`) caused by AV/SearchIndexer — never retrying general
/// `ERROR_ACCESS_DENIED` (5) so real ACL errors fail immediately.
#[cfg(not(target_arch = "wasm32"))]
fn rename_with_windows_sharing_retry(from: &Path, to: &Path) -> io::Result<()> {
    #[cfg(windows)]
    {
        const ERROR_SHARING_VIOLATION: i32 = 32;
        const ERROR_LOCK_VIOLATION: i32 = 33;
        for attempt in 0u64..4 {
            match fs::rename(from, to) {
                Ok(()) => return Ok(()),
                Err(e)
                    if attempt < 3
                        && matches!(
                            e.raw_os_error(),
                            Some(ERROR_SHARING_VIOLATION | ERROR_LOCK_VIOLATION)
                        ) =>
                {
                    std::thread::sleep(std::time::Duration::from_millis(15 * (attempt + 1)));
                }
                Err(e) => return Err(e),
            }
        }
        fs::rename(from, to)
    }
    #[cfg(not(windows))]
    {
        fs::rename(from, to)
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn resolve_symlink_if_present(target: &Path) -> io::Result<PathBuf> {
    match fs::symlink_metadata(target) {
        Ok(meta) if meta.file_type().is_symlink() => fs::canonicalize(target),
        Ok(_) => Ok(target.to_path_buf()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(target.to_path_buf()),
        Err(e) => Err(e),
    }
}

/// Opens `path` for shared read-only positional access.
///
/// Uses plain `std::fs::File::open` (without overriding `share_mode`), which
/// preserves Rust's default `FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE`
/// on Windows so external tools (`git checkout`, formatters) never hit sharing
/// violations while a file is open for paging.
#[cfg(not(target_arch = "wasm32"))]
pub fn open_shared_read(path: &Path) -> io::Result<File> {
    File::open(path)
}

/// Opens an existing file for append while atomically refusing symlinks
/// (`O_NOFOLLOW` on Unix; `symlink_metadata` check on Windows).
#[cfg(not(target_arch = "wasm32"))]
pub fn open_append_nofollow(path: &Path) -> io::Result<File> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        fs::OpenOptions::new()
            .append(true)
            .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32)
            .open(path)
    }
    #[cfg(not(unix))]
    {
        let meta = fs::symlink_metadata(path)?;
        if meta.file_type().is_symlink() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("refusing to append through symlink: {}", path.display()),
            ));
        }
        fs::OpenOptions::new().append(true).open(path)
    }
}

/// Reads up to `buf.len()` bytes starting at `offset` without mutating the file
/// cursor. Returns the number of bytes read (`< buf.len()` only on EOF).
#[cfg(not(target_arch = "wasm32"))]
pub fn read_at_exact_or_eof(file: &File, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
    let mut total = 0usize;
    while total < buf.len() {
        let pos = offset.saturating_add(total as u64);
        let n = read_at_once(file, pos, &mut buf[total..])?;
        if n == 0 {
            break;
        }
        total += n;
    }
    Ok(total)
}

#[cfg(all(not(target_arch = "wasm32"), unix))]
fn read_at_once(file: &File, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
    use std::os::unix::fs::FileExt;
    file.read_at(buf, offset)
}

#[cfg(all(not(target_arch = "wasm32"), windows))]
fn read_at_once(file: &File, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
    use std::os::windows::fs::FileExt;
    file.seek_read(buf, offset)
}

/// Minimal filesystem abstraction so `dream-kernel` and `dream-buffer` can run
/// on both native OSes and `wasm32-unknown-unknown`.
pub trait PlatformFs {
    fn read(&self, path: &Path) -> io::Result<Vec<u8>>;
    fn write(&mut self, path: &Path, data: &[u8]) -> io::Result<()>;
    fn exists(&self, path: &Path) -> bool;
    fn remove_file(&mut self, path: &Path) -> io::Result<()>;
}

/// Native OS filesystem backend backed by `std::fs` and [`atomic_write_bytes`].
#[cfg(not(target_arch = "wasm32"))]
#[derive(Debug, Default, Clone, Copy)]
pub struct NativeFs;

#[cfg(not(target_arch = "wasm32"))]
impl PlatformFs for NativeFs {
    fn read(&self, path: &Path) -> io::Result<Vec<u8>> {
        fs::read(path)
    }

    fn write(&mut self, path: &Path, data: &[u8]) -> io::Result<()> {
        atomic_write_bytes(path, data).map_err(|e| match e {
            SaveError::ReadOnlyTarget(p) => io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("read-only target: {}", p.display()),
            ),
            SaveError::InvalidTarget(p) => io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("invalid target: {}", p.display()),
            ),
            SaveError::Io(io_err) => io_err,
        })
    }

    fn exists(&self, path: &Path) -> bool {
        path.exists()
    }

    fn remove_file(&mut self, path: &Path) -> io::Result<()> {
        fs::remove_file(path)
    }
}

/// In-memory [`PlatformFs`] backend for `wasm32-unknown-unknown` and deterministic tests.
#[derive(Debug, Default, Clone)]
pub struct MemoryFs {
    files: HashMap<PathBuf, Vec<u8>>,
}

impl MemoryFs {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }
}

impl PlatformFs for MemoryFs {
    fn read(&self, path: &Path) -> io::Result<Vec<u8>> {
        self.files.get(path).cloned().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                format!("not found: {}", path.display()),
            )
        })
    }

    fn write(&mut self, path: &Path, data: &[u8]) -> io::Result<()> {
        self.files.insert(path.to_path_buf(), data.to_vec());
        Ok(())
    }

    fn exists(&self, path: &Path) -> bool {
        self.files.contains_key(path)
    }

    fn remove_file(&mut self, path: &Path) -> io::Result<()> {
        self.files.remove(path).map(|_| ()).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                format!("not found: {}", path.display()),
            )
        })
    }
}
