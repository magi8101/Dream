use std::ffi::OsStr;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(target_os = "macos")]
use std::sync::OnceLock;

static AUTHORITY_CLAIMED: AtomicBool = AtomicBool::new(false);

/// Singleton capability claimed once by `dream-kernel` at startup to mint
/// [`TrustToken`] values for trusted workspaces.
#[derive(Debug)]
pub struct TrustAuthority(());

/// Unforgeable token proving a workspace has been explicitly trusted by the user.
#[derive(Debug)]
pub struct TrustToken(());

impl TrustAuthority {
    /// Claims the global `TrustAuthority` once per process.
    ///
    /// Subsequent calls return `None`, preventing components from forging
    /// [`TrustToken`] instances.
    #[must_use]
    pub fn take_once() -> Option<Self> {
        if AUTHORITY_CLAIMED
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
        {
            Some(Self(()))
        } else {
            None
        }
    }

    /// Mints a [`TrustToken`] authorizing a subprocess launch for a trusted workspace.
    #[must_use]
    pub fn mint(&self) -> TrustToken {
        TrustToken(())
    }
}

#[cfg(target_os = "macos")]
static HYDRATED_MACOS_PATH: OnceLock<String> = OnceLock::new();

/// On macOS GUI `.app` launches where `PATH` is minimal, queries the user's
/// login shell once off-thread and caches the resulting `PATH`.
///
/// No-op on Linux and Windows.
pub fn hydrate_macos_login_path() {
    #[cfg(target_os = "macos")]
    {
        let _ = HYDRATED_MACOS_PATH.get_or_init(|| {
            let shell = crate::default_shell();
            Command::new(shell)
                .args(["-l", "-c", r#"printf %s "$PATH""#])
                .output()
                .ok()
                .filter(|o| o.status.success())
                .and_then(|o| String::from_utf8(o.stdout).ok())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| std::env::var("PATH").unwrap_or_default())
        });
    }
}

/// Builds a background subprocess [`Command`] requiring an unforgeable [`TrustToken`].
///
/// - On Windows: sets `CREATE_NO_WINDOW` (`0x0800_0000`) and strips `__COMPAT_LAYER`.
/// - On macOS: injects the hydrated login-shell `PATH` if [`hydrate_macos_login_path`] ran.
#[must_use]
pub fn trusted_background_command(_token: &TrustToken, program: impl AsRef<OsStr>) -> Command {
    #[allow(unused_mut)]
    let mut cmd = Command::new(program);

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
        cmd.env_remove("__COMPAT_LAYER");
    }

    #[cfg(target_os = "macos")]
    if let Some(path) = HYDRATED_MACOS_PATH.get() {
        cmd.env("PATH", path);
    }

    cmd
}
