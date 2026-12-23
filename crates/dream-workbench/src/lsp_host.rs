//! Workspace-scoped LSP lifecycle manager with explicit trust gating, exponential
//! crash-restart backoff, clean shutdown on workspace switch/`Drop`, and VS Code-style
//! diagnostic aggregation over `dream_kernel::DecorationItem`.

use dream_sdk::kernel::{
    BufferId, DecorationItem, DecorationKind, Kernel, PositionEncoding, WorkspaceId,
};
use dream_sdk::lsp::{LspClient, LspComponent};
use dream_sdk::platform::WorkspacePath;
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Diagnostic severity matching VS Code Problems & editor squiggle colors.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum DiagnosticSeverity {
    Error,
    Warning,
    Info,
}

/// Flattened, line-indexed diagnostic entry for the Problems panel, hover cards,
/// and post-shape canvas squiggle overlays.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiagnosticEntry {
    pub buffer_id: BufferId,
    pub file_name: String,
    pub path: Option<PathBuf>,
    pub severity: DiagnosticSeverity,
    pub byte_range: std::ops::Range<usize>,
    pub line_0based: usize,
    pub col_0based: usize,
    pub message: String,
}

/// Workspace-wide diagnostic totals for the bottom-left VS Code status bar pill (`⊗ N  ⚠ M`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DiagnosticCounts {
    pub errors: usize,
    pub warnings: usize,
    pub infos: usize,
}

impl DiagnosticCounts {
    #[must_use]
    pub const fn total(self) -> usize {
        self.errors + self.warnings + self.infos
    }
}

/// Lifecycle state of the workspace LSP server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LspStatus {
    Disabled,
    Untrusted,
    Stopped,
    Running { server: String },
    Backoff { server: String, attempt: u32 },
    Crashed { server: String, reason: String },
}

/// Exponential restart backoff tracker (1s -> 2s -> 4s -> 8s -> 16s, max 5 restarts in 60s).
#[derive(Debug, Default)]
pub struct LspBackoff {
    recent_failures: VecDeque<Instant>,
    next_allowed_at: Option<Instant>,
}

impl LspBackoff {
    pub const MAX_FAILURES_PER_MINUTE: usize = 5;

    /// Records a server failure at `now` and returns the backoff delay, or `None` if
    /// the crash budget (5 failures in 60 s) is exhausted.
    pub fn record_failure(&mut self, now: Instant) -> Option<Duration> {
        let cutoff = now.checked_sub(Duration::from_secs(60)).unwrap_or(now);
        while self.recent_failures.front().is_some_and(|t| *t < cutoff) {
            self.recent_failures.pop_front();
        }
        self.recent_failures.push_back(now);
        let count = self.recent_failures.len();
        if count > Self::MAX_FAILURES_PER_MINUTE {
            self.next_allowed_at = None;
            return None;
        }
        let secs = 1u64 << (count.saturating_sub(1).min(4));
        let delay = Duration::from_secs(secs);
        self.next_allowed_at = Some(now + delay);
        Some(delay)
    }

    /// Returns `true` if a restart attempt is permitted at `now`.
    #[must_use]
    pub fn can_attempt(&self, now: Instant) -> bool {
        self.next_allowed_at.is_none_or(|t| now >= t)
    }

    #[must_use]
    pub fn recent_count(&self) -> u32 {
        self.recent_failures.len() as u32
    }

    pub fn reset(&mut self) {
        self.recent_failures.clear();
        self.next_allowed_at = None;
    }
}

/// Manages a single workspace-scoped [`LspClient`] with explicit trust gating and clean teardown.
pub struct LspHost {
    workspace_id: Option<WorkspaceId>,
    component_id: Option<dream_sdk::kernel::ComponentId>,
    trusted: bool,
    status: LspStatus,
    client: Option<LspClient>,
    active_command: Option<String>,
    opened_docs: HashMap<BufferId, String>,
    backoff: LspBackoff,
}

impl std::fmt::Debug for LspHost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LspHost")
            .field("trusted", &self.trusted)
            .field("status", &self.status)
            .field("active_command", &self.active_command)
            .field("opened_docs", &self.opened_docs.len())
            .finish()
    }
}

impl Default for LspHost {
    fn default() -> Self {
        Self::new()
    }
}

impl LspHost {
    #[must_use]
    pub fn new() -> Self {
        Self {
            workspace_id: None,
            component_id: None,
            trusted: false,
            status: LspStatus::Untrusted,
            client: None,
            active_command: None,
            opened_docs: HashMap::new(),
            backoff: LspBackoff::default(),
        }
    }

    #[must_use]
    pub fn is_trusted(&self) -> bool {
        self.trusted
    }

    #[must_use]
    pub fn status(&self) -> &LspStatus {
        &self.status
    }

    /// Stops any active language server (sending `shutdown` + `exit` + `kill()` via `LspClient::drop`)
    /// and revokes workspace trust on `kernel`.
    pub fn stop(&mut self, kernel: &mut Kernel) {
        self.client = None;
        self.active_command = None;
        self.opened_docs.clear();
        if let Some(ws) = self.workspace_id {
            let _ = kernel.set_workspace_trusted(ws, false);
        }
        self.trusted = false;
        self.status = LspStatus::Untrusted;
    }

    /// Resets host for a newly opened workspace folder (cleanly killing any prior server).
    pub fn reset_for_workspace(&mut self, kernel: &mut Kernel) {
        self.stop(kernel);
        if let Some(ws) = self.workspace_id.take() {
            let _ = kernel.close_workspace(ws);
        }
        self.backoff.reset();
    }

    /// Explicitly trusts `workspace_root` and starts `command_line` (e.g. `"rust-analyzer"` or
    /// `"pyright-langserver --stdio"`), gated by a scoped `TrustToken`.
    pub fn trust_and_start(
        &mut self,
        kernel: &mut Kernel,
        workspace_root: &Path,
        command_line: &str,
    ) -> Result<(), String> {
        let mut parts = command_line.split_whitespace();
        let program = parts
            .next()
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "empty LSP command".to_owned())?;
        let args: Vec<&str> = parts.collect();

        let now = Instant::now();
        if !self.backoff.can_attempt(now) {
            return Err("LSP restart cooling down (backoff active)".to_owned());
        }

        // Stop any existing server cleanly before starting a new one
        self.client = None;
        self.opened_docs.clear();

        let ws_id = match self.workspace_id {
            Some(id) => id,
            None => {
                let id = kernel.open_workspace(workspace_root.to_path_buf());
                self.workspace_id = Some(id);
                id
            }
        };

        let comp_id = match self.component_id {
            Some(id) => id,
            None => {
                let id = kernel.register_component(LspComponent);
                self.component_id = Some(id);
                id
            }
        };

        kernel
            .set_workspace_trusted(ws_id, true)
            .map_err(|e| format!("failed to trust workspace: {e}"))?;
        let token = kernel
            .mint_explicit_command_token(ws_id, program)
            .map_err(|e| format!("failed to mint scoped trust token for `{program}`: {e}"))?;
        let inbox = kernel.inbox();

        let root_uri = WorkspacePath::from_path(workspace_root)
            .to_file_url()
            .map(|u| u.to_string())
            .unwrap_or_else(|_| format!("file://{}", workspace_root.display()));

        match LspClient::spawn(&token, program, args, comp_id, inbox) {
            Ok(client) => {
                if let Err(err) = client.send_initialize(&root_uri) {
                    self.record_crash(program, err.to_string());
                    return Err(format!("LSP initialize failed: {err}"));
                }
                self.trusted = true;
                self.client = Some(client);
                self.active_command = Some(command_line.to_owned());
                self.status = LspStatus::Running {
                    server: program.to_owned(),
                };
                self.backoff.reset();
                Ok(())
            }
            Err(err) => {
                self.record_crash(program, err.to_string());
                Err(format!("failed to start `{program}`: {err}"))
            }
        }
    }

    fn record_crash(&mut self, server: &str, reason: String) {
        self.client = None;
        if self.backoff.record_failure(Instant::now()).is_some() {
            self.status = LspStatus::Backoff {
                server: server.to_owned(),
                attempt: self.backoff.recent_count(),
            };
        } else {
            self.status = LspStatus::Crashed {
                server: server.to_owned(),
                reason,
            };
        }
    }

    /// Notifies the active LSP server when a file-backed buffer is opened or changed.
    pub fn sync_buffer(&mut self, kernel: &mut Kernel, buffer_id: BufferId, path: &Path) {
        let Some(ref client) = self.client else {
            return;
        };
        if kernel.is_file_backed(buffer_id).unwrap_or(true) {
            // Never stream >64 MiB disk-paged files into a language server.
            return;
        }
        let Ok(snapshot) = kernel.snapshot_buffer(buffer_id) else {
            return;
        };
        let lang_id = lsp_language_id_for_path(path);

        let res = if let Some(uri) = self.opened_docs.get(&buffer_id) {
            client.did_change_full(uri, snapshot)
        } else {
            match client.did_open(path, lang_id, buffer_id, snapshot) {
                Ok(uri) => {
                    self.opened_docs.insert(buffer_id, uri);
                    Ok(())
                }
                Err(err) => Err(err),
            }
        };
        if let Err(err) = res {
            let server = self
                .active_command
                .as_deref()
                .and_then(|c| c.split_whitespace().next())
                .unwrap_or("lsp")
                .to_owned();
            self.record_crash(&server, err.to_string());
        }
    }

    /// Notifies the active LSP server that `buffer_id` was saved.
    pub fn notify_save(&mut self, buffer_id: BufferId) {
        if let (Some(client), Some(uri)) = (&self.client, self.opened_docs.get(&buffer_id)) {
            let _ = client.did_save(uri);
        }
    }

    /// Notifies the active LSP server that `buffer_id` was closed.
    pub fn notify_close(&mut self, buffer_id: BufferId) {
        if let Some(uri) = self.opened_docs.remove(&buffer_id)
            && let Some(ref client) = self.client
        {
            let _ = client.did_close(&uri);
        }
    }
}

/// Maps a file path extension to its standard LSP `languageId`.
#[must_use]
pub fn lsp_language_id_for_path(path: &Path) -> &'static str {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("rs") => "rust",
        Some("py" | "pyi") => "python",
        Some("ts") => "typescript",
        Some("tsx") => "typescriptreact",
        Some("js" | "mjs" | "cjs") => "javascript",
        Some("jsx") => "javascriptreact",
        Some("json") => "json",
        Some("toml") => "toml",
        Some("md" | "mdx") => "markdown",
        Some("c" | "h") => "c",
        Some("cpp" | "cc" | "cxx" | "hpp") => "cpp",
        Some("go") => "go",
        Some("sh" | "bash" | "zsh") => "shellscript",
        Some("html" | "htm") => "html",
        Some("css") => "css",
        _ => "plaintext",
    }
}

/// Converts a kernel [`DecorationKind`] into a [`DiagnosticSeverity`] if it is a diagnostic.
#[must_use]
pub fn diagnostic_severity_of(kind: &DecorationKind) -> Option<DiagnosticSeverity> {
    match kind {
        DecorationKind::Error => Some(DiagnosticSeverity::Error),
        DecorationKind::Warning => Some(DiagnosticSeverity::Warning),
        DecorationKind::Info | DecorationKind::Hint => Some(DiagnosticSeverity::Info),
        _ => None,
    }
}

/// Collects all diagnostic [`DecorationItem`]s for a single buffer.
#[must_use]
pub fn collect_buffer_diagnostics(
    kernel: &Kernel,
    buffer_id: BufferId,
    file_name: &str,
    path: Option<PathBuf>,
) -> Vec<DiagnosticEntry> {
    let items: Vec<DecorationItem> = kernel.decorations_for(buffer_id).unwrap_or_default();
    if items.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    for item in items {
        let Some(severity) = diagnostic_severity_of(&item.kind) else {
            continue;
        };
        let pos = kernel
            .byte_to_pos(buffer_id, item.range.start, PositionEncoding::Utf8Bytes)
            .ok();
        let (line_0based, col_0based) = pos
            .map(|p| (p.line as usize, p.col as usize))
            .unwrap_or((0, 0));
        out.push(DiagnosticEntry {
            buffer_id,
            file_name: file_name.to_owned(),
            path: path.clone(),
            severity,
            byte_range: item.range.clone(),
            line_0based,
            col_0based,
            message: item
                .message
                .clone()
                .unwrap_or_else(|| "Diagnostic".to_owned()),
        });
    }
    out.sort_by(|a, b| {
        a.severity
            .cmp(&b.severity)
            .then_with(|| a.line_0based.cmp(&b.line_0based))
            .then_with(|| a.col_0based.cmp(&b.col_0based))
    });
    out
}

/// Counts `(errors, warnings, infos)` across a slice of diagnostic entries.
#[must_use]
pub fn count_diagnostics(entries: &[DiagnosticEntry]) -> DiagnosticCounts {
    let mut c = DiagnosticCounts::default();
    for e in entries {
        match e.severity {
            DiagnosticSeverity::Error => c.errors += 1,
            DiagnosticSeverity::Warning => c.warnings += 1,
            DiagnosticSeverity::Info => c.infos += 1,
        }
    }
    c
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lsp_backoff_exponential_and_caps_at_five_failures_per_minute() {
        let mut backoff = LspBackoff::default();
        let t0 = Instant::now();
        assert_eq!(backoff.record_failure(t0), Some(Duration::from_secs(1)));
        assert!(!backoff.can_attempt(t0 + Duration::from_millis(500)));
        assert!(backoff.can_attempt(t0 + Duration::from_secs(1)));

        assert_eq!(
            backoff.record_failure(t0 + Duration::from_secs(2)),
            Some(Duration::from_secs(2))
        );
        assert_eq!(
            backoff.record_failure(t0 + Duration::from_secs(5)),
            Some(Duration::from_secs(4))
        );
        assert_eq!(
            backoff.record_failure(t0 + Duration::from_secs(10)),
            Some(Duration::from_secs(8))
        );
        assert_eq!(
            backoff.record_failure(t0 + Duration::from_secs(20)),
            Some(Duration::from_secs(16))
        );
        // 6th failure inside 60s exhausts retry budget -> Crashed state
        assert_eq!(backoff.record_failure(t0 + Duration::from_secs(40)), None);

        backoff.reset();
        assert!(backoff.can_attempt(t0 + Duration::from_secs(41)));
    }
}
