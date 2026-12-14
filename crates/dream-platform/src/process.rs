use std::ffi::OsStr;
use std::fmt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
#[cfg(target_os = "macos")]
use std::sync::OnceLock;

static AUTHORITY_CLAIMED: AtomicBool = AtomicBool::new(false);

/// Error returned when a [`TrustToken`] can no longer authorize a subprocess.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrustError {
    TokenRevoked,
    ProgramNotAllowed,
}

impl fmt::Display for TrustError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TokenRevoked => write!(f, "workspace trust token has been revoked"),
            Self::ProgramNotAllowed => {
                write!(f, "program is not permitted by this scoped trust token")
            }
        }
    }
}

impl std::error::Error for TrustError {}

/// Singleton capability claimed once by `dream-kernel` at startup to mint
/// [`TrustToken`] values for trusted workspaces.
#[derive(Debug)]
pub struct TrustAuthority(());

/// Unforgeable, epoch-stamped revocable token proving a specific workspace was
/// explicitly trusted by the user during `token_epoch`.
///
/// Revoking trust resets the workspace epoch to `0`; re-trusting mints a new
/// epoch, so previously revoked tokens stay permanently dead.
#[derive(Debug)]
pub struct TrustToken {
    workspace_root: PathBuf,
    current_epoch: Arc<AtomicU64>,
    token_epoch: u64,
    /// When `Some(prog)`, this token only authorizes spawning `prog` (scoped CLI/LSP consent)
    /// without granting blanket workspace trust.
    allowed_program: Option<String>,
}

/// Read-only liveness handle for checking whether a [`TrustToken`]'s trust epoch
/// is still active (cannot authorize new commands on its own).
#[derive(Debug, Clone)]
pub struct TrustStatus {
    current_epoch: Arc<AtomicU64>,
    token_epoch: u64,
}

impl TrustStatus {
    /// Returns `true` while the originating workspace remains in the same trust epoch.
    #[must_use]
    pub fn is_active(&self) -> bool {
        self.token_epoch != 0 && self.current_epoch.load(Ordering::Acquire) == self.token_epoch
    }
}

impl TrustToken {
    /// Returns `true` iff the bound workspace is still in the exact trust epoch
    /// during which this token was minted.
    #[must_use]
    pub fn is_active(&self) -> bool {
        self.token_epoch != 0 && self.current_epoch.load(Ordering::Acquire) == self.token_epoch
    }

    /// Returns a read-only [`TrustStatus`] handle for live revocation checks on
    /// long-running background workers (e.g. LSP servers).
    #[must_use]
    pub fn status_handle(&self) -> TrustStatus {
        TrustStatus {
            current_epoch: Arc::clone(&self.current_epoch),
            token_epoch: self.token_epoch,
        }
    }

    /// Returns the workspace root directory bound to this token.
    #[must_use]
    pub fn workspace_root(&self) -> &Path {
        &self.workspace_root
    }

    /// Returns the single program name this token is scoped to, or `None` for a
    /// full workspace trust token.
    #[must_use]
    pub fn allowed_program(&self) -> Option<&str> {
        self.allowed_program.as_deref()
    }
}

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

    /// Mints a revocable [`TrustToken`] bound to `workspace_root` and `token_epoch`.
    #[must_use]
    pub fn mint(
        &self,
        workspace_root: PathBuf,
        current_epoch: Arc<AtomicU64>,
        token_epoch: u64,
    ) -> TrustToken {
        TrustToken {
            workspace_root,
            current_epoch,
            token_epoch,
            allowed_program: None,
        }
    }

    /// Mints a revocable [`TrustToken`] scoped to a single explicitly-authorized
    /// `allowed_program` (e.g. an LSP server passed via `--lsp`), without granting
    /// blanket workspace trust.
    #[must_use]
    pub fn mint_scoped(
        &self,
        workspace_root: PathBuf,
        current_epoch: Arc<AtomicU64>,
        token_epoch: u64,
        allowed_program: String,
    ) -> TrustToken {
        TrustToken {
            workspace_root,
            current_epoch,
            token_epoch,
            allowed_program: Some(allowed_program),
        }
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

/// Builds a background subprocess [`Command`] requiring an active, unforgeable [`TrustToken`].
///
/// - Checks [`TrustToken::is_active`] and returns [`TrustError::TokenRevoked`] if workspace
///   trust was revoked after the token was minted.
/// - Binds `current_dir` to [`TrustToken::workspace_root`].
/// - On Windows: sets `CREATE_NO_WINDOW` (`0x0800_0000`) and strips `__COMPAT_LAYER`.
/// - On macOS: injects the hydrated login-shell `PATH` if [`hydrate_macos_login_path`] ran.
pub fn trusted_background_command(
    token: &TrustToken,
    program: impl AsRef<OsStr>,
) -> Result<Command, TrustError> {
    if !token.is_active() {
        return Err(TrustError::TokenRevoked);
    }
    let program = program.as_ref();
    if let Some(allowed) = token.allowed_program()
        && program != OsStr::new(allowed)
    {
        return Err(TrustError::ProgramNotAllowed);
    }

    let mut cmd = Command::new(program);
    cmd.current_dir(token.workspace_root());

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

    Ok(cmd)
}
