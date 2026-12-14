#![forbid(unsafe_code)]

//! Background Language Server Protocol (LSP) component for Dream.
//!
//! - Implements [`DreamComponent`] so any host (`dream-tui`, `dream-ui`, or a
//!   custom embedder) can plug LSP in without coupling the microkernel to LSP.
//! - Enforces workspace trust strictly via [`dream_platform::trusted_background_command`].
//! - Runs JSON-RPC I/O on background worker threads and delivers UTF-16-mapped
//!   diagnostics and semantic tokens via [`InboxMessage::SetDecorations`].

pub mod jsonrpc;
pub mod utf16;

use dream_kernel::{
    BufferId, BufferRev, CommandDescriptor, ComponentContext, ComponentId, DecorationItem,
    DecorationKind, DreamComponent, InboxMessage, KernelInbox, KernelSnapshot,
};
use dream_platform::{
    TrustError, TrustStatus, TrustToken, TrustedSpawnError, WorkspacePath,
    trusted_background_command,
};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::ffi::OsStr;
use std::fmt;
use std::io::{self, BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Child, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

/// Maximum diagnostics parsed per `publishDiagnostics` notification (applied *before*
/// UTF-16 offset mapping to keep flood handling O(N) and memory-bounded).
pub const MAX_LSP_DIAGNOSTICS: usize = 10_000;

/// Maximum semantic tokens parsed per `semanticTokens/full` response.
pub const MAX_LSP_SEMANTIC_TOKENS: usize = 10_000;

/// Errors returned by [`LspClient`] operations.
#[derive(Debug)]
pub enum LspError {
    Trust(TrustError),
    Io(io::Error),
    ChannelClosed,
}

impl fmt::Display for LspError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Trust(e) => write!(f, "{e}"),
            Self::Io(e) => write!(f, "LSP I/O error: {e}"),
            Self::ChannelClosed => write!(f, "LSP worker channel closed"),
        }
    }
}

impl std::error::Error for LspError {}

impl From<TrustError> for LspError {
    fn from(err: TrustError) -> Self {
        Self::Trust(err)
    }
}

impl From<TrustedSpawnError> for LspError {
    fn from(err: TrustedSpawnError) -> Self {
        match err {
            TrustedSpawnError::Trust(e) => Self::Trust(e),
            TrustedSpawnError::Io(e) => Self::Io(e),
        }
    }
}

impl From<io::Error> for LspError {
    fn from(err: io::Error) -> Self {
        Self::Io(err)
    }
}

/// Pluggable [`DreamComponent`] registering LSP commands in `dream-kernel`.
#[derive(Debug, Default)]
pub struct LspComponent;

impl DreamComponent for LspComponent {
    fn id(&self) -> &'static str {
        "comp-lsp"
    }

    fn on_register(&mut self, ctx: &mut ComponentContext<'_>) {
        ctx.register_command(CommandDescriptor {
            command_id: "lsp.restart".to_owned(),
            title: "LSP: Restart Language Server".to_owned(),
        });
        ctx.register_command(CommandDescriptor {
            command_id: "lsp.diagnostics".to_owned(),
            title: "LSP: Show Buffer Diagnostics".to_owned(),
        });
    }
}

/// Tracked open document state shared between the main thread and the LSP reader thread.
#[derive(Clone)]
struct TrackedDoc {
    buffer_id: BufferId,
    snapshot: KernelSnapshot,
    diagnostics: Vec<DecorationItem>,
    semantic_tokens: Vec<DecorationItem>,
}

/// Standard LSP semantic token legend types mapped to `DecorationKind::Custom("syntax.<type>")`.
const DEFAULT_TOKEN_LEGEND: &[&str] = &[
    "namespace",
    "type",
    "class",
    "enum",
    "interface",
    "struct",
    "typeParameter",
    "parameter",
    "variable",
    "property",
    "enumMember",
    "event",
    "function",
    "method",
    "macro",
    "keyword",
    "modifier",
    "comment",
    "string",
    "number",
    "regexp",
    "operator",
];

enum Outbound {
    Msg(Value),
    ShutdownAndExit { shutdown: Value, exit: Value },
}

/// Background LSP client driving a language server over stdio (or any `Read`/`Write`
/// transport for testing) and pushing diagnostics + semantic tokens into [`KernelInbox`].
pub struct LspClient {
    tx: Mutex<Option<mpsc::Sender<Outbound>>>,
    next_id: AtomicU64,
    init_req_id: Arc<AtomicU64>,
    trust_status: Arc<Mutex<Option<TrustStatus>>>,
    docs: Arc<Mutex<HashMap<String, TrackedDoc>>>,
    pending_semantic_reqs: Arc<Mutex<HashMap<u64, String>>>,
    child: Arc<Mutex<Option<Child>>>,
    writer_thread: Option<JoinHandle<()>>,
    _reader_thread: Option<JoinHandle<()>>,
}

impl LspClient {
    /// Spawns a language server subprocess gated strictly by an active [`TrustToken`].
    ///
    /// Returns [`LspError::Trust`] immediately if workspace trust was revoked.
    /// Also retains a read-only [`TrustStatus`] handle watched every 50 ms so revoking
    /// workspace trust proactively terminates even an idle language server.
    pub fn spawn<S, I>(
        token: &TrustToken,
        program: impl AsRef<OsStr>,
        args: I,
        component_id: ComponentId,
        inbox: KernelInbox,
    ) -> Result<Self, LspError>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        let mut cmd = trusted_background_command(token, program)?;
        cmd.args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());

        let mut child = cmd.spawn()?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| io::Error::other("failed to capture LSP stdin"))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| io::Error::other("failed to capture LSP stdout"))?;

        let client = Self::from_transport(BufReader::new(stdout), stdin, component_id, inbox);
        if let Ok(mut guard) = client.trust_status.lock() {
            *guard = Some(token.status_handle());
        }
        if let Ok(mut guard) = client.child.lock() {
            *guard = Some(child);
        }

        // Kick off LSP initialize handshake using the token's bound workspace root
        let root_uri = WorkspacePath::from_path(token.workspace_root())
            .to_file_url()
            .map(|u| u.to_string())
            .unwrap_or_else(|_| "file:///".to_owned());
        client.send_initialize(&root_uri)?;
        Ok(client)
    }

    /// Creates an [`LspClient`] over any `BufRead` + `Write` transport (used by both
    /// stdio subprocesses and deterministic in-memory integration tests).
    pub fn from_transport<R, W>(
        mut reader: R,
        mut writer: W,
        component_id: ComponentId,
        inbox: KernelInbox,
    ) -> Self
    where
        R: BufRead + Send + 'static,
        W: Write + Send + 'static,
    {
        let (tx, rx) = mpsc::channel::<Outbound>();
        let init_req_id = Arc::new(AtomicU64::new(0));
        let trust_status: Arc<Mutex<Option<TrustStatus>>> = Arc::new(Mutex::new(None));
        let child: Arc<Mutex<Option<Child>>> = Arc::new(Mutex::new(None));
        let token_legend: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(
            DEFAULT_TOKEN_LEGEND.iter().map(|&s| s.to_owned()).collect(),
        ));
        let docs: Arc<Mutex<HashMap<String, TrackedDoc>>> = Arc::new(Mutex::new(HashMap::new()));
        let pending_semantic_reqs: Arc<Mutex<HashMap<u64, String>>> =
            Arc::new(Mutex::new(HashMap::new()));

        let trust_writer = Arc::clone(&trust_status);
        let child_writer = Arc::clone(&child);
        let writer_thread = thread::spawn(move || {
            loop {
                match rx.recv_timeout(Duration::from_millis(50)) {
                    Ok(Outbound::Msg(msg)) => {
                        if jsonrpc::write_message(&mut writer, &msg).is_err() {
                            break;
                        }
                    }
                    Ok(Outbound::ShutdownAndExit { shutdown, exit }) => {
                        let _ = jsonrpc::write_message(&mut writer, &shutdown);
                        let _ = jsonrpc::write_message(&mut writer, &exit);
                        break;
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => {
                        // Proactively terminate even an idle language server when trust is revoked
                        let revoked = trust_writer
                            .lock()
                            .ok()
                            .and_then(|g| g.as_ref().map(|s| !s.is_active()))
                            .unwrap_or(false);
                        if revoked {
                            if let Ok(mut cg) = child_writer.lock()
                                && let Some(ref mut c) = *cg
                            {
                                let _ = c.kill();
                                let _ = c.wait();
                            }
                            break;
                        }
                    }
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                }
            }
        });

        let tx_reader = tx.clone();
        let init_id_reader = Arc::clone(&init_req_id);
        let legend_reader = Arc::clone(&token_legend);
        let docs_reader = Arc::clone(&docs);
        let pending_reader = Arc::clone(&pending_semantic_reqs);
        let reader_thread = thread::spawn(move || {
            loop {
                match jsonrpc::read_frame(&mut reader) {
                    Ok(jsonrpc::FrameRead::PublishDiagnostics(params)) => {
                        handle_bounded_diagnostics(params, component_id, &inbox, &docs_reader);
                    }
                    Ok(jsonrpc::FrameRead::Message(msg)) => {
                        handle_server_message(
                            &msg,
                            component_id,
                            &inbox,
                            &tx_reader,
                            &init_id_reader,
                            &legend_reader,
                            &docs_reader,
                            &pending_reader,
                        );
                    }
                    Ok(jsonrpc::FrameRead::Skipped) => {
                        // Skip malformed or >16 MiB oversized frames and keep reading
                        continue;
                    }
                    Ok(jsonrpc::FrameRead::Eof) | Err(_) => break,
                }
            }
        });

        Self {
            tx: Mutex::new(Some(tx)),
            next_id: AtomicU64::new(1),
            init_req_id,
            trust_status,
            docs,
            pending_semantic_reqs,
            child,
            writer_thread: Some(writer_thread),
            _reader_thread: Some(reader_thread),
        }
    }

    fn send_msg(&self, msg: Value) -> Result<(), LspError> {
        let revoked = self
            .trust_status
            .lock()
            .ok()
            .and_then(|g| g.as_ref().map(|s| !s.is_active()))
            .unwrap_or(false);
        if revoked {
            // Workspace trust was revoked: stop the running server immediately
            if let Ok(mut tx_guard) = self.tx.lock() {
                let _ = tx_guard.take();
            }
            if let Ok(mut child_guard) = self.child.lock()
                && let Some(ref mut child) = *child_guard
            {
                let _ = child.kill();
                let _ = child.wait();
            }
            return Err(LspError::Trust(TrustError::TokenRevoked));
        }
        let guard = self.tx.lock().map_err(|_| LspError::ChannelClosed)?;
        let Some(ref tx) = *guard else {
            return Err(LspError::ChannelClosed);
        };
        tx.send(Outbound::Msg(msg))
            .map_err(|_| LspError::ChannelClosed)
    }

    /// Sends the LSP `initialize` request (the reader thread automatically sends
    /// `initialized` and captures the server's semantic-token legend on response).
    pub fn send_initialize(&self, root_uri: &str) -> Result<u64, LspError> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        self.init_req_id.store(id, Ordering::Release);
        let msg = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "initialize",
            "params": {
                "processId": std::process::id(),
                "rootUri": root_uri,
                "capabilities": {
                    "textDocument": {
                        "publishDiagnostics": {},
                        "semanticTokens": {
                            "requests": { "full": true },
                            "tokenTypes": DEFAULT_TOKEN_LEGEND,
                            "tokenModifiers": [],
                            "formats": ["relative"]
                        }
                    }
                }
            }
        });
        self.send_msg(msg)?;
        Ok(id)
    }

    /// Notifies the language server of an opened buffer using its O(1) [`KernelSnapshot`].
    pub fn did_open(
        &self,
        path: &Path,
        language_id: &str,
        buffer_id: BufferId,
        snapshot: KernelSnapshot,
    ) -> Result<String, LspError> {
        let uri = WorkspacePath::from_path(path)
            .to_file_url()
            .map(|u| u.to_string())
            .unwrap_or_else(|_| format!("file://{}", path.display()));
        let text = String::from_utf8_lossy(&snapshot.bytes).into_owned();
        let version = snapshot.rev.0;

        if let Ok(mut map) = self.docs.lock() {
            map.insert(
                uri.clone(),
                TrackedDoc {
                    buffer_id,
                    snapshot,
                    diagnostics: Vec::new(),
                    semantic_tokens: Vec::new(),
                },
            );
        }

        let msg = json!({
            "jsonrpc": "2.0",
            "method": "textDocument/didOpen",
            "params": {
                "textDocument": {
                    "uri": uri,
                    "languageId": language_id,
                    "version": version,
                    "text": text,
                }
            }
        });
        self.send_msg(msg)?;
        Ok(uri)
    }

    /// Sends a full-document `textDocument/didChange` notification and updates
    /// the tracked [`KernelSnapshot`] for future decorations.
    pub fn did_change_full(
        &self,
        uri: &str,
        new_snapshot: KernelSnapshot,
    ) -> Result<(), LspError> {
        let version = new_snapshot.rev.0;
        let text = String::from_utf8_lossy(&new_snapshot.bytes).into_owned();
        if let Ok(mut map) = self.docs.lock()
            && let Some(doc) = map.get_mut(uri)
        {
            doc.snapshot = new_snapshot;
        }
        let msg = json!({
            "jsonrpc": "2.0",
            "method": "textDocument/didChange",
            "params": {
                "textDocument": { "uri": uri, "version": version },
                "contentChanges": [{ "text": text }]
            }
        });
        self.send_msg(msg)?;
        Ok(())
    }

    /// Sends an incremental `textDocument/didChange` notification with UTF-16 range
    /// coordinates and updates the tracked [`KernelSnapshot`] for future decorations.
    #[allow(clippy::too_many_arguments)]
    pub fn did_change_incremental(
        &self,
        uri: &str,
        start_line: u32,
        start_utf16: u32,
        end_line: u32,
        end_utf16: u32,
        inserted_text: &str,
        new_snapshot: KernelSnapshot,
    ) -> Result<(), LspError> {
        let version = new_snapshot.rev.0;
        if let Ok(mut map) = self.docs.lock()
            && let Some(doc) = map.get_mut(uri)
        {
            doc.snapshot = new_snapshot;
        }
        let msg = json!({
            "jsonrpc": "2.0",
            "method": "textDocument/didChange",
            "params": {
                "textDocument": { "uri": uri, "version": version },
                "contentChanges": [{
                    "range": {
                        "start": { "line": start_line, "character": start_utf16 },
                        "end": { "line": end_line, "character": end_utf16 }
                    },
                    "text": inserted_text
                }]
            }
        });
        self.send_msg(msg)?;
        Ok(())
    }

    /// Notifies the language server that `uri` was saved on disk.
    pub fn did_save(&self, uri: &str) -> Result<(), LspError> {
        let msg = json!({
            "jsonrpc": "2.0",
            "method": "textDocument/didSave",
            "params": { "textDocument": { "uri": uri } }
        });
        self.send_msg(msg)?;
        Ok(())
    }

    /// Notifies the language server that `uri` was closed and stops tracking it.
    pub fn did_close(&self, uri: &str) -> Result<(), LspError> {
        if let Ok(mut map) = self.docs.lock() {
            map.remove(uri);
        }
        let msg = json!({
            "jsonrpc": "2.0",
            "method": "textDocument/didClose",
            "params": { "textDocument": { "uri": uri } }
        });
        self.send_msg(msg)?;
        Ok(())
    }

    /// Requests `textDocument/semanticTokens/full` for `uri`.
    pub fn request_semantic_tokens(&self, uri: &str) -> Result<u64, LspError> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        if let Ok(mut pending) = self.pending_semantic_reqs.lock() {
            pending.insert(id, uri.to_owned());
        }
        let msg = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "textDocument/semanticTokens/full",
            "params": { "textDocument": { "uri": uri } }
        });
        self.send_msg(msg)?;
        Ok(id)
    }
}

impl Drop for LspClient {
    fn drop(&mut self) {
        let shutdown_id = self.next_id.fetch_add(1, Ordering::Relaxed);
        if let Ok(mut tx_guard) = self.tx.lock()
            && let Some(tx) = tx_guard.take()
        {
            let _ = tx.send(Outbound::ShutdownAndExit {
                shutdown: json!({
                    "jsonrpc": "2.0",
                    "id": shutdown_id,
                    "method": "shutdown",
                    "params": null
                }),
                exit: json!({
                    "jsonrpc": "2.0",
                    "method": "exit",
                    "params": null
                }),
            });
        }
        // Wait for writer_thread to flush shutdown + exit to stdin before waiting on child
        if let Some(handle) = self.writer_thread.take() {
            let _ = handle.join();
        }
        // Give the server a brief grace window to exit cleanly before falling back to kill()
        if let Ok(mut child_guard) = self.child.lock()
            && let Some(ref mut child) = *child_guard
        {
            let deadline = Instant::now() + Duration::from_millis(80);
            let mut exited = false;
            while Instant::now() < deadline {
                if let Ok(Some(_)) = child.try_wait() {
                    exited = true;
                    break;
                }
                thread::sleep(Duration::from_millis(5));
            }
            if !exited {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
    }
}

fn handle_bounded_diagnostics(
    params: jsonrpc::BoundedPublishDiagnosticsParams,
    component_id: ComponentId,
    inbox: &KernelInbox,
    docs: &Mutex<HashMap<String, TrackedDoc>>,
) {
    let mut payload: Option<(BufferId, BufferRev, Vec<DecorationItem>)> = None;
    if let Ok(mut map) = docs.lock()
        && let Some(doc) = map.get_mut(&params.uri)
    {
        if let Some(v) = params.version
            && v != doc.snapshot.rev.0
        {
            return;
        }
        let line_index = utf16::LineOffsetIndex::build(&doc.snapshot.bytes);
        let mut out = Vec::with_capacity(params.diagnostics.len().min(MAX_LSP_DIAGNOSTICS));
        for d in params.diagnostics.into_iter().take(MAX_LSP_DIAGNOSTICS) {
            let start = line_index.utf16_pos_to_byte(
                &doc.snapshot.bytes,
                d.range.start.line,
                d.range.start.character,
            );
            let end = line_index
                .utf16_pos_to_byte(&doc.snapshot.bytes, d.range.end.line, d.range.end.character)
                .max(start);
            let kind = match d.severity {
                Some(1) => DecorationKind::Error,
                Some(2) => DecorationKind::Warning,
                Some(3) => DecorationKind::Info,
                _ => DecorationKind::Hint,
            };
            out.push(DecorationItem {
                range: start..end,
                kind,
                message: d.message,
            });
        }
        doc.diagnostics = out;
        let mut combined = doc.diagnostics.clone();
        combined.extend(doc.semantic_tokens.iter().cloned());
        payload = Some((doc.buffer_id, doc.snapshot.rev, combined));
    }
    if let Some((buffer_id, rev, items)) = payload {
        let _ = inbox.send(InboxMessage::SetDecorations {
            component_id,
            buffer_id,
            rev,
            items,
        });
    }
}

#[allow(clippy::too_many_arguments)]
fn handle_server_message(
    msg: &Value,
    component_id: ComponentId,
    inbox: &KernelInbox,
    tx: &mpsc::Sender<Outbound>,
    init_req_id: &AtomicU64,
    token_legend: &Mutex<Vec<String>>,
    docs: &Mutex<HashMap<String, TrackedDoc>>,
    pending_semantic_reqs: &Mutex<HashMap<u64, String>>,
) {
    // 0. Server -> client request (has both `id` and `method`, e.g. `workspace/configuration`):
    // reply with `result: null` so real language servers (rust-analyzer, pyright) never stall.
    if let (Some(id), Some(_method)) = (msg.get("id"), msg.get("method").and_then(Value::as_str)) {
        let _ = tx.send(Outbound::Msg(json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": null
        })));
        return;
    }

    // 1. Handle `initialize` response: capture server's semantic token legend + send `initialized`
    let expected_init = init_req_id.load(Ordering::Acquire);
    if expected_init != 0
        && msg.get("id").and_then(Value::as_u64) == Some(expected_init)
        && msg.get("result").is_some()
    {
        if let Some(types) = msg
            .get("result")
            .and_then(|r| r.get("capabilities"))
            .and_then(|c| c.get("semanticTokensProvider"))
            .and_then(|p| p.get("legend"))
            .and_then(|l| l.get("tokenTypes"))
            .and_then(Value::as_array)
        {
            let server_legend: Vec<String> = types
                .iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect();
            if !server_legend.is_empty()
                && let Ok(mut guard) = token_legend.lock()
            {
                *guard = server_legend;
            }
        }
        let _ = tx.send(Outbound::Msg(json!({
            "jsonrpc": "2.0",
            "method": "initialized",
            "params": {}
        })));
        return;
    }

    // 2. Handle `textDocument/publishDiagnostics` notifications (dropping stale versions)
    if msg.get("method").and_then(Value::as_str) == Some("textDocument/publishDiagnostics")
        && let Some(params) = msg.get("params")
        && let Some(uri) = params.get("uri").and_then(Value::as_str)
    {
        let diag_version = params.get("version").and_then(Value::as_u64);
        let mut payload: Option<(BufferId, BufferRev, Vec<DecorationItem>)> = None;
        if let Ok(mut map) = docs.lock()
            && let Some(doc) = map.get_mut(uri)
        {
            if let Some(v) = diag_version
                && v != doc.snapshot.rev.0
            {
                // Drop diagnostics tagged with an older document revision
                return;
            }
            let diags = parse_diagnostics(params, &doc.snapshot.bytes);
            doc.diagnostics = diags;
            let mut combined = doc.diagnostics.clone();
            combined.extend(doc.semantic_tokens.iter().cloned());
            payload = Some((doc.buffer_id, doc.snapshot.rev, combined));
        }
        if let Some((buffer_id, rev, items)) = payload {
            let _ = inbox.send(InboxMessage::SetDecorations {
                component_id,
                buffer_id,
                rev,
                items,
            });
        }
        return;
    }

    // 3. Handle `textDocument/semanticTokens/full` responses
    if let Some(id) = msg.get("id").and_then(Value::as_u64)
        && let Some(uri) = pending_semantic_reqs
            .lock()
            .ok()
            .and_then(|mut m| m.remove(&id))
        && let Some(data) = msg
            .get("result")
            .and_then(|r| r.get("data"))
            .and_then(Value::as_array)
    {
        let legend_snapshot: Vec<String> = token_legend
            .lock()
            .map(|g| g.clone())
            .unwrap_or_else(|_| DEFAULT_TOKEN_LEGEND.iter().map(|&s| s.to_owned()).collect());
        let mut payload: Option<(BufferId, BufferRev, Vec<DecorationItem>)> = None;
        if let Ok(mut map) = docs.lock()
            && let Some(doc) = map.get_mut(&uri)
        {
            doc.semantic_tokens = parse_semantic_tokens(data, &doc.snapshot.bytes, &legend_snapshot);
            let mut combined = doc.diagnostics.clone();
            combined.extend(doc.semantic_tokens.iter().cloned());
            payload = Some((doc.buffer_id, doc.snapshot.rev, combined));
        }
        if let Some((buffer_id, rev, items)) = payload {
            let _ = inbox.send(InboxMessage::SetDecorations {
                component_id,
                buffer_id,
                rev,
                items,
            });
        }
    }
}

fn parse_diagnostics(params: &Value, bytes: &[u8]) -> Vec<DecorationItem> {
    let Some(arr) = params.get("diagnostics").and_then(Value::as_array) else {
        return Vec::new();
    };
    // Pre-index line starts once (O(N)) and cap before mapping so 100k-diagnostic
    // floods stay O(N + MAX_LSP_DIAGNOSTICS) instead of O(D * N).
    let line_index = utf16::LineOffsetIndex::build(bytes);
    let count = arr.len().min(MAX_LSP_DIAGNOSTICS);
    let mut out = Vec::with_capacity(count);
    for d in arr.iter().take(MAX_LSP_DIAGNOSTICS) {
        let Some(range) = d.get("range") else {
            continue;
        };
        let s_line = range["start"]["line"].as_u64().unwrap_or(0) as u32;
        let s_char = range["start"]["character"].as_u64().unwrap_or(0) as u32;
        let e_line = range["end"]["line"].as_u64().unwrap_or(s_line as u64) as u32;
        let e_char = range["end"]["character"].as_u64().unwrap_or(s_char as u64) as u32;
        let start = line_index.utf16_pos_to_byte(bytes, s_line, s_char);
        let end = line_index.utf16_pos_to_byte(bytes, e_line, e_char).max(start);
        let kind = match d.get("severity").and_then(Value::as_u64) {
            Some(1) => DecorationKind::Error,
            Some(2) => DecorationKind::Warning,
            Some(3) => DecorationKind::Info,
            _ => DecorationKind::Hint,
        };
        let message = d.get("message").and_then(Value::as_str).map(str::to_owned);
        out.push(DecorationItem {
            range: start..end,
            kind,
            message,
        });
    }
    out
}

fn parse_semantic_tokens(data: &[Value], bytes: &[u8], legend: &[String]) -> Vec<DecorationItem> {
    let line_index = utf16::LineOffsetIndex::build(bytes);
    let count = (data.len() / 5).min(MAX_LSP_SEMANTIC_TOKENS);
    let mut out = Vec::with_capacity(count);
    let mut cur_line = 0u32;
    let mut cur_start = 0u32;

    for chunk in data.as_chunks::<5>().0.iter().take(MAX_LSP_SEMANTIC_TOKENS) {
        let delta_line = chunk[0].as_u64().unwrap_or(0) as u32;
        let delta_start = chunk[1].as_u64().unwrap_or(0) as u32;
        let length = chunk[2].as_u64().unwrap_or(0) as u32;
        let token_type_idx = chunk[3].as_u64().unwrap_or(0) as usize;

        cur_line = cur_line.saturating_add(delta_line);
        if delta_line == 0 {
            cur_start = cur_start.saturating_add(delta_start);
        } else {
            cur_start = delta_start;
        }

        let start = line_index.utf16_pos_to_byte(bytes, cur_line, cur_start);
        let end = line_index
            .utf16_pos_to_byte(bytes, cur_line, cur_start.saturating_add(length))
            .max(start);
        let name = legend
            .get(token_type_idx)
            .map(String::as_str)
            .unwrap_or("unknown");
        out.push(DecorationItem {
            range: start..end,
            kind: DecorationKind::Custom(format!("syntax.{name}")),
            message: None,
        });
    }
    out
}
