use crate::explorer::FolderExplorer;
use comp_lsp::{LspClient, LspComponent};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use dream_kernel::{
    BufferId, BufferInfo, BufferSource, CaretSnapshot, ComponentId, ConflictResolution, EditOp,
    Editability, ExternalChangeOutcome, Kernel, KernelError, PendingRecovery, PositionEncoding,
    TextPosition,
};
use std::path::{Component, Path, PathBuf};
use std::time::Instant;

/// Active buffer rendering mode in `dream-tui`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ViewMode {
    Text,
    Hex,
}

/// Which pane currently receives keyboard input.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FocusPane {
    Explorer,
    Editor,
}

/// Interactive banner prompt requiring user input or confirmation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PromptState {
    None,
    PendingRecovery(PendingRecovery),
    DiskConflict,
    ConfirmDiscardAndOpen { path: PathBuf },
    ConfirmCreateNewFile { base_dir: PathBuf, target: PathBuf },
    ConfirmOverwriteSaveAs { path: PathBuf },
    NewFile { base_dir: PathBuf, input: String },
    NewFolder { base_dir: PathBuf, input: String },
    Rename { from: PathBuf, input: String },
    ConfirmDelete {
        target: PathBuf,
        name: String,
        is_dir: bool,
        item_count: usize,
        count_truncated: bool,
    },
    Find { input: String },
    GotoLine { input: String },
    SaveAs { input: String },
    UpdateAvailable { latest_tag: String },
}

/// Pure, terminal-independent TUI application state driven strictly through `dream-kernel`.
pub struct TuiApp {
    pub kernel: Kernel,
    pub buffer_id: BufferId,
    pub cursor_byte: usize,
    pub scroll_top: usize,
    pub hex_scroll_row: usize,
    pub view_mode: ViewMode,
    pub prompt: PromptState,
    pub status_message: String,
    pub recovery_dir: PathBuf,
    pub doc_id: String,
    pub last_recovery_path: Option<PathBuf>,
    pub recovery_dirty: bool,
    pub last_edit_at: Option<Instant>,
    pub explorer: FolderExplorer,
    pub show_explorer: bool,
    pub show_help: bool,
    pub focus: FocusPane,
    pub kill_ring: Vec<u8>,
    pub last_search: String,
    quit_armed: bool,
    pending_crlf_lf: bool,
    opened_canonical_parent: Option<PathBuf>,
    pub lsp_component_id: ComponentId,
    lsp_client: Option<(LspClient, Option<String>)>,
    last_lsp_rev: Option<(BufferId, dream_kernel::BufferRev)>,
    pub update_prefs_path: PathBuf,
    pub available_update: Option<String>,
    pub update_requested: bool,
    pub viewport_height: usize,
}

#[inline]
fn no_ctrl_alt(mods: KeyModifiers) -> bool {
    !mods.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
}

impl TuiApp {
    /// Opens `path` (file, directory, or empty scratch buffer if `None`) and checks
    /// `recovery_dir` for any matching crash-recovery snapshot.
    pub fn open(path: Option<PathBuf>, recovery_dir: PathBuf) -> Result<Self, KernelError> {
        let mut kernel = Kernel::new();
        let lsp_component_id = kernel.register_component(LspComponent);

        let (initial_file, symlink_resolved_note, explorer_root, open_in_explorer) = match path {
            Some(p) if p.is_dir() => {
                let abs = absolutize_path(&p);
                let (root, note) = match std::fs::canonicalize(&abs) {
                    Ok(canon) if canon != abs => (
                        canon.clone(),
                        Some(format!("Opened symlinked directory {}", canon.display())),
                    ),
                    Ok(canon) => (canon, None),
                    Err(_) => (abs, None),
                };
                (None, note, root, true)
            }
            Some(p) => {
                let abs = absolutize_path(&p);
                let root = abs
                    .parent()
                    .filter(|d| !d.as_os_str().is_empty())
                    .map(Path::to_path_buf)
                    .unwrap_or_else(|| {
                        std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
                    });
                let (resolved, note) = resolve_symlink_truename(&abs, &root);
                (Some(resolved), note, root, false)
            }
            None => {
                let root = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
                (None, None, root, false)
            }
        };

        let explorer = FolderExplorer::new(explorer_root, &kernel);

        let (source, doc_id) = match &initial_file {
            Some(p) => (file_or_new_source(p), doc_id_for_path(p)),
            None => (BufferSource::from_bytes("untitled", b""), "untitled".to_owned()),
        };

        let buffer_id = kernel.open_buffer(source)?;
        let update_prefs_path = recovery_dir
            .parent()
            .unwrap_or(&recovery_dir)
            .join("update-prefs");
        let mut app = Self {
            kernel,
            buffer_id,
            cursor_byte: 0,
            scroll_top: 0,
            hex_scroll_row: 0,
            view_mode: ViewMode::Text,
            prompt: PromptState::None,
            status_message: String::new(),
            recovery_dir,
            doc_id,
            last_recovery_path: None,
            recovery_dirty: false,
            last_edit_at: None,
            explorer,
            show_explorer: true,
            show_help: false,
            focus: if open_in_explorer {
                FocusPane::Explorer
            } else {
                FocusPane::Editor
            },
            kill_ring: Vec::new(),
            last_search: String::new(),
            quit_armed: false,
            pending_crlf_lf: false,
            opened_canonical_parent: initial_file.as_deref().and_then(canonical_parent_of),
            lsp_component_id,
            lsp_client: None,
            last_lsp_rev: None,
            update_prefs_path,
            available_update: None,
            update_requested: false,
            viewport_height: 20,
        };

        app.sync_mode_and_recovery(initial_file.as_deref())?;
        if let Some(note) = symlink_resolved_note {
            app.status_message = note;
        }
        Ok(app)
    }

    /// Opens a file from the folder explorer, prompting first if the active buffer has unsaved edits.
    pub fn request_open_file(&mut self, path: &Path) -> Result<(), KernelError> {
        let dirty = self
            .kernel
            .buffer_info(self.buffer_id)
            .map(|i| i.is_dirty)
            .unwrap_or(false);
        if dirty {
            self.prompt = PromptState::ConfirmDiscardAndOpen {
                path: path.to_path_buf(),
            };
            self.status_message =
                "Unsaved changes — discard and open new file? [y]es / [n]o".to_owned();
            return Ok(());
        }
        self.open_file_in_editor(path)
    }

    /// Unconditionally opens `path` in the active editor buffer.
    ///
    /// Resolves symlinks to their real truename on open (Emacs `find-file-visit-truename`
    /// behavior) so legitimate symlinked files can be edited and saved cleanly, while
    /// keeping the write-time symlink guard active against unexpected external swaps.
    pub fn open_file_in_editor(&mut self, path: &Path) -> Result<(), KernelError> {
        let (resolved, symlink_note) = resolve_symlink_truename(path, &self.explorer.root);
        let old_id = self.buffer_id;
        let new_id = self.kernel.open_buffer(file_or_new_source(&resolved))?;
        let _ = self.kernel.close_buffer(old_id);

        self.buffer_id = new_id;
        self.doc_id = doc_id_for_path(&resolved);
        self.cursor_byte = 0;
        self.scroll_top = 0;
        self.hex_scroll_row = 0;
        self.last_recovery_path = None;
        self.recovery_dirty = false;
        self.last_edit_at = None;
        self.quit_armed = false;
        self.pending_crlf_lf = false;
        self.opened_canonical_parent = canonical_parent_of(&resolved);
        self.focus = FocusPane::Editor;
        self.sync_mode_and_recovery(Some(&resolved))?;
        if let Some((ref client, ref mut active_uri)) = self.lsp_client {
            if let Some(old_uri) = active_uri.take() {
                let _ = client.did_close(&old_uri);
            }
            if let Ok(snap) = self.kernel.snapshot_buffer(self.buffer_id) {
                let rev = snap.rev;
                let lang = language_id_for_path(&resolved);
                *active_uri = client.did_open(&resolved, lang, self.buffer_id, snap).ok();
                self.last_lsp_rev = Some((self.buffer_id, rev));
            }
        }
        if let Some(note) = symlink_note {
            self.status_message = note;
        }
        Ok(())
    }

    /// Returns 3 if the active buffer starts with a UTF-8 BOM (`EF BB BF`), else 0.
    fn bom_floor(&self) -> usize {
        if let Ok(head) = self.kernel.read_bytes(self.buffer_id, None, 0..3)
            && head == [0xEF, 0xBB, 0xBF]
        {
            return 3;
        }
        0
    }

    fn sync_mode_and_recovery(&mut self, path: Option<&Path>) -> Result<(), KernelError> {
        let info = self.kernel.buffer_info(self.buffer_id)?;
        let (view_mode, mut status_message) = match info.editability {
            Editability::InvalidBytesReadOnlyOrHex => (
                ViewMode::Hex,
                "Binary / UTF-16 / invalid UTF-8 detected — opened in Hex view (F4 to toggle)"
                    .to_owned(),
            ),
            Editability::LargeFileReadOnly => (
                ViewMode::Text,
                "Disk-paged file (>64 MiB) — read-only viewport (press F5 to edit with 4 MiB LRU)"
                    .to_owned(),
            ),
            _ => (
                ViewMode::Text,
                "F1 Help | Ctrl+B Explorer | F6 Focus | Ctrl+F Find | Ctrl+G Goto | Ctrl+S Save | Ctrl+Q Quit"
                    .to_owned(),
            ),
        };

        let mut prompt = PromptState::None;
        if let Ok(pending) = self.kernel.scan_recoveries(&self.recovery_dir)
            && let Some(rec) = pending.into_iter().find(|r| {
                // Strictly bind recovery snapshots to the opened file's canonical path
                // so a forged snapshot can never silently redirect Ctrl+S to another path.
                match path {
                    Some(opened) => {
                        let Some(ref rec_path) = r.original_path else {
                            return false;
                        };
                        let canon_opened =
                            std::fs::canonicalize(opened).unwrap_or_else(|_| opened.to_path_buf());
                        let canon_rec =
                            std::fs::canonicalize(rec_path).unwrap_or_else(|_| rec_path.clone());
                        canon_rec == canon_opened
                    }
                    None => r.doc_id == self.doc_id && r.original_path.is_none(),
                }
            }) {
                status_message =
                    "Crash recovery snapshot found — press [R] to recover or [D] to discard"
                        .to_owned();
                prompt = PromptState::PendingRecovery(rec);
            }

        self.view_mode = view_mode;
        if matches!(prompt, PromptState::None)
            && let Some(ref target) = info.symlink_target
        {
            status_message = format!(
                "Symlink target: {} (Ctrl+S writes to real target)",
                crate::ui::sanitize_for_terminal(&target.display().to_string())
            );
        }
        self.status_message = status_message;
        self.prompt = prompt;
        self.cursor_byte = self.cursor_byte.max(self.bom_floor());
        Ok(())
    }

    /// Attaches an external LSP server subprocess (explicitly requested by the user via `--lsp`),
    /// minting a workspace-bound trust token and sending `textDocument/didOpen` for the active buffer.
    pub fn attach_lsp(&mut self, program: &str, args: &[String]) -> Result<(), String> {
        if self.kernel.is_file_backed(self.buffer_id).unwrap_or(false) {
            self.status_message =
                "LSP skipped: >64 MiB disk-paged file (snapshot disabled)".to_owned();
            return Ok(());
        }
        let ws = self.kernel.open_workspace(self.explorer.root.clone());
        // Scope trust strictly to the user-specified `--lsp` program without marking
        // the workspace globally trusted (Emacs Eglot separation from dir-locals trust).
        let token = self
            .kernel
            .mint_explicit_command_token(ws, program)
            .map_err(|e| e.to_string())?;
        let client = LspClient::spawn(
            &token,
            program,
            args.iter().map(String::as_str),
            self.lsp_component_id,
            self.kernel.inbox(),
        )
        .map_err(|e| e.to_string())?;
        let (uri, opened_rev) = if let Ok(info) = self.buffer_info()
            && let Some(path) = info.path
            && let Ok(snap) = self.kernel.snapshot_buffer(self.buffer_id)
        {
            let rev = snap.rev;
            let lang = language_id_for_path(&path);
            (client.did_open(&path, lang, self.buffer_id, snap).ok(), Some((self.buffer_id, rev)))
        } else {
            (None, None)
        };
        self.lsp_client = Some((client, uri));
        self.last_lsp_rev = opened_rev;
        self.status_message = format!("LSP attached: {program}");
        Ok(())
    }

    /// Sends `textDocument/didChange` to the attached LSP server whenever the active buffer's
    /// revision has advanced since the last notification (Emacs Eglot `after-change` sync).
    pub fn sync_lsp_did_change(&mut self) {
        let Some((ref client, Some(ref uri))) = self.lsp_client else {
            return;
        };
        let Ok(rev) = self.kernel.buffer_rev(self.buffer_id) else {
            return;
        };
        let cur = (self.buffer_id, rev);
        if self.last_lsp_rev == Some(cur) {
            return;
        }
        if let Ok(snap) = self.kernel.snapshot_buffer(self.buffer_id) {
            if client.did_change_full(uri, snap).is_ok() {
                self.last_lsp_rev = Some(cur);
            } else {
                // Dead pipe / disconnected server: detach immediately so keystrokes never
                // retry full-document sync against a dead server.
                self.lsp_client = None;
                self.last_lsp_rev = None;
                self.status_message = "LSP server disconnected".to_owned();
            }
        }
    }

    /// Returns current metadata for the active buffer.
    pub fn buffer_info(&self) -> Result<BufferInfo, KernelError> {
        self.kernel.buffer_info(self.buffer_id)
    }

    /// Returns `(line, col_utf8_bytes)` for the current cursor.
    pub fn cursor_line_col(&self) -> (usize, usize) {
        self.kernel
            .byte_to_pos(self.buffer_id, self.cursor_byte, PositionEncoding::Utf8Bytes)
            .map(|p| (p.line as usize, p.col as usize))
            .unwrap_or((0, 0))
    }

    /// Polls the assigned file on disk (if any) and applies the kernel's external
    /// disk-change policy (`Unchanged`, `Reloaded`, or `ConflictFlagged`).
    pub fn poll_disk_change(&mut self) -> Result<ExternalChangeOutcome, KernelError> {
        let outcome = self.kernel.check_disk_change(self.buffer_id)?;
        match outcome {
            ExternalChangeOutcome::Unchanged => {}
            ExternalChangeOutcome::Reloaded => {
                let len = self.kernel.buffer_info(self.buffer_id)?.byte_len;
                self.cursor_byte = self.cursor_byte.min(len);
                self.sync_lsp_did_change();
                self.ensure_cursor_visible();
                self.status_message = "File changed on disk — reloaded".to_owned();
            }
            ExternalChangeOutcome::ConflictFlagged => {
                self.prompt = PromptState::DiskConflict;
                self.status_message =
                    "File changed on disk while modified — [R]eload from disk or [K]eep edits"
                        .to_owned();
            }
            _ => {}
        }
        Ok(outcome)
    }

    /// Flushes unflushed byte deltas to the incremental crash-recovery journal
    /// (writing bytes instead of megabytes on large files).
    pub fn write_recovery_snapshot(&mut self) -> Result<PathBuf, KernelError> {
        let snap =
            self.kernel
                .flush_recovery_journal(self.buffer_id, &self.recovery_dir, &self.doc_id)?;
        self.last_recovery_path = Some(snap.clone());
        self.recovery_dirty = false;
        Ok(snap)
    }

    /// Writes a recovery snapshot only if edits have occurred since the last snapshot.
    ///
    /// Called on a debounce timer in the event loop (avoiding O(file) work on every keystroke).
    pub fn flush_recovery_if_needed(&mut self) {
        if self.recovery_dirty {
            let _ = self.write_recovery_snapshot();
        }
    }

    /// Returns `true` when plain printable keystrokes can be batched directly into
    /// a single rope insertion (Editor text mode, no active prompt or help overlay).
    #[must_use]
    pub fn can_coalesce_plain_char(&self) -> bool {
        !self.show_help
            && self.prompt == PromptState::None
            && self.focus == FocusPane::Editor
            && self.view_mode == ViewMode::Text
            && self
                .kernel
                .buffer_editability(self.buffer_id)
                .is_ok_and(|e| e == Editability::EditableText)
    }

    /// Inserts a coalesced run of plain printable characters as one atomic edit.
    pub fn insert_coalesced_chars(&mut self, text: &str) {
        if text.is_empty() || !self.can_coalesce_plain_char() {
            return;
        }
        self.quit_armed = false;
        self.pending_crlf_lf = false;
        self.insert_bytes(text.as_bytes());
    }

    /// Handles a bracketed-paste payload as a single atomic edit (never interpreting
    /// pasted bytes as control shortcuts or splitting into per-character commits).
    pub fn handle_paste(&mut self, text: &str) {
        if text.is_empty() || self.show_help || !matches!(self.prompt, PromptState::None) {
            return;
        }
        if self.focus != FocusPane::Editor || self.view_mode != ViewMode::Text {
            return;
        }
        if !self.is_editable_text() {
            return;
        }
        let (line, _) = self.cursor_line_col();
        let eol = self
            .kernel
            .line_ending_at(self.buffer_id, line)
            .unwrap_or("\n");
        let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
        let payload = if eol == "\r\n" {
            normalized.replace('\n', "\r\n")
        } else {
            normalized
        };
        self.pending_crlf_lf = false;
        self.insert_bytes(payload.as_bytes());
        self.status_message = format!("Pasted {} bytes", payload.len());
    }

    /// Handles a single keyboard event. Returns `true` when the app should exit.
    pub fn handle_key(&mut self, key: KeyEvent) -> bool {
        // Ctrl+Q ALWAYS works (even inside help or prompts) unless armed on dirty editor
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('q') {
            let dirty = self
                .kernel
                .buffer_info(self.buffer_id)
                .map(|i| i.is_dirty)
                .unwrap_or(false);
            if dirty && !self.quit_armed {
                self.show_help = false;
                self.quit_armed = true;
                self.status_message =
                    "Unsaved changes — press Ctrl+Q again to quit without saving".to_owned();
                return false;
            }
            return true;
        }

        // Help overlay toggle / dismiss
        if key.code == KeyCode::F(1) {
            self.show_help = !self.show_help;
            return false;
        }
        if self.show_help {
            if key.code == KeyCode::Esc
                || (no_ctrl_alt(key.modifiers)
                    && matches!(key.code, KeyCode::Char('q') | KeyCode::Enter))
            {
                self.show_help = false;
            }
            return false;
        }

        if let Some(should_quit) = self.handle_prompt_key(key) {
            return should_quit;
        }

        // Function keys: F2 Save As, F3 Find Next, F4 Hex toggle, F6 Focus switch
        match key.code {
            KeyCode::F(2) => {
                let default_path = self
                    .buffer_info()
                    .ok()
                    .and_then(|i| i.path)
                    .map(|p| p.display().to_string())
                    .unwrap_or_else(|| self.explorer.root.join("untitled.txt").display().to_string());
                self.prompt = PromptState::SaveAs {
                    input: default_path,
                };
                return false;
            }
            KeyCode::F(3) => {
                if !self.last_search.is_empty() {
                    let query = self.last_search.clone();
                    self.find_from(&query, self.cursor_byte.saturating_add(1));
                } else {
                    self.prompt = PromptState::Find {
                        input: String::new(),
                    };
                }
                return false;
            }
            KeyCode::F(4) => {
                self.quit_armed = false;
                self.view_mode = match self.view_mode {
                    ViewMode::Text => ViewMode::Hex,
                    ViewMode::Hex => ViewMode::Text,
                };
                self.status_message = match self.view_mode {
                    ViewMode::Text => "Switched to Text view".to_owned(),
                    ViewMode::Hex => "Switched to Hex view".to_owned(),
                };
                return false;
            }
            KeyCode::F(8) => {
                if let Some(tag) = self.available_update.clone() {
                    self.prompt = PromptState::UpdateAvailable { latest_tag: tag };
                } else {
                    self.status_message = "No pending update available".to_owned();
                }
                return false;
            }
            KeyCode::F(5) => {
                self.quit_armed = false;
                if self
                    .buffer_info()
                    .is_ok_and(|i| i.editability == Editability::LargeFileReadOnly)
                {
                    match self.kernel.allow_large_file_editing(self.buffer_id) {
                        Ok(()) => {
                            self.status_message =
                                "Disk-paged editing enabled (Piece-Table, 4 MiB LRU, DRMJRN03 recovery)"
                                    .to_owned();
                        }
                        Err(e) => {
                            self.status_message = format!("Cannot enable editing: {e}");
                        }
                    }
                }
                return false;
            }
            KeyCode::F(6) => {
                if self.show_explorer {
                    self.toggle_focus();
                }
                return false;
            }
            _ => {}
        }

        // Global Ctrl shortcuts (never fall through to character insertion!)
        if key.modifiers.contains(KeyModifiers::CONTROL) {
            match key.code {
                KeyCode::Char('b') => {
                    self.quit_armed = false;
                    self.show_explorer = !self.show_explorer;
                    if !self.show_explorer {
                        self.focus = FocusPane::Editor;
                    } else {
                        self.explorer.refresh(&self.kernel);
                    }
                }
                KeyCode::Char('w') if self.show_explorer => {
                    self.quit_armed = false;
                    self.toggle_focus();
                }
                KeyCode::Char('f') => {
                    self.quit_armed = false;
                    self.focus = FocusPane::Editor;
                    self.prompt = PromptState::Find {
                        input: self.last_search.clone(),
                    };
                }
                KeyCode::Char('g') => {
                    self.quit_armed = false;
                    self.focus = FocusPane::Editor;
                    self.prompt = PromptState::GotoLine {
                        input: String::new(),
                    };
                }
                KeyCode::Char('l') => {
                    self.quit_armed = false;
                    let (line, _) = self.cursor_line_col();
                    self.scroll_top = line.saturating_sub(self.viewport_height / 2);
                }
                KeyCode::Char('s') => {
                    self.quit_armed = false;
                    let info = self.buffer_info().ok();
                    // Emacs `save-buffer` rule: unmodified file-backed buffers are a no-op
                    if let Some(ref i) = info
                        && !i.is_dirty
                        && i.path.is_some()
                    {
                        self.status_message = "No changes need to be saved".to_owned();
                        return false;
                    }
                    let target_path = info.and_then(|i| i.path);
                    let is_symlink_target = target_path
                        .as_deref()
                        .and_then(|p| std::fs::symlink_metadata(p).ok())
                        .is_some_and(|m| m.file_type().is_symlink());
                    let parent_swapped = match (&self.opened_canonical_parent, target_path.as_deref()) {
                        (Some(expected_parent), Some(p)) => {
                            canonical_parent_of(p).as_ref() != Some(expected_parent)
                        }
                        _ => false,
                    };
                    if is_symlink_target {
                        let resolved = target_path
                            .as_deref()
                            .and_then(|p| std::fs::canonicalize(p).ok());
                        self.status_message = match resolved {
                            Some(dest) => format!(
                                "Save refused: target path is a symlink -> '{}'",
                                crate::ui::sanitize_for_terminal(&dest.display().to_string())
                            ),
                            None => "Save refused: target path is a symlink".to_owned(),
                        };
                    } else if parent_swapped {
                        self.status_message =
                            "Save refused: parent directory changed or became a symlink".to_owned();
                    } else {
                        match self.kernel.save_buffer(self.buffer_id) {
                            Ok(()) => {
                                if let Some(p) = self.last_recovery_path.take() {
                                    let _ = self.kernel.clear_recovery_snapshot(&p);
                                }
                                self.recovery_dirty = false;
                                self.explorer.refresh(&self.kernel);
                                if let Some((ref client, Some(ref uri))) = self.lsp_client {
                                    let _ = client.did_save(uri);
                                }
                                self.status_message = "Saved".to_owned();
                            }
                            Err(KernelError::DiskConflict) => {
                                self.prompt = PromptState::DiskConflict;
                                self.status_message =
                                    "Resolve disk conflict before saving — [R]eload or [K]eep"
                                        .to_owned();
                            }
                            Err(e) => {
                                self.status_message = format!("Save failed: {e}");
                            }
                        }
                    }
                }
                KeyCode::Char('z') => {
                    self.quit_armed = false;
                    match self.kernel.undo(self.buffer_id) {
                        Ok(Some(caret)) => {
                            self.cursor_byte = caret.focus;
                            self.ensure_cursor_visible();
                            self.recovery_dirty = true;
                            self.status_message = "Undid last edit".to_owned();
                            self.sync_lsp_did_change();
                        }
                        Ok(None) => self.status_message = "Nothing to undo".to_owned(),
                        Err(e) => self.status_message = format!("Undo error: {e}"),
                    }
                }
                KeyCode::Char('y') => {
                    self.quit_armed = false;
                    match self.kernel.redo(self.buffer_id) {
                        Ok(Some(caret)) => {
                            self.cursor_byte = caret.focus;
                            self.ensure_cursor_visible();
                            self.recovery_dirty = true;
                            self.status_message = "Redid edit".to_owned();
                            self.sync_lsp_did_change();
                        }
                        Ok(None) => self.status_message = "Nothing to redo".to_owned(),
                        Err(e) => self.status_message = format!("Redo error: {e}"),
                    }
                }
                KeyCode::Char('a') if self.focus == FocusPane::Editor => {
                    self.quit_armed = false;
                    let (line, _) = self.cursor_line_col();
                    self.move_to_line_col(line, 0);
                }
                KeyCode::Char('e') if self.focus == FocusPane::Editor => {
                    self.quit_armed = false;
                    let (line, _) = self.cursor_line_col();
                    if let Ok(range) = self.kernel.line_content_range(self.buffer_id, line) {
                        self.cursor_byte = range.end;
                        self.ensure_cursor_visible();
                    }
                }
                KeyCode::Char('k') if self.focus == FocusPane::Editor => {
                    self.quit_armed = false;
                    self.kill_to_end_of_line();
                }
                KeyCode::Char('u') if self.focus == FocusPane::Editor => {
                    self.quit_armed = false;
                    if self.is_editable_text() && !self.kill_ring.is_empty() {
                        let bytes = self.kill_ring.clone();
                        self.insert_bytes(&bytes);
                        self.status_message = "Yanked from kill ring".to_owned();
                    }
                }
                KeyCode::Char('j') if self.focus == FocusPane::Editor && self.is_editable_text() => {
                    // Stateful CRLF coalescing across split PTY read batches:
                    // swallow one trailing \n immediately following an unbracketed \r.
                    if self.pending_crlf_lf {
                        self.pending_crlf_lf = false;
                        return false;
                    }
                    let (line, _) = self.cursor_line_col();
                    let nl = self
                        .kernel
                        .line_ending_at(self.buffer_id, line)
                        .unwrap_or("\n");
                    self.insert_bytes(nl.as_bytes());
                }
                KeyCode::Char('h')
                    if self.focus == FocusPane::Editor
                        && self.cursor_byte > self.bom_floor()
                        && self.is_editable_text() =>
                {
                    // Terminal 0x08 / Ctrl+H behaves as Backspace (Hex toggle is F4)
                    if let Ok(prev) =
                        self.kernel.prev_char_boundary(self.buffer_id, self.cursor_byte)
                    {
                        let prev = prev.max(self.bom_floor());
                        if prev < self.cursor_byte {
                            self.delete_range(prev..self.cursor_byte);
                        }
                    }
                }
                _ => {
                    // Explicitly swallow all unhandled Ctrl+<key> so they NEVER type letters
                }
            }
            return false;
        }

        // Explicitly swallow all unhandled Alt+<key> so they NEVER type letters
        if key.modifiers.contains(KeyModifiers::ALT) {
            return false;
        }

        self.quit_armed = false;

        match self.focus {
            FocusPane::Explorer => self.handle_explorer_key(key),
            FocusPane::Editor => self.handle_editor_key(key),
        }
        self.sync_lsp_did_change();

        false
    }

    fn toggle_focus(&mut self) {
        self.focus = match self.focus {
            FocusPane::Explorer => FocusPane::Editor,
            FocusPane::Editor => {
                self.explorer.refresh(&self.kernel);
                FocusPane::Explorer
            }
        };
    }

    fn handle_prompt_key(&mut self, key: KeyEvent) -> Option<bool> {
        let plain = no_ctrl_alt(key.modifiers);
        match self.prompt.clone() {
            PromptState::None => None,
            PromptState::PendingRecovery(rec) => {
                if plain {
                    match key.code {
                        KeyCode::Char('r' | 'R') => match self.kernel.restore_recovery(&rec) {
                            Ok(new_id) => {
                                let _ = self.kernel.close_buffer(self.buffer_id);
                                self.buffer_id = new_id;
                                self.cursor_byte = 0;
                                self.scroll_top = 0;
                                let _ = self.kernel.clear_recovery_snapshot(&rec.snapshot_path);
                                self.prompt = PromptState::None;
                                self.status_message = if rec.partial_recovery {
                                    format!(
                                        "WARNING: Partial recovery — {} tail bytes discarded (journal truncated/corrupted); verify before Ctrl+S",
                                        rec.discarded_tail_bytes
                                    )
                                } else {
                                    "Recovered unsaved edits from snapshot (Ctrl+S to save)"
                                        .to_owned()
                                };
                            }
                            Err(e) => self.status_message = format!("Recovery failed: {e}"),
                        },
                        KeyCode::Char('d' | 'D') => {
                            let _ = self.kernel.clear_recovery_snapshot(&rec.snapshot_path);
                            self.prompt = PromptState::None;
                            self.status_message = "Discarded crash-recovery snapshot".to_owned();
                        }
                        _ => {}
                    }
                }
                Some(false)
            }
            PromptState::DiskConflict => {
                if plain {
                    match key.code {
                        KeyCode::Char('r' | 'R') => match self
                            .kernel
                            .resolve_conflict(self.buffer_id, ConflictResolution::ReloadFromDisk)
                        {
                            Ok(()) => {
                                self.cursor_byte = 0;
                                self.scroll_top = 0;
                                self.prompt = PromptState::None;
                                self.status_message = "Reloaded file from disk".to_owned();
                            }
                            Err(e) => self.status_message = format!("Reload failed: {e}"),
                        },
                        KeyCode::Char('k' | 'K') => {
                            let _ = self
                                .kernel
                                .resolve_conflict(self.buffer_id, ConflictResolution::KeepInMemory);
                            self.prompt = PromptState::None;
                            self.status_message =
                                "Kept in-memory edits (press Ctrl+S to save)".to_owned();
                        }
                        _ => {}
                    }
                }
                Some(false)
            }
            PromptState::ConfirmDiscardAndOpen { path } => {
                if plain {
                    match key.code {
                        KeyCode::Char('y' | 'Y') => {
                            self.prompt = PromptState::None;
                            if let Err(e) = self.open_file_in_editor(&path) {
                                self.status_message = format!("Open failed: {e}");
                            }
                        }
                        KeyCode::Char('n' | 'N') | KeyCode::Esc => {
                            self.prompt = PromptState::None;
                            self.status_message = "Kept current buffer".to_owned();
                        }
                        _ => {}
                    }
                }
                Some(false)
            }
            PromptState::ConfirmCreateNewFile { base_dir, target } => {
                if plain {
                    match key.code {
                        KeyCode::Char('y' | 'Y') => {
                            self.prompt = PromptState::None;
                            match self.kernel.create_file(&target) {
                                Ok(()) => {
                                    self.explorer.expanded.insert(base_dir);
                                    self.explorer.refresh(&self.kernel);
                                    self.explorer.select_path(&target);
                                    if let Err(e) = self.open_file_in_editor(&target) {
                                        self.status_message =
                                            format!("Created, open failed: {e}");
                                    }
                                }
                                Err(e) => {
                                    self.status_message = format!("Create file failed: {e}");
                                }
                            }
                        }
                        KeyCode::Char('n' | 'N') | KeyCode::Esc => {
                            self.prompt = PromptState::None;
                            self.status_message = "New file cancelled — kept current edits".to_owned();
                        }
                        _ => {}
                    }
                }
                Some(false)
            }
            PromptState::ConfirmOverwriteSaveAs { path } => {
                if plain {
                    match key.code {
                        KeyCode::Char('y' | 'Y') => {
                            self.prompt = PromptState::None;
                            self.perform_save_as(path);
                        }
                        KeyCode::Char('n' | 'N') | KeyCode::Esc => {
                            self.prompt = PromptState::None;
                            self.status_message = "Save As cancelled".to_owned();
                        }
                        _ => {}
                    }
                }
                Some(false)
            }
            PromptState::NewFile { base_dir, mut input } => {
                match key.code {
                    KeyCode::Esc => {
                        self.prompt = PromptState::None;
                        self.status_message = "Cancelled".to_owned();
                    }
                    KeyCode::Enter => {
                        let trimmed = input.trim();
                        if !trimmed.is_empty() {
                            match confine_relative_path(&base_dir, &self.explorer.root, trimmed) {
                                Ok(target) => {
                                    let dirty = self
                                        .buffer_info()
                                        .map(|i| i.is_dirty)
                                        .unwrap_or(false);
                                    if dirty {
                                        // Prompt BEFORE creating the file on disk (no side-effect before confirmation)
                                        self.prompt =
                                            PromptState::ConfirmCreateNewFile { base_dir, target };
                                        self.status_message =
                                            "Unsaved changes — create new file and discard edits? [y]es / [n]o"
                                                .to_owned();
                                    } else {
                                        match self.kernel.create_file(&target) {
                                            Ok(()) => {
                                                self.explorer.expanded.insert(base_dir);
                                                self.explorer.refresh(&self.kernel);
                                                self.explorer.select_path(&target);
                                                self.prompt = PromptState::None;
                                                if let Err(e) = self.open_file_in_editor(&target) {
                                                    self.status_message =
                                                        format!("Created, open failed: {e}");
                                                }
                                            }
                                            Err(e) => {
                                                self.prompt = PromptState::None;
                                                self.status_message =
                                                    format!("Create file failed: {e}");
                                            }
                                        }
                                    }
                                }
                                Err(msg) => {
                                    self.prompt = PromptState::None;
                                    self.status_message = format!("Blocked: {msg}");
                                }
                            }
                        } else {
                            self.prompt = PromptState::None;
                        }
                    }
                    KeyCode::Backspace => {
                        input.pop();
                        self.prompt = PromptState::NewFile { base_dir, input };
                    }
                    KeyCode::Char(c) if plain => {
                        input.push(c);
                        self.prompt = PromptState::NewFile { base_dir, input };
                    }
                    _ => {}
                }
                Some(false)
            }
            PromptState::NewFolder { base_dir, mut input } => {
                match key.code {
                    KeyCode::Esc => {
                        self.prompt = PromptState::None;
                        self.status_message = "Cancelled".to_owned();
                    }
                    KeyCode::Enter => {
                        let trimmed = input.trim();
                        if !trimmed.is_empty() {
                            match confine_relative_path(&base_dir, &self.explorer.root, trimmed) {
                                Ok(target) => match self.kernel.create_dir(&target) {
                                    Ok(()) => {
                                        self.explorer.expanded.insert(base_dir);
                                        self.explorer.refresh(&self.kernel);
                                        self.explorer.select_path(&target);
                                        self.status_message =
                                            format!("Created folder {}", target.display());
                                    }
                                    Err(e) => {
                                        self.status_message = format!("Create folder failed: {e}");
                                    }
                                },
                                Err(msg) => self.status_message = format!("Blocked: {msg}"),
                            }
                        }
                        self.prompt = PromptState::None;
                    }
                    KeyCode::Backspace => {
                        input.pop();
                        self.prompt = PromptState::NewFolder { base_dir, input };
                    }
                    KeyCode::Char(c) if plain => {
                        input.push(c);
                        self.prompt = PromptState::NewFolder { base_dir, input };
                    }
                    _ => {}
                }
                Some(false)
            }
            PromptState::Rename { from, mut input } => {
                match key.code {
                    KeyCode::Esc => {
                        self.prompt = PromptState::None;
                        self.status_message = "Rename cancelled".to_owned();
                    }
                    KeyCode::Enter => {
                        let trimmed = input.trim();
                        if !trimmed.is_empty() {
                            let parent = from.parent().unwrap_or(self.explorer.root.as_path());
                            match confine_relative_path(parent, &self.explorer.root, trimmed) {
                                Ok(to) => match self.kernel.rename_path(&from, &to) {
                                    Ok(()) => {
                                        if let Ok(info) = self.buffer_info()
                                            && info.path.as_deref() == Some(from.as_path())
                                        {
                                            let _ = self
                                                .kernel
                                                .update_buffer_path(self.buffer_id, Some(to.clone()));
                                            self.doc_id = doc_id_for_path(&to);
                                            self.opened_canonical_parent = canonical_parent_of(&to);
                                        }
                                        self.explorer.refresh(&self.kernel);
                                        self.explorer.select_path(&to);
                                        self.status_message = format!("Renamed to {trimmed}");
                                    }
                                    Err(e) => self.status_message = format!("Rename failed: {e}"),
                                },
                                Err(msg) => self.status_message = format!("Blocked: {msg}"),
                            }
                        }
                        self.prompt = PromptState::None;
                    }
                    KeyCode::Backspace => {
                        input.pop();
                        self.prompt = PromptState::Rename { from, input };
                    }
                    KeyCode::Char(c) if plain => {
                        input.push(c);
                        self.prompt = PromptState::Rename { from, input };
                    }
                    _ => {}
                }
                Some(false)
            }
            PromptState::ConfirmDelete { target, name, .. } => {
                if plain {
                    match key.code {
                        KeyCode::Char('y' | 'Y') => match self.kernel.delete_path(&target) {
                            Ok(()) => {
                                if let Ok(info) = self.buffer_info()
                                    && info.path.as_deref() == Some(target.as_path())
                                {
                                    let _ = self.kernel.update_buffer_path(self.buffer_id, None);
                                }
                                self.explorer.refresh(&self.kernel);
                                self.prompt = PromptState::None;
                                self.status_message = format!("Deleted {name}");
                            }
                            Err(e) => {
                                self.prompt = PromptState::None;
                                self.status_message = format!("Delete failed: {e}");
                            }
                        },
                        KeyCode::Char('n' | 'N') | KeyCode::Esc => {
                            self.prompt = PromptState::None;
                            self.status_message = "Delete cancelled".to_owned();
                        }
                        _ => {}
                    }
                }
                Some(false)
            }
            PromptState::Find { mut input } => {
                let is_submit = key.code == KeyCode::Enter
                    || (key.modifiers.contains(KeyModifiers::CONTROL)
                        && key.code == KeyCode::Char('j'));
                if is_submit {
                    // Stay in Find mode on Enter so repeated Enter steps matches instead
                    // of leaking newlines into the document (Esc exits Find mode cleanly).
                    if !input.is_empty() {
                        let start = if self.last_search == input
                            && self
                                .kernel
                                .read_bytes(
                                    self.buffer_id,
                                    None,
                                    self.cursor_byte
                                        ..self.cursor_byte.saturating_add(input.len()),
                                )
                                .is_ok_and(|b| b == input.as_bytes())
                        {
                            self.cursor_byte.saturating_add(1)
                        } else {
                            self.cursor_byte
                        };
                        self.last_search = input.clone();
                        self.find_from(&input, start);
                    }
                    self.prompt = PromptState::Find { input };
                    return Some(false);
                }
                match key.code {
                    KeyCode::Esc => {
                        self.prompt = PromptState::None;
                        self.status_message = "Search closed".to_owned();
                    }
                    KeyCode::Backspace => {
                        input.pop();
                        self.prompt = PromptState::Find { input };
                    }
                    KeyCode::Char(c) if plain => {
                        input.push(c);
                        self.prompt = PromptState::Find { input };
                    }
                    _ => {}
                }
                Some(false)
            }
            PromptState::GotoLine { mut input } => {
                match key.code {
                    KeyCode::Esc => {
                        self.prompt = PromptState::None;
                        self.status_message = "Cancelled".to_owned();
                    }
                    KeyCode::Enter => {
                        self.prompt = PromptState::None;
                        if let Ok(line_1based) = input.trim().parse::<usize>() {
                            let target = line_1based.saturating_sub(1);
                            let jump_line = if self
                                .kernel
                                .is_file_backed(self.buffer_id)
                                .unwrap_or(false)
                            {
                                // Do not clamp against the sentinel line_count on disk-paged files;
                                // allow scanning forward on demand and land at EOF if past end.
                                target
                            } else {
                                let total = self.buffer_info().map(|i| i.line_count).unwrap_or(1);
                                target.min(total.saturating_sub(1))
                            };
                            self.move_to_line_col(jump_line, 0);
                            let (actual_line, _) = self.cursor_line_col();
                            self.scroll_top =
                                actual_line.saturating_sub(self.viewport_height / 2);
                            self.status_message = format!("Jumped to line {}", actual_line + 1);
                        } else {
                            self.status_message = "Invalid line number".to_owned();
                        }
                    }
                    KeyCode::Backspace => {
                        input.pop();
                        self.prompt = PromptState::GotoLine { input };
                    }
                    KeyCode::Char(c) if plain && c.is_ascii_digit() => {
                        input.push(c);
                        self.prompt = PromptState::GotoLine { input };
                    }
                    _ => {}
                }
                Some(false)
            }
            PromptState::SaveAs { mut input } => {
                match key.code {
                    KeyCode::Esc => {
                        self.prompt = PromptState::None;
                        self.status_message = "Save As cancelled".to_owned();
                    }
                    KeyCode::Enter => {
                        self.prompt = PromptState::None;
                        let trimmed = input.trim();
                        if !trimmed.is_empty() {
                            match confine_save_as_path(&self.explorer.root, trimmed) {
                                Ok(target) => {
                                    if target.is_dir() {
                                        self.status_message =
                                            "Save As failed: target is a directory".to_owned();
                                    } else {
                                        let current_path =
                                            self.buffer_info().ok().and_then(|i| i.path);
                                        let exists_or_symlink =
                                            std::fs::symlink_metadata(&target).is_ok();
                                        if exists_or_symlink
                                            && current_path.as_deref() != Some(target.as_path())
                                        {
                                            self.prompt = PromptState::ConfirmOverwriteSaveAs {
                                                path: target,
                                            };
                                            self.status_message =
                                                "Target file already exists — overwrite? [y/N]"
                                                    .to_owned();
                                        } else {
                                            self.perform_save_as(target);
                                        }
                                    }
                                }
                                Err(msg) => {
                                    self.status_message = format!("Save As blocked: {msg}");
                                }
                            }
                        }
                    }
                    KeyCode::Backspace => {
                        input.pop();
                        self.prompt = PromptState::SaveAs { input };
                    }
                    KeyCode::Char(c) if plain => {
                        input.push(c);
                        self.prompt = PromptState::SaveAs { input };
                    }
                    _ => {}
                }
                Some(false)
            }
            PromptState::UpdateAvailable { latest_tag } => {
                if plain {
                    match key.code {
                        KeyCode::Char('u' | 'U') => {
                            let dirty = self.buffer_info().map(|i| i.is_dirty).unwrap_or(false);
                            self.prompt = PromptState::None;
                            if dirty {
                                self.status_message =
                                    "Save edits first (Ctrl+S), then run `dream-tui --update`"
                                        .to_owned();
                                return Some(false);
                            }
                            self.update_requested = true;
                            return Some(true);
                        }
                        KeyCode::Char('i' | 'I') => {
                            let mut prefs =
                                crate::update::load_update_prefs(&self.update_prefs_path);
                            prefs.ignored_tag = Some(latest_tag.clone());
                            let _ =
                                crate::update::save_update_prefs(&self.update_prefs_path, &prefs);
                            self.prompt = PromptState::None;
                            self.available_update = None;
                            self.status_message =
                                format!("Ignored {latest_tag} — won't prompt again for this release");
                        }
                        KeyCode::Char('d' | 'D') => {
                            let mut prefs =
                                crate::update::load_update_prefs(&self.update_prefs_path);
                            prefs.disabled = true;
                            let _ =
                                crate::update::save_update_prefs(&self.update_prefs_path, &prefs);
                            self.prompt = PromptState::None;
                            self.available_update = None;
                            self.status_message =
                                "Update checks disabled (re-enable with --enable-update-check)"
                                    .to_owned();
                        }
                        KeyCode::Esc => {
                            self.prompt = PromptState::None;
                            self.available_update = None;
                            self.status_message = "Update dismissed for this session".to_owned();
                        }
                        _ => {}
                    }
                }
                Some(false)
            }
        }
    }

    /// Records a discovered newer release as a **non-modal** banner notice (Emacs
    /// echo-area discipline: never enters modal prompt mode or hijacks keystrokes).
    /// Press `F8` to explicitly open the interactive `[U]/[I]/[D]/[Esc]` update prompt.
    pub fn notify_update_available(&mut self, latest_tag: String) {
        self.available_update = Some(latest_tag);
    }

    fn perform_save_as(&mut self, target: PathBuf) {
        // Re-validate workspace confinement and reject symlink targets right before writing
        // to close TOCTOU symlink-swap races during overwrite confirmation.
        if let Err(msg) = confine_save_as_path(&self.explorer.root, &target.to_string_lossy()) {
            self.status_message = format!("Save As blocked: {msg}");
            return;
        }
        if std::fs::symlink_metadata(&target)
            .map(|m| m.file_type().is_symlink())
            .unwrap_or(false)
        {
            self.status_message = "Save As refused: target is a symlink".to_owned();
            return;
        }
        match self.kernel.save_buffer_as(self.buffer_id, target.clone()) {
            Ok(()) => {
                if let Some(p) = self.last_recovery_path.take() {
                    let _ = self.kernel.clear_recovery_snapshot(&p);
                }
                self.recovery_dirty = false;
                self.doc_id = doc_id_for_path(&target);
                self.opened_canonical_parent = canonical_parent_of(&target);
                self.explorer.refresh(&self.kernel);
                self.status_message = format!("Saved as {}", target.display());
            }
            Err(e) => self.status_message = format!("Save As failed: {e}"),
        }
    }

    fn handle_explorer_key(&mut self, key: KeyEvent) {
        let plain = no_ctrl_alt(key.modifiers);
        if key.code != KeyCode::Enter {
            self.pending_crlf_lf = false;
        }
        match key.code {
            KeyCode::Up => {
                self.explorer.move_up();
                self.explorer.ensure_visible(self.viewport_height);
            }
            KeyCode::Down => {
                self.explorer.move_down();
                self.explorer.ensure_visible(self.viewport_height);
            }
            KeyCode::Char('k') if plain => {
                self.explorer.move_up();
                self.explorer.ensure_visible(self.viewport_height);
            }
            KeyCode::Char('j') if plain => {
                self.explorer.move_down();
                self.explorer.ensure_visible(self.viewport_height);
            }
            KeyCode::Enter | KeyCode::Right => {
                if let Some(file_path) = self.explorer.activate_selected(&self.kernel)
                    && let Err(e) = self.request_open_file(&file_path) {
                        self.status_message = format!("Open failed: {e}");
                    }
                self.explorer.ensure_visible(self.viewport_height);
            }
            KeyCode::Char('l') if plain => {
                if let Some(file_path) = self.explorer.activate_selected(&self.kernel)
                    && let Err(e) = self.request_open_file(&file_path) {
                        self.status_message = format!("Open failed: {e}");
                    }
                self.explorer.ensure_visible(self.viewport_height);
            }
            KeyCode::Left => {
                self.explorer.collapse_or_parent(&self.kernel);
                self.explorer.ensure_visible(self.viewport_height);
            }
            KeyCode::Char('h') if plain => {
                self.explorer.collapse_or_parent(&self.kernel);
                self.explorer.ensure_visible(self.viewport_height);
            }
            KeyCode::Backspace => {
                self.explorer.go_up_root(&self.kernel);
                self.status_message = format!("Explorer root: {}", self.explorer.root.display());
            }
            KeyCode::Char('.') if plain => {
                self.explorer.toggle_hidden(&self.kernel);
                self.status_message = if self.explorer.show_hidden {
                    "Showing hidden files".to_owned()
                } else {
                    "Hiding dotfiles".to_owned()
                };
            }
            KeyCode::Char('n') if plain => {
                let base_dir = self.explorer.target_dir_for_create();
                self.prompt = PromptState::NewFile {
                    base_dir,
                    input: String::new(),
                };
            }
            KeyCode::Char('m') if plain => {
                let base_dir = self.explorer.target_dir_for_create();
                self.prompt = PromptState::NewFolder {
                    base_dir,
                    input: String::new(),
                };
            }
            KeyCode::Char('r') if plain => {
                if let Some(row) = self.explorer.selected_row().cloned() {
                    self.prompt = PromptState::Rename {
                        from: row.entry.path,
                        input: row.entry.name,
                    };
                }
            }
            KeyCode::Char('d') if plain => {
                if let Some(row) = self.explorer.selected_row().cloned() {
                    // Only treat real directories (not symlinks to directories) as recursive deletes
                    let is_real_dir = std::fs::symlink_metadata(&row.entry.path)
                        .map(|m| m.file_type().is_dir())
                        .unwrap_or(false);
                    let (item_count, count_truncated) = if is_real_dir {
                        count_dir_items_capped(&self.kernel, &row.entry.path, 0, 1000)
                    } else {
                        (0, false)
                    };
                    self.prompt = PromptState::ConfirmDelete {
                        target: row.entry.path,
                        name: row.entry.name,
                        is_dir: is_real_dir,
                        item_count,
                        count_truncated,
                    };
                }
            }
            KeyCode::Char('?') if plain => {
                self.show_help = true;
            }
            _ => {}
        }
    }

    fn handle_editor_key(&mut self, key: KeyEvent) {
        if self.view_mode == ViewMode::Hex {
            match key.code {
                KeyCode::Down => self.hex_scroll_row = self.hex_scroll_row.saturating_add(1),
                KeyCode::Up => self.hex_scroll_row = self.hex_scroll_row.saturating_sub(1),
                KeyCode::PageDown => {
                    self.hex_scroll_row =
                        self.hex_scroll_row.saturating_add(self.viewport_height.max(1));
                }
                KeyCode::PageUp => {
                    self.hex_scroll_row =
                        self.hex_scroll_row.saturating_sub(self.viewport_height.max(1));
                }
                KeyCode::Home => self.hex_scroll_row = 0,
                _ => {}
            }
            return;
        }

        let plain = no_ctrl_alt(key.modifiers);
        if key.code != KeyCode::Enter {
            self.pending_crlf_lf = false;
        }
        match key.code {
            KeyCode::Left => {
                if let Ok(prev) = self.kernel.prev_char_boundary(self.buffer_id, self.cursor_byte) {
                    self.cursor_byte = prev.max(self.bom_floor());
                    self.ensure_cursor_visible();
                }
            }
            KeyCode::Right => {
                if let Ok(next) = self.kernel.next_char_boundary(self.buffer_id, self.cursor_byte) {
                    self.cursor_byte = next;
                    self.ensure_cursor_visible();
                }
            }
            KeyCode::Up => {
                let (line, col) = self.cursor_line_col();
                if line > 0 {
                    self.move_to_line_col(line - 1, col);
                }
            }
            KeyCode::Down => {
                let (line, col) = self.cursor_line_col();
                let total = self
                    .kernel
                    .buffer_info(self.buffer_id)
                    .map(|i| i.line_count)
                    .unwrap_or(1);
                if line + 1 < total {
                    self.move_to_line_col(line + 1, col);
                }
            }
            KeyCode::Home => {
                let (line, _) = self.cursor_line_col();
                self.move_to_line_col(line, 0);
            }
            KeyCode::End => {
                let (line, _) = self.cursor_line_col();
                if let Ok(range) = self.kernel.line_content_range(self.buffer_id, line) {
                    self.cursor_byte = range.end;
                    self.ensure_cursor_visible();
                }
            }
            KeyCode::PageDown => {
                let (line, col) = self.cursor_line_col();
                let total = self
                    .kernel
                    .buffer_info(self.buffer_id)
                    .map(|i| i.line_count)
                    .unwrap_or(1);
                let target = line.saturating_add(self.viewport_height.max(1)).min(total - 1);
                self.move_to_line_col(target, col);
            }
            KeyCode::PageUp => {
                let (line, col) = self.cursor_line_col();
                let target = line.saturating_sub(self.viewport_height.max(1));
                self.move_to_line_col(target, col);
            }
            KeyCode::Tab if plain && self.is_editable_text() => {
                self.insert_bytes(b"\t");
            }
            KeyCode::Enter if plain && self.is_editable_text() => {
                let (line, _) = self.cursor_line_col();
                let nl = self
                    .kernel
                    .line_ending_at(self.buffer_id, line)
                    .unwrap_or("\n");
                self.insert_bytes(nl.as_bytes());
                self.pending_crlf_lf = true;
            }
            KeyCode::Backspace => {
                let floor = self.bom_floor();
                if self.is_editable_text()
                    && self.cursor_byte > floor
                    && let Ok(prev) =
                        self.kernel.prev_char_boundary(self.buffer_id, self.cursor_byte)
                {
                    let prev = prev.max(floor);
                    if prev < self.cursor_byte {
                        self.delete_range(prev..self.cursor_byte);
                    }
                }
            }
            KeyCode::Delete => {
                if self.is_editable_text()
                    && let Ok(next) =
                        self.kernel.next_char_boundary(self.buffer_id, self.cursor_byte)
                        && next > self.cursor_byte {
                            self.delete_range(self.cursor_byte..next);
                        }
            }
            KeyCode::Char(ch) if plain && self.is_editable_text() => {
                let mut buf = [0u8; 4];
                let bytes = ch.encode_utf8(&mut buf).as_bytes();
                self.insert_bytes(bytes);
            }
            KeyCode::Char(_) | KeyCode::Enter | KeyCode::Tab
                if plain
                    && !self.is_editable_text()
                    && self
                        .kernel
                        .buffer_info(self.buffer_id)
                        .is_ok_and(|i| i.editability == Editability::LargeFileReadOnly) =>
            {
                self.status_message =
                    "Large file (>64 MiB) is read-only — press F5 to enable editing".to_owned();
            }
            _ => {}
        }
    }

    fn find_from(&mut self, query: &str, start_offset: usize) {
        let needle = query.as_bytes();
        if needle.is_empty() {
            return;
        }
        match self.kernel.find_bytes(self.buffer_id, start_offset, needle, true) {
            Ok(Some(offset)) => {
                self.cursor_byte = offset;
                let (ln, col) = self.cursor_line_col();
                self.scroll_top = ln.saturating_sub(self.viewport_height / 2);
                self.status_message =
                    format!("Found '{query}' at Ln {}, Col {} (F3 next)", ln + 1, col + 1);
            }
            Ok(None) => {
                self.status_message = format!("Not found: '{query}'");
            }
            Err(e) => {
                self.status_message = format!("Search failed: {e}");
            }
        }
    }

    fn kill_to_end_of_line(&mut self) {
        if !self.is_editable_text() {
            return;
        }
        let (line, _) = self.cursor_line_col();
        let Ok(range) = self.kernel.line_content_range(self.buffer_id, line) else {
            return;
        };
        let kill_range = if self.cursor_byte < range.end {
            self.cursor_byte..range.end
        } else {
            let next = self
                .kernel
                .next_char_boundary(self.buffer_id, self.cursor_byte)
                .unwrap_or(self.cursor_byte);
            self.cursor_byte..next
        };
        if kill_range.is_empty() {
            return;
        }
        if let Ok(killed) = self.kernel.read_bytes(self.buffer_id, None, kill_range.clone()) {
            self.kill_ring = killed;
        }
        self.delete_range(kill_range);
        self.status_message = "Killed to end of line (Ctrl+U to yank)".to_owned();
    }

    fn is_editable_text(&mut self) -> bool {
        match self.kernel.buffer_editability(self.buffer_id) {
            Ok(Editability::EditableText) => true,
            Ok(editability) => {
                self.status_message = format!("Buffer is read-only ({editability:?})");
                false
            }
            Err(_) => false,
        }
    }

    fn insert_bytes(&mut self, bytes: &[u8]) {
        let pos = self.cursor_byte;
        let new_pos = pos + bytes.len();
        let op = EditOp::ReplaceBytesWithCaret {
            range: pos..pos,
            bytes: bytes.to_vec(),
            caret_before: CaretSnapshot {
                anchor: pos,
                focus: pos,
            },
            caret_after: CaretSnapshot {
                anchor: new_pos,
                focus: new_pos,
            },
        };
        match self.kernel.apply_edit(self.buffer_id, op) {
            Ok(_) => {
                self.cursor_byte = new_pos;
                self.ensure_cursor_visible();
                self.recovery_dirty = true;
                self.last_edit_at = Some(Instant::now());
                self.sync_lsp_did_change();
            }
            Err(e) => self.status_message = format!("Edit failed: {e}"),
        }
    }

    fn delete_range(&mut self, range: std::ops::Range<usize>) {
        let before_pos = self.cursor_byte;
        let after_pos = range.start;
        let op = EditOp::ReplaceBytesWithCaret {
            range,
            bytes: Vec::new(),
            caret_before: CaretSnapshot {
                anchor: before_pos,
                focus: before_pos,
            },
            caret_after: CaretSnapshot {
                anchor: after_pos,
                focus: after_pos,
            },
        };
        match self.kernel.apply_edit(self.buffer_id, op) {
            Ok(_) => {
                self.cursor_byte = after_pos.max(self.bom_floor());
                self.ensure_cursor_visible();
                self.recovery_dirty = true;
                self.last_edit_at = Some(Instant::now());
                self.sync_lsp_did_change();
            }
            Err(e) => self.status_message = format!("Delete failed: {e}"),
        }
    }

    fn move_to_line_col(&mut self, line: usize, col: usize) {
        if let Ok(range) = self.kernel.line_content_range(self.buffer_id, line) {
            let clamped_col = col.min(range.end - range.start);
            if let Ok(byte) = self.kernel.pos_to_byte(
                self.buffer_id,
                TextPosition {
                    line: line as u32,
                    col: clamped_col as u32,
                },
                PositionEncoding::Utf8Bytes,
            ) {
                self.cursor_byte = byte.max(self.bom_floor());
                self.ensure_cursor_visible();
            }
        }
    }

    fn ensure_cursor_visible(&mut self) {
        let (line, _) = self.cursor_line_col();
        let h = self.viewport_height.max(1);
        if line < self.scroll_top {
            self.scroll_top = line;
        } else if line >= self.scroll_top + h {
            self.scroll_top = line + 1 - h;
        }
    }
}

/// Validates that `rel` is a safe relative path that stays strictly inside
/// `explorer_root` even across symlinks (canonicalizing `explorer_root` and
/// the nearest existing ancestor of the target path).
fn confine_relative_path(
    base_dir: &Path,
    explorer_root: &Path,
    rel: &str,
) -> Result<PathBuf, &'static str> {
    if rel.chars().any(|c| c.is_control()) {
        return Err("path contains control characters");
    }
    let rel_path = Path::new(rel);
    if rel_path.is_absolute() {
        return Err("absolute paths are not allowed in Explorer");
    }
    for comp in rel_path.components() {
        match comp {
            Component::Normal(_) | Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err("path traversal outside Explorer root is blocked");
            }
        }
    }
    let joined = base_dir.join(rel_path);
    if !joined.starts_with(explorer_root) {
        return Err("path escapes Explorer root");
    }
    if let Ok(canon_root) = std::fs::canonicalize(explorer_root) {
        let mut ancestor = joined.as_path();
        while !ancestor.exists() {
            match ancestor.parent() {
                Some(p) if !p.as_os_str().is_empty() => ancestor = p,
                _ => break,
            }
        }
        if let Ok(canon_ancestor) = std::fs::canonicalize(ancestor)
            && !canon_ancestor.starts_with(&canon_root)
        {
            return Err("symlink path escapes Explorer root");
        }
    }
    Ok(joined)
}

/// Workspace-confined Save-As path policy:
/// - Relative paths are confined inside `explorer_root` (no `..` or symlink escapes).
/// - Absolute paths are allowed ONLY if they stay strictly within `explorer_root`
///   (and their deepest existing ancestor canonicalizes inside `explorer_root`).
fn confine_save_as_path(explorer_root: &Path, input: &str) -> Result<PathBuf, &'static str> {
    let raw = Path::new(input);
    if !raw.is_absolute() {
        return confine_relative_path(explorer_root, explorer_root, input);
    }
    for comp in raw.components() {
        if matches!(comp, Component::ParentDir) {
            return Err("path traversal outside workspace root is blocked");
        }
    }
    let canon_root = std::fs::canonicalize(explorer_root).unwrap_or_else(|_| explorer_root.to_path_buf());
    if !raw.starts_with(explorer_root) && !raw.starts_with(&canon_root) {
        return Err("Save As outside workspace root is blocked");
    }
    let mut ancestor = raw;
    while !ancestor.exists() {
        match ancestor.parent() {
            Some(p) if !p.as_os_str().is_empty() => ancestor = p,
            _ => break,
        }
    }
    if let Ok(canon_ancestor) = std::fs::canonicalize(ancestor)
        && !canon_ancestor.starts_with(&canon_root)
    {
        return Err("symlink path escapes workspace root");
    }
    Ok(raw.to_path_buf())
}

fn count_dir_items_capped(kernel: &Kernel, dir: &Path, depth: usize, cap: usize) -> (usize, bool) {
    if cap == 0 {
        return (0, true);
    }
    let Ok(entries) = kernel.list_directory(dir) else {
        return (0, false);
    };
    if depth >= 64 {
        return (0, !entries.is_empty());
    }
    let mut total = 0usize;
    let mut truncated = false;
    for entry in entries {
        total += 1;
        if total >= cap {
            return (cap, true);
        }
        // Only recurse into real directories (never follow symlinks)
        let is_real_dir = std::fs::symlink_metadata(&entry.path)
            .map(|m| m.file_type().is_dir())
            .unwrap_or(false);
        if is_real_dir {
            let (sub, sub_trunc) =
                count_dir_items_capped(kernel, &entry.path, depth + 1, cap - total);
            total += sub;
            truncated |= sub_trunc;
            if total >= cap {
                return (cap, true);
            }
        }
    }
    (total, truncated)
}

fn canonical_parent_of(path: &Path) -> Option<PathBuf> {
    let parent = path.parent().filter(|p| !p.as_os_str().is_empty())?;
    std::fs::canonicalize(parent).ok()
}

fn absolutize_path(path: &Path) -> PathBuf {
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(path)
    }
}

fn resolve_symlink_truename(path: &Path, explorer_root: &Path) -> (PathBuf, Option<String>) {
    let abs = absolutize_path(path);
    let direct_symlink = std::fs::symlink_metadata(&abs)
        .map(|m| m.file_type().is_symlink())
        .unwrap_or(false);
    if let Ok(canon) = std::fs::canonicalize(&abs) {
        let canon_root =
            std::fs::canonicalize(explorer_root).unwrap_or_else(|_| absolutize_path(explorer_root));
        if direct_symlink || canon != abs {
            let note = if canon.starts_with(&canon_root) {
                format!("Opened symlink target {}", canon.display())
            } else {
                format!(
                    "Opened symlink target {} (outside workspace)",
                    canon.display()
                )
            };
            return (canon, Some(note));
        }
        return (canon, None);
    }
    (abs, None)
}

fn file_or_new_source(p: &Path) -> BufferSource {
    if p.exists() {
        BufferSource::FilePath(p.to_path_buf())
    } else {
        let name = p
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("untitled")
            .to_owned();
        BufferSource::from_bytes_with_path(name, p.to_path_buf(), b"")
    }
}

fn doc_id_for_path(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

fn language_id_for_path(path: &Path) -> &'static str {
    match path.extension().and_then(|e| e.to_str()) {
        Some("rs") => "rust",
        Some("py") => "python",
        Some("js" | "mjs" | "cjs") => "javascript",
        Some("ts" | "mts" | "cts") => "typescript",
        Some("c" | "h") => "c",
        Some("cc" | "cpp" | "cxx" | "hpp") => "cpp",
        Some("go") => "go",
        Some("json") => "json",
        Some("toml") => "toml",
        Some("md") => "markdown",
        _ => "plaintext",
    }
}
