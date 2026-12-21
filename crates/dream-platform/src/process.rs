use std::ffi::OsStr;
use std::fmt;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Output, Stdio};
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
    /// Canonical executable path resolved at `mint_scoped` time (re-resolved per mint so
    /// toolchain shim updates like `rustup` are picked up, while blocking PATH hijacks
    /// between mint and spawn).
    allowed_canonical_path: Option<PathBuf>,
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

    /// Returns the canonical executable path bound to a scoped token at mint time, if resolved.
    #[must_use]
    pub fn allowed_canonical_path(&self) -> Option<&Path> {
        self.allowed_canonical_path.as_deref()
    }
}

/// Resolves `program` against the current process `PATH` (or validates an explicit path)
/// to a canonical executable `PathBuf`. Called fresh per `mint_scoped` — never cached
/// globally so toolchain updates (e.g. `rustup` shims) stay current.
#[must_use]
pub fn resolve_executable_in_path(program: &str) -> Option<PathBuf> {
    let p = Path::new(program);
    if p.components().count() > 1 || p.is_absolute() {
        return std::fs::canonicalize(p).ok().filter(|c| c.is_file());
    }
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        if dir.as_os_str().is_empty() || dir == Path::new(".") {
            continue;
        }
        let candidate = dir.join(program);
        if candidate.is_file()
            && let Ok(canon) = std::fs::canonicalize(&candidate)
            && canon.is_file()
        {
            return Some(canon);
        }
        #[cfg(windows)]
        {
            for ext in ["exe", "cmd", "bat"] {
                let with_ext = dir.join(format!("{program}.{ext}"));
                if with_ext.is_file()
                    && let Ok(canon) = std::fs::canonicalize(&with_ext)
                    && canon.is_file()
                {
                    return Some(canon);
                }
            }
        }
    }
    None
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
            allowed_canonical_path: None,
        }
    }

    /// Mints a revocable [`TrustToken`] scoped to a single explicitly-authorized
    /// `allowed_program` (e.g. an LSP server passed via `--lsp`), without granting
    /// blanket workspace trust.
    ///
    /// Resolves `allowed_program` to its canonical executable path fresh at mint time so
    /// subsequent `PATH` rewrites cannot hijack the binary, while toolchain updates on
    /// future mints are picked up cleanly.
    #[must_use]
    pub fn mint_scoped(
        &self,
        workspace_root: PathBuf,
        current_epoch: Arc<AtomicU64>,
        token_epoch: u64,
        allowed_program: String,
    ) -> TrustToken {
        let allowed_canonical_path = resolve_executable_in_path(&allowed_program);
        TrustToken {
            workspace_root,
            current_epoch,
            token_epoch,
            allowed_program: Some(allowed_program),
            allowed_canonical_path,
        }
    }
}

#[cfg(target_os = "macos")]
static HYDRATED_MACOS_PATH: OnceLock<String> = OnceLock::new();

/// On macOS GUI `.app` launches where `PATH` is minimal, queries the user's
/// login shell once with a strict 500 ms timeout cap (preventing slow `.zshrc`
/// scripts from hanging startup) and caches the resulting `PATH`.
///
/// No-op on Linux and Windows.
pub fn hydrate_macos_login_path() {
    #[cfg(target_os = "macos")]
    {
        use std::io::Read;
        use std::time::{Duration, Instant};
        let _ = HYDRATED_MACOS_PATH.get_or_init(|| {
            let shell = crate::default_shell();
            let Ok(mut child) = Command::new(shell)
                .args(["-l", "-c", r#"printf %s "$PATH""#])
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
            else {
                return std::env::var("PATH").unwrap_or_default();
            };
            let deadline = Instant::now() + Duration::from_millis(500);
            loop {
                match child.try_wait() {
                    Ok(Some(status)) => {
                        if status.success()
                            && let Some(mut out) = child.stdout.take()
                        {
                            let mut buf = String::new();
                            if out.read_to_string(&mut buf).is_ok() && !buf.is_empty() {
                                return buf;
                            }
                        }
                        break;
                    }
                    Ok(None) if Instant::now() < deadline => {
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    _ => {
                        let _ = child.kill();
                        let _ = child.wait();
                        break;
                    }
                }
            }
            std::env::var("PATH").unwrap_or_default()
        });
    }
}

/// Error returned when spawning a [`TrustedCommand`] fails either because workspace
/// trust was revoked after construction or due to an OS I/O error.
#[derive(Debug)]
pub enum TrustedSpawnError {
    Trust(TrustError),
    Io(io::Error),
}

impl fmt::Display for TrustedSpawnError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Trust(e) => write!(f, "{e}"),
            Self::Io(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for TrustedSpawnError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Trust(e) => Some(e),
            Self::Io(e) => Some(e),
        }
    }
}

impl From<TrustError> for TrustedSpawnError {
    fn from(err: TrustError) -> Self {
        Self::Trust(err)
    }
}

impl From<io::Error> for TrustedSpawnError {
    fn from(err: io::Error) -> Self {
        Self::Io(err)
    }
}

/// Sealed subprocess builder returned by [`trusted_background_command`] that re-checks
/// workspace trust revocation right at `spawn()` / `output()` / `status()` time.
///
/// Intentionally does not expose `&mut std::process::Command` or `into_inner()`, so a
/// pre-built command can never bypass trust revocation (Emacs `make-process` rule).
#[derive(Debug)]
pub struct TrustedCommand {
    inner: Command,
    status: TrustStatus,
    /// `true` when constructed from a scoped `TrustToken` (blocks `PATH`/`LD_PRELOAD`/`DYLD_*`
    /// env overrides while leaving unscoped workspace/terminal tokens full env freedom).
    is_scoped: bool,
}

fn is_blocked_scoped_env_key(key: &OsStr) -> bool {
    let Some(s) = key.to_str() else {
        return false;
    };
    let upper = s.to_ascii_uppercase();
    matches!(
        upper.as_str(),
        "PATH"
            | "LD_PRELOAD"
            | "LD_LIBRARY_PATH"
            | "LD_AUDIT"
            | "DYLD_INSERT_LIBRARIES"
            | "DYLD_LIBRARY_PATH"
            | "DYLD_FRAMEWORK_PATH"
    )
}

impl TrustedCommand {
    /// Returns `true` iff the originating workspace trust epoch is still active.
    #[must_use]
    pub fn is_active(&self) -> bool {
        self.status.is_active()
    }

    /// Returns the program path passed to [`trusted_background_command`].
    #[must_use]
    pub fn get_program(&self) -> &OsStr {
        self.inner.get_program()
    }

    /// Returns the bound working directory for this command.
    #[must_use]
    pub fn get_current_dir(&self) -> Option<&Path> {
        self.inner.get_current_dir()
    }

    pub fn arg<S: AsRef<OsStr>>(&mut self, arg: S) -> &mut Self {
        self.inner.arg(arg);
        self
    }

    pub fn args<I, S>(&mut self, args: I) -> &mut Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        self.inner.args(args);
        self
    }

    pub fn env<K, V>(&mut self, key: K, val: V) -> &mut Self
    where
        K: AsRef<OsStr>,
        V: AsRef<OsStr>,
    {
        if self.is_scoped && is_blocked_scoped_env_key(key.as_ref()) {
            return self;
        }
        self.inner.env(key, val);
        self
    }

    pub fn envs<I, K, V>(&mut self, vars: I) -> &mut Self
    where
        I: IntoIterator<Item = (K, V)>,
        K: AsRef<OsStr>,
        V: AsRef<OsStr>,
    {
        for (k, v) in vars {
            if self.is_scoped && is_blocked_scoped_env_key(k.as_ref()) {
                continue;
            }
            self.inner.env(k, v);
        }
        self
    }

    pub fn env_remove<K: AsRef<OsStr>>(&mut self, key: K) -> &mut Self {
        self.inner.env_remove(key);
        self
    }

    pub fn env_clear(&mut self) -> &mut Self {
        self.inner.env_clear();
        self
    }

    pub fn stdin<T: Into<Stdio>>(&mut self, cfg: T) -> &mut Self {
        self.inner.stdin(cfg);
        self
    }

    pub fn stdout<T: Into<Stdio>>(&mut self, cfg: T) -> &mut Self {
        self.inner.stdout(cfg);
        self
    }

    pub fn stderr<T: Into<Stdio>>(&mut self, cfg: T) -> &mut Self {
        self.inner.stderr(cfg);
        self
    }

    /// Re-verifies that workspace trust has not been revoked, then spawns the child process.
    pub fn spawn(&mut self) -> Result<Child, TrustedSpawnError> {
        if !self.status.is_active() {
            return Err(TrustedSpawnError::Trust(TrustError::TokenRevoked));
        }
        self.inner.spawn().map_err(TrustedSpawnError::Io)
    }

    /// Re-verifies that workspace trust has not been revoked, then executes and collects output.
    pub fn output(&mut self) -> Result<Output, TrustedSpawnError> {
        if !self.status.is_active() {
            return Err(TrustedSpawnError::Trust(TrustError::TokenRevoked));
        }
        self.inner.output().map_err(TrustedSpawnError::Io)
    }

    /// Re-verifies that workspace trust has not been revoked, then executes and returns exit status.
    pub fn status(&mut self) -> Result<ExitStatus, TrustedSpawnError> {
        if !self.status.is_active() {
            return Err(TrustedSpawnError::Trust(TrustError::TokenRevoked));
        }
        self.inner.status().map_err(TrustedSpawnError::Io)
    }
}

/// Builds a sealed [`TrustedCommand`] requiring an active, unforgeable [`TrustToken`].
///
/// - Checks [`TrustToken::is_active`] and scoped `allowed_program` at construction time,
///   and re-checks [`TrustStatus::is_active`] right at `spawn()` / `output()` / `status()` time.
/// - Binds `current_dir` to [`TrustToken::workspace_root`].
/// - On Windows: sets `CREATE_NO_WINDOW` (`0x0800_0000`) and strips `__COMPAT_LAYER`.
/// - On macOS: injects the hydrated login-shell `PATH` if [`hydrate_macos_login_path`] ran.
pub fn trusted_background_command(
    token: &TrustToken,
    program: impl AsRef<OsStr>,
) -> Result<TrustedCommand, TrustError> {
    if !token.is_active() {
        return Err(TrustError::TokenRevoked);
    }
    let program = program.as_ref();
    let is_scoped = token.allowed_program().is_some();
    if let Some(allowed) = token.allowed_program() {
        let name_matches = program == OsStr::new(allowed);
        let canon_matches = token
            .allowed_canonical_path()
            .is_some_and(|c| program == c.as_os_str());
        if !name_matches && !canon_matches {
            return Err(TrustError::ProgramNotAllowed);
        }
    }

    // For scoped tokens, execute the canonical executable path resolved at mint time
    // so subsequent PATH rewrites cannot redirect execution to a spoofed binary.
    let exec_program: &OsStr = if let Some(canon) = token.allowed_canonical_path() {
        canon.as_os_str()
    } else {
        program
    };
    let mut cmd = Command::new(exec_program);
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

    Ok(TrustedCommand {
        inner: cmd,
        status: token.status_handle(),
        is_scoped,
    })
}
