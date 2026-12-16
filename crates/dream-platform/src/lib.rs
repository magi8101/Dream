#![forbid(unsafe_code)]

//! Cross-OS platform abstractions for Dream's pure-Rust microkernel.

pub mod fs_atomic;
pub mod path_uri;
#[cfg(not(target_arch = "wasm32"))]
pub mod process;
#[cfg(not(target_arch = "wasm32"))]
pub mod shell_detect;

pub use fs_atomic::{MemoryFs, PlatformFs};
#[cfg(not(target_arch = "wasm32"))]
pub use fs_atomic::{
    NativeFs, SaveError, atomic_write_bytes, atomic_write_chunks, open_append_nofollow,
    open_shared_read, read_at_exact_or_eof,
};
pub use path_uri::{PathError, WorkspacePath, strip_windows_verbatim_prefix};
#[cfg(not(target_arch = "wasm32"))]
pub use process::{
    TrustAuthority, TrustError, TrustStatus, TrustToken, TrustedCommand, TrustedSpawnError,
    hydrate_macos_login_path, trusted_background_command,
};
#[cfg(not(target_arch = "wasm32"))]
pub use shell_detect::default_shell;

/// Supported desktop host operating systems.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HostOs {
    Linux,
    MacOs,
    Windows,
    Other,
}

impl HostOs {
    /// Returns the operating system this binary was compiled for.
    #[must_use]
    pub const fn current() -> Self {
        #[cfg(target_os = "linux")]
        {
            Self::Linux
        }
        #[cfg(target_os = "macos")]
        {
            Self::MacOs
        }
        #[cfg(target_os = "windows")]
        {
            Self::Windows
        }
        #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
        {
            Self::Other
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn test_host_os_detected() {
        assert!(matches!(
            HostOs::current(),
            HostOs::Linux | HostOs::MacOs | HostOs::Windows
        ));
    }

    #[test]
    fn test_workspace_path_strips_verbatim_prefix() {
        let raw = Path::new(r"\\?\C:\Users\dev\project\src\main.rs");
        assert_eq!(
            strip_windows_verbatim_prefix(raw).to_string_lossy(),
            r"C:\Users\dev\project\src\main.rs"
        );
        let unc = Path::new(r"\\?\UNC\server\share\file.rs");
        assert_eq!(
            strip_windows_verbatim_prefix(unc).to_string_lossy(),
            r"\\server\share\file.rs"
        );
    }

    #[test]
    fn test_native_file_url_roundtrip() {
        let tmp = std::env::temp_dir().join("dream platform test.rs");
        let wp = WorkspacePath::from_path(&tmp);
        let url = wp.to_file_url().unwrap();
        assert_eq!(WorkspacePath::from_file_url(&url).unwrap(), wp);
    }

    #[test]
    fn test_atomic_write_and_shared_positional_read() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sample.txt");
        atomic_write_bytes(&path, b"hello world").unwrap();
        let f = open_shared_read(&path).unwrap();
        let mut buf = [0u8; 5];
        let n = read_at_exact_or_eof(&f, 6, &mut buf).unwrap();
        assert_eq!(&buf[..n], b"world");

        // Spike 0.3 verification: atomic overwrite while positional handle stays open
        atomic_write_bytes(&path, b"hello dream!!").unwrap();
        let f2 = open_shared_read(&path).unwrap();
        let mut buf2 = [0u8; 7];
        let n2 = read_at_exact_or_eof(&f2, 6, &mut buf2).unwrap();
        assert_eq!(&buf2[..n2], b"dream!!");
    }

    #[test]
    fn test_atomic_write_rejects_readonly_target() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("readonly.txt");
        atomic_write_bytes(&path, b"initial").unwrap();
        let mut perms = std::fs::metadata(&path).unwrap().permissions();
        perms.set_readonly(true);
        std::fs::set_permissions(&path, perms).unwrap();

        let res = atomic_write_bytes(&path, b"overwrite");
        assert!(matches!(res, Err(SaveError::ReadOnlyTarget(_))));

        // Restore writable so tempdir cleanup succeeds on all OSes
        let mut perms = std::fs::metadata(&path).unwrap().permissions();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            perms.set_mode(0o644);
        }
        #[cfg(not(unix))]
        {
            #[allow(clippy::permissions_set_readonly_false)]
            perms.set_readonly(false);
        }
        std::fs::set_permissions(&path, perms).unwrap();
    }

    #[test]
    fn test_trust_authority_take_once() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicU64, Ordering};
        let auth = TrustAuthority::take_once().expect("first claim succeeds");
        assert!(TrustAuthority::take_once().is_none(), "second claim fails");
        let epoch = Arc::new(AtomicU64::new(1));
        let root = std::env::temp_dir();
        let token = auth.mint(root.clone(), Arc::clone(&epoch), 1);
        let mut cmd = trusted_background_command(&token, "echo").unwrap();
        assert_eq!(cmd.get_program(), "echo");
        assert_eq!(cmd.get_current_dir(), Some(root.as_path()));
        // Revoking trust (epoch -> 0) invalidates BOTH new commands AND already-built commands!
        epoch.store(0, Ordering::Release);
        assert!(matches!(
            cmd.spawn(),
            Err(TrustedSpawnError::Trust(TrustError::TokenRevoked))
        ));
        assert!(matches!(
            cmd.output(),
            Err(TrustedSpawnError::Trust(TrustError::TokenRevoked))
        ));
        assert_eq!(
            trusted_background_command(&token, "echo").unwrap_err(),
            TrustError::TokenRevoked
        );
        // Re-trusting under a new epoch (epoch -> 2) must NOT resurrect old token
        epoch.store(2, Ordering::Release);
        assert_eq!(
            trusted_background_command(&token, "echo").unwrap_err(),
            TrustError::TokenRevoked
        );
    }

    #[test]
    fn test_memory_fs_roundtrip() {
        let mut fs = MemoryFs::new();
        let p = Path::new("/virtual/test.txt");
        assert!(!fs.exists(p));
        fs.write(p, b"abc").unwrap();
        assert!(fs.exists(p));
        assert_eq!(fs.read(p).unwrap(), b"abc");
        fs.remove_file(p).unwrap();
        assert!(!fs.exists(p));
    }
}
