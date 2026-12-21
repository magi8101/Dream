//! Centralized, OS-native Dream directories (`config`, `state`, `cache`, `recovery`, `extensions`)
//! with private `0o700` directory creation on Unix.

use std::io;
use std::path::{Path, PathBuf};

/// Standard Dream user directories resolved for the active OS.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DreamDirs {
    pub config_dir: PathBuf,
    pub state_dir: PathBuf,
    pub cache_dir: PathBuf,
    pub recovery_dir: PathBuf,
    pub extensions_dir: PathBuf,
}

impl DreamDirs {
    /// Resolves OS-native Dream directories without touching disk.
    ///
    /// - **Linux/Unix:** XDG (`$XDG_CONFIG_HOME/dream`, `$XDG_STATE_HOME/dream`, `$XDG_CACHE_HOME/dream`)
    /// - **macOS:** `~/Library/Application Support/Dream` (config/state/extensions) & `~/Library/Caches/Dream`
    /// - **Windows:** `%APPDATA%\Dream` (config) & `%LOCALAPPDATA%\Dream` (state/cache/recovery/extensions)
    #[must_use]
    pub fn resolve() -> Self {
        #[cfg(target_os = "windows")]
        {
            let roaming = std::env::var_os("APPDATA")
                .map(PathBuf::from)
                .unwrap_or_else(std::env::temp_dir);
            let local = std::env::var_os("LOCALAPPDATA")
                .map(PathBuf::from)
                .unwrap_or_else(|| roaming.clone());
            let config_dir = roaming.join("Dream");
            let state_dir = local.join("Dream");
            let cache_dir = state_dir.join("Cache");
            let recovery_dir = state_dir.join("Recovery");
            let extensions_dir = state_dir.join("Extensions");
            Self {
                config_dir,
                state_dir,
                cache_dir,
                recovery_dir,
                extensions_dir,
            }
        }

        #[cfg(target_os = "macos")]
        {
            let home = std::env::var_os("HOME")
                .map(PathBuf::from)
                .unwrap_or_else(std::env::temp_dir);
            let app_support = home
                .join("Library")
                .join("Application Support")
                .join("Dream");
            let cache_dir = home.join("Library").join("Caches").join("Dream");
            Self {
                config_dir: app_support.clone(),
                state_dir: app_support.clone(),
                cache_dir,
                recovery_dir: app_support.join("recovery"),
                extensions_dir: app_support.join("extensions"),
            }
        }

        #[cfg(not(any(target_os = "windows", target_os = "macos")))]
        {
            let home = std::env::var_os("HOME")
                .map(PathBuf::from)
                .unwrap_or_else(std::env::temp_dir);
            let config_dir = std::env::var_os("XDG_CONFIG_HOME")
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
                .unwrap_or_else(|| home.join(".config"))
                .join("dream");
            let state_dir = std::env::var_os("XDG_STATE_HOME")
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
                .unwrap_or_else(|| home.join(".local").join("state"))
                .join("dream");
            let cache_dir = std::env::var_os("XDG_CACHE_HOME")
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
                .unwrap_or_else(|| home.join(".cache"))
                .join("dream");
            let recovery_dir = state_dir.join("recovery");
            let extensions_dir = state_dir.join("extensions");
            Self {
                config_dir,
                state_dir,
                cache_dir,
                recovery_dir,
                extensions_dir,
            }
        }
    }

    /// Returns the default `session.conf` path inside `state_dir`.
    #[must_use]
    pub fn session_file(&self) -> PathBuf {
        self.state_dir.join("session.conf")
    }
}

/// Creates `dir` (and parents) and enforces owner-only `0o700` permissions on Unix.
pub fn ensure_private_dir(dir: &Path) -> io::Result<()> {
    std::fs::create_dir_all(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}
