use crate::explorer::FolderExplorer;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use dream_kernel::{
    BufferId, BufferInfo, BufferSource, CaretSnapshot, ConflictResolution, EditOp, Editability,
    ExternalChangeOutcome, Kernel, KernelError, PendingRecovery, PositionEncoding, TextPosition,
};
use std::path::{Path, PathBuf};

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
    NewFile { base_dir: PathBuf, input: String },
    NewFolder { base_dir: PathBuf, input: String },
    Rename { from: PathBuf, input: String },
    ConfirmDelete { target: PathBuf, name: String },
    Find { input: String },
    GotoLine { input: String },
    SaveAs { input: String },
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
    pub explorer: FolderExplorer,
    pub show_explorer: bool,
    pub show_help: bool,
    pub focus: FocusPane,
    pub kill_ring: Vec<u8>,
    pub last_search: String,
    quit_armed: bool,
    pub viewport_height: usize,
}

impl TuiApp {
    /// Opens `path` (file, directory, or empty scratch buffer if `None`) and checks
    /// `recovery_dir` for any matching crash-recovery snapshot.
    pub fn open(path: Option<PathBuf>, recovery_dir: PathBuf) -> Result<Self, KernelError> {
        let mut kernel = Kernel::new();

        let (initial_file, explorer_root, open_in_explorer) = match path {
            Some(p) if p.is_dir() => (None, p, true),
            Some(p) => {
                let root = p
                    .parent()
                    .filter(|d| !d.as_os_str().is_empty())
                    .map(Path::to_path_buf)
                    .unwrap_or_else(|| {
                        std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
                    });
                (Some(p), root, false)
            }
            None => {
                let root = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
                (None, root, false)
            }
        };

        let explorer = FolderExplorer::new(explorer_root, &kernel);

        let (source, doc_id) = match &initial_file {
            Some(p) => (file_or_new_source(p), doc_id_for_path(p)),
            None => (BufferSource::from_bytes("untitled", b""), "untitled".to_owned()),
        };

        let buffer_id = kernel.open_buffer(source)?;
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
            viewport_height: 20,
        };

        app.sync_mode_and_recovery(initial_file.as_deref())?;
        Ok(app)
    }

    /// Opens a file from the folder explorer into the active editor buffer.
    pub fn open_file_in_editor(&mut self, path: &Path) -> Result<(), KernelError> {
        let old_id = self.buffer_id;
        let new_id = self.kernel.open_buffer(file_or_new_source(path))?;
        let _ = self.kernel.close_buffer(old_id);

        self.buffer_id = new_id;
        self.doc_id = doc_id_for_path(path);
        self.cursor_byte = 0;
        self.scroll_top = 0;
        self.hex_scroll_row = 0;
        self.last_recovery_path = None;
        self.quit_armed = false;
        self.focus = FocusPane::Editor;
        self.sync_mode_and_recovery(Some(path))
    }

    fn sync_mode_and_recovery(&mut self, path: Option<&Path>) -> Result<(), KernelError> {
        let info = self.kernel.buffer_info(self.buffer_id)?;
        let (view_mode, mut status_message) = match info.editability {
            Editability::InvalidBytesReadOnlyOrHex => (
                ViewMode::Hex,
                "Binary / invalid UTF-8 detected — opened in Hex view (Ctrl+H to toggle)"
                    .to_owned(),
            ),
            Editability::LargeFileReadOnly => (
                ViewMode::Text,
                "Large file (>2 MiB) — read-only viewport mode".to_owned(),
            ),
            _ => (
                ViewMode::Text,
                "F1 Help | Ctrl+B Explorer | Ctrl+F Find | Ctrl+G Goto | Ctrl+S Save | Ctrl+Q Quit"
                    .to_owned(),
            ),
        };

        let mut prompt = PromptState::None;
        if let Ok(pending) = self.kernel.scan_recoveries(&self.recovery_dir) {
            if let Some(rec) = pending.into_iter().find(|r| {
                r.doc_id == self.doc_id
                    || (path.is_some() && r.original_path.as_deref() == path)
            }) {
                status_message =
                    "Crash recovery snapshot found — press [R] to recover or [D] to discard"
                        .to_owned();
                prompt = PromptState::PendingRecovery(rec);
            }
        }

        self.view_mode = view_mode;
        self.status_message = status_message;
        self.prompt = prompt;
        Ok(())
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

    /// Writes a checksummed crash-recovery snapshot for the active buffer.
    pub fn write_recovery_snapshot(&mut self) -> Result<PathBuf, KernelError> {
        let snap =
            self.kernel
                .write_recovery_snapshot(self.buffer_id, &self.recovery_dir, &self.doc_id)?;
        self.last_recovery_path = Some(snap.clone());
        Ok(snap)
    }

    /// Handles a single keyboard event. Returns `true` when the app should exit.
    pub fn handle_key(&mut self, key: KeyEvent) -> bool {
        // Help overlay toggle / dismiss
        if key.code == KeyCode::F(1) {
            self.show_help = !self.show_help;
            return false;
        }
        if self.show_help {
            if matches!(key.code, KeyCode::Esc | KeyCode::Char('q') | KeyCode::Enter) {
                self.show_help = false;
            }
            return false;
        }

        if let Some(should_quit) = self.handle_prompt_key(key) {
            return should_quit;
        }

        // F2 Save As / F3 Find Next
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
                    self.find_next(&query);
                } else {
                    self.prompt = PromptState::Find {
                        input: String::new(),
                    };
                }
                return false;
            }
            _ => {}
        }

        // Global Ctrl shortcuts
        if key.modifiers.contains(KeyModifiers::CONTROL) {
            match key.code {
                KeyCode::Char('q') => {
                    let dirty = self
                        .kernel
                        .buffer_info(self.buffer_id)
                        .map(|i| i.is_dirty)
                        .unwrap_or(false);
                    if dirty && !self.quit_armed {
                        self.quit_armed = true;
                        self.status_message =
                            "Unsaved changes — press Ctrl+Q again to quit without saving"
                                .to_owned();
                        return false;
                    }
                    return true;
                }
                KeyCode::Char('b') => {
                    self.quit_armed = false;
                    self.show_explorer = !self.show_explorer;
                    if !self.show_explorer {
                        self.focus = FocusPane::Editor;
                    } else {
                        self.explorer.refresh(&self.kernel);
                    }
                    return false;
                }
                KeyCode::Char('f') => {
                    self.quit_armed = false;
                    self.focus = FocusPane::Editor;
                    self.prompt = PromptState::Find {
                        input: self.last_search.clone(),
                    };
                    return false;
                }
                KeyCode::Char('g') => {
                    self.quit_armed = false;
                    self.focus = FocusPane::Editor;
                    self.prompt = PromptState::GotoLine {
                        input: String::new(),
                    };
                    return false;
                }
                KeyCode::Char('l') => {
                    self.quit_armed = false;
                    let (line, _) = self.cursor_line_col();
                    self.scroll_top = line.saturating_sub(self.viewport_height / 2);
                    return false;
                }
                KeyCode::Char('a') if self.focus == FocusPane::Editor => {
                    self.quit_armed = false;
                    let (line, _) = self.cursor_line_col();
                    self.move_to_line_col(line, 0);
                    return false;
                }
                KeyCode::Char('e') if self.focus == FocusPane::Editor => {
                    self.quit_armed = false;
                    let (line, _) = self.cursor_line_col();
                    if let Ok(range) = self.kernel.line_content_range(self.buffer_id, line) {
                        self.cursor_byte = range.end;
                        self.ensure_cursor_visible();
                    }
                    return false;
                }
                KeyCode::Char('k') if self.focus == FocusPane::Editor => {
                    self.quit_armed = false;
                    self.kill_to_end_of_line();
                    return false;
                }
                KeyCode::Char('u') if self.focus == FocusPane::Editor => {
                    self.quit_armed = false;
                    if self.is_editable_text() && !self.kill_ring.is_empty() {
                        let bytes = self.kill_ring.clone();
                        self.insert_bytes(&bytes);
                        self.status_message = "Yanked from kill ring".to_owned();
                    }
                    return false;
                }
                KeyCode::Char('s') => {
                    self.quit_armed = false;
                    match self.kernel.save_buffer(self.buffer_id) {
                        Ok(()) => {
                            if let Some(p) = self.last_recovery_path.take() {
                                let _ = self.kernel.clear_recovery_snapshot(&p);
                            }
                            self.explorer.refresh(&self.kernel);
                            self.status_message = "Saved".to_owned();
                        }
                        Err(e) => {
                            self.status_message = format!("Save failed: {e}");
                        }
                    }
                    return false;
                }
                KeyCode::Char('z') => {
                    self.quit_armed = false;
                    match self.kernel.undo(self.buffer_id) {
                        Ok(Some(caret)) => {
                            self.cursor_byte = caret.focus;
                            self.ensure_cursor_visible();
                            let _ = self.write_recovery_snapshot();
                            self.status_message = "Undid last edit".to_owned();
                        }
                        Ok(None) => self.status_message = "Nothing to undo".to_owned(),
                        Err(e) => self.status_message = format!("Undo error: {e}"),
                    }
                    return false;
                }
                KeyCode::Char('y') => {
                    self.quit_armed = false;
                    match self.kernel.redo(self.buffer_id) {
                        Ok(Some(caret)) => {
                            self.cursor_byte = caret.focus;
                            self.ensure_cursor_visible();
                            let _ = self.write_recovery_snapshot();
                            self.status_message = "Redid edit".to_owned();
                        }
                        Ok(None) => self.status_message = "Nothing to redo".to_owned(),
                        Err(e) => self.status_message = format!("Redo error: {e}"),
                    }
                    return false;
                }
                KeyCode::Char('h') => {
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
                _ => {}
            }
        }

        // Switch focus between Explorer and Editor with Tab
        if key.code == KeyCode::Tab && self.show_explorer {
            self.quit_armed = false;
            self.focus = match self.focus {
                FocusPane::Explorer => FocusPane::Editor,
                FocusPane::Editor => {
                    self.explorer.refresh(&self.kernel);
                    FocusPane::Explorer
                }
            };
            return false;
        }

        self.quit_armed = false;

        match self.focus {
            FocusPane::Explorer => self.handle_explorer_key(key),
            FocusPane::Editor => self.handle_editor_key(key),
        }

        false
    }

    fn handle_prompt_key(&mut self, key: KeyEvent) -> Option<bool> {
        match self.prompt.clone() {
            PromptState::None => None,
            PromptState::PendingRecovery(rec) => {
                match key.code {
                    KeyCode::Char('r' | 'R') => match self.kernel.restore_recovery(&rec) {
                        Ok(new_id) => {
                            let _ = self.kernel.close_buffer(self.buffer_id);
                            self.buffer_id = new_id;
                            self.cursor_byte = 0;
                            self.scroll_top = 0;
                            let _ = self.kernel.clear_recovery_snapshot(&rec.snapshot_path);
                            self.prompt = PromptState::None;
                            self.status_message =
                                "Recovered unsaved edits from snapshot".to_owned();
                        }
                        Err(e) => self.status_message = format!("Recovery failed: {e}"),
                    },
                    KeyCode::Char('d' | 'D') => {
                        let _ = self.kernel.clear_recovery_snapshot(&rec.snapshot_path);
                        self.prompt = PromptState::None;
                        self.status_message = "Discarded crash-recovery snapshot".to_owned();
                    }
                    KeyCode::Char('q') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                        return Some(true);
                    }
                    _ => {}
                }
                Some(false)
            }
            PromptState::DiskConflict => {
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
                        self.status_message = "Kept in-memory edits".to_owned();
                    }
                    KeyCode::Char('q') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                        return Some(true);
                    }
                    _ => {}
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
                            let target = base_dir.join(trimmed);
                            match self.kernel.create_file(&target) {
                                Ok(()) => {
                                    self.explorer.expanded.insert(base_dir);
                                    self.explorer.refresh(&self.kernel);
                                    self.explorer.select_path(&target);
                                    self.prompt = PromptState::None;
                                    if let Err(e) = self.open_file_in_editor(&target) {
                                        self.status_message = format!("Created, open failed: {e}");
                                    } else {
                                        self.status_message =
                                            format!("Created {}", target.display());
                                    }
                                }
                                Err(e) => {
                                    self.prompt = PromptState::None;
                                    self.status_message = format!("Create file failed: {e}");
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
                    KeyCode::Char(c) => {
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
                            let target = base_dir.join(trimmed);
                            match self.kernel.create_dir(&target) {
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
                            }
                        }
                        self.prompt = PromptState::None;
                    }
                    KeyCode::Backspace => {
                        input.pop();
                        self.prompt = PromptState::NewFolder { base_dir, input };
                    }
                    KeyCode::Char(c) => {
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
                            let to = from
                                .parent()
                                .map(|p| p.join(trimmed))
                                .unwrap_or_else(|| PathBuf::from(trimmed));
                            match self.kernel.rename_path(&from, &to) {
                                Ok(()) => {
                                    self.explorer.refresh(&self.kernel);
                                    self.explorer.select_path(&to);
                                    self.status_message = format!("Renamed to {trimmed}");
                                }
                                Err(e) => self.status_message = format!("Rename failed: {e}"),
                            }
                        }
                        self.prompt = PromptState::None;
                    }
                    KeyCode::Backspace => {
                        input.pop();
                        self.prompt = PromptState::Rename { from, input };
                    }
                    KeyCode::Char(c) => {
                        input.push(c);
                        self.prompt = PromptState::Rename { from, input };
                    }
                    _ => {}
                }
                Some(false)
            }
            PromptState::ConfirmDelete { target, name } => {
                match key.code {
                    KeyCode::Char('y' | 'Y') => match self.kernel.delete_path(&target) {
                        Ok(()) => {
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
                Some(false)
            }
            PromptState::Find { mut input } => {
                match key.code {
                    KeyCode::Esc => {
                        self.prompt = PromptState::None;
                        self.status_message = "Search cancelled".to_owned();
                    }
                    KeyCode::Enter => {
                        self.prompt = PromptState::None;
                        if !input.is_empty() {
                            self.last_search = input.clone();
                            self.find_next(&input);
                        }
                    }
                    KeyCode::Backspace => {
                        input.pop();
                        self.prompt = PromptState::Find { input };
                    }
                    KeyCode::Char(c) => {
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
                            let total = self
                                .buffer_info()
                                .map(|i| i.line_count)
                                .unwrap_or(1);
                            let clamped = target.min(total.saturating_sub(1));
                            self.move_to_line_col(clamped, 0);
                            self.scroll_top = clamped.saturating_sub(self.viewport_height / 2);
                            self.status_message = format!("Jumped to line {}", clamped + 1);
                        } else {
                            self.status_message = "Invalid line number".to_owned();
                        }
                    }
                    KeyCode::Backspace => {
                        input.pop();
                        self.prompt = PromptState::GotoLine { input };
                    }
                    KeyCode::Char(c) if c.is_ascii_digit() => {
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
                            let target = PathBuf::from(trimmed);
                            match self.kernel.save_buffer_as(self.buffer_id, target.clone()) {
                                Ok(()) => {
                                    if let Some(p) = self.last_recovery_path.take() {
                                        let _ = self.kernel.clear_recovery_snapshot(&p);
                                    }
                                    self.doc_id = doc_id_for_path(&target);
                                    self.explorer.refresh(&self.kernel);
                                    self.status_message = format!("Saved as {}", target.display());
                                }
                                Err(e) => self.status_message = format!("Save As failed: {e}"),
                            }
                        }
                    }
                    KeyCode::Backspace => {
                        input.pop();
                        self.prompt = PromptState::SaveAs { input };
                    }
                    KeyCode::Char(c) => {
                        input.push(c);
                        self.prompt = PromptState::SaveAs { input };
                    }
                    _ => {}
                }
                Some(false)
            }
        }
    }

    fn handle_explorer_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Up | KeyCode::Char('k') => {
                self.explorer.move_up();
                self.explorer.ensure_visible(self.viewport_height);
            }
            KeyCode::Down | KeyCode::Char('j') => {
                self.explorer.move_down();
                self.explorer.ensure_visible(self.viewport_height);
            }
            KeyCode::Enter | KeyCode::Right | KeyCode::Char('l') => {
                if let Some(file_path) = self.explorer.activate_selected(&self.kernel) {
                    if let Err(e) = self.open_file_in_editor(&file_path) {
                        self.status_message = format!("Open failed: {e}");
                    }
                }
                self.explorer.ensure_visible(self.viewport_height);
            }
            KeyCode::Left | KeyCode::Char('h') => {
                self.explorer.collapse_or_parent(&self.kernel);
                self.explorer.ensure_visible(self.viewport_height);
            }
            KeyCode::Backspace => {
                self.explorer.go_up_root(&self.kernel);
                self.status_message = format!("Explorer root: {}", self.explorer.root.display());
            }
            KeyCode::Char('.') => {
                self.explorer.toggle_hidden(&self.kernel);
                self.status_message = if self.explorer.show_hidden {
                    "Showing hidden files".to_owned()
                } else {
                    "Hiding dotfiles".to_owned()
                };
            }
            KeyCode::Char('n') => {
                let base_dir = self.explorer.target_dir_for_create();
                self.prompt = PromptState::NewFile {
                    base_dir,
                    input: String::new(),
                };
            }
            KeyCode::Char('m') => {
                let base_dir = self.explorer.target_dir_for_create();
                self.prompt = PromptState::NewFolder {
                    base_dir,
                    input: String::new(),
                };
            }
            KeyCode::Char('r') => {
                if let Some(row) = self.explorer.selected_row().cloned() {
                    self.prompt = PromptState::Rename {
                        from: row.entry.path,
                        input: row.entry.name,
                    };
                }
            }
            KeyCode::Char('d') => {
                if let Some(row) = self.explorer.selected_row().cloned() {
                    self.prompt = PromptState::ConfirmDelete {
                        target: row.entry.path,
                        name: row.entry.name,
                    };
                }
            }
            KeyCode::Char('?') => {
                self.show_help = true;
            }
            _ => {}
        }
    }

    fn find_next(&mut self, query: &str) {
        let needle = query.as_bytes();
        if needle.is_empty() {
            return;
        }
        let Ok(snap) = self.kernel.snapshot_buffer(self.buffer_id) else {
            return;
        };
        let hay = &*snap.bytes;
        if hay.len() < needle.len() {
            self.status_message = format!("Not found: '{query}'");
            return;
        }

        let start = self.cursor_byte.saturating_add(1).min(hay.len());
        let found = find_subslice(&hay[start..], needle)
            .map(|rel| start + rel)
            .or_else(|| find_subslice(&hay[..start.min(hay.len())], needle));

        if let Some(offset) = found {
            self.cursor_byte = offset;
            let (ln, col) = self.cursor_line_col();
            self.scroll_top = ln.saturating_sub(self.viewport_height / 2);
            self.status_message = format!("Found '{query}' at Ln {}, Col {} (F3 next)", ln + 1, col + 1);
        } else {
            self.status_message = format!("Not found: '{query}'");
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
            // At end of line: kill the line break itself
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

        match key.code {
            KeyCode::Left => {
                if let Ok(prev) = self.kernel.prev_char_boundary(self.buffer_id, self.cursor_byte) {
                    self.cursor_byte = prev;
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
            KeyCode::Enter => {
                if self.is_editable_text() {
                    let (line, _) = self.cursor_line_col();
                    let nl = self
                        .kernel
                        .line_ending_at(self.buffer_id, line)
                        .unwrap_or("\n");
                    self.insert_bytes(nl.as_bytes());
                }
            }
            KeyCode::Backspace => {
                if self.is_editable_text() && self.cursor_byte > 0 {
                    if let Ok(prev) =
                        self.kernel.prev_char_boundary(self.buffer_id, self.cursor_byte)
                    {
                        self.delete_range(prev..self.cursor_byte);
                    }
                }
            }
            KeyCode::Delete => {
                if self.is_editable_text() {
                    if let Ok(next) =
                        self.kernel.next_char_boundary(self.buffer_id, self.cursor_byte)
                    {
                        if next > self.cursor_byte {
                            self.delete_range(self.cursor_byte..next);
                        }
                    }
                }
            }
            KeyCode::Char(ch) if self.is_editable_text() => {
                let mut buf = [0u8; 4];
                let bytes = ch.encode_utf8(&mut buf).as_bytes();
                self.insert_bytes(bytes);
            }
            _ => {}
        }
    }

    fn is_editable_text(&mut self) -> bool {
        match self.kernel.buffer_info(self.buffer_id) {
            Ok(info) if info.editability == Editability::EditableText => true,
            Ok(info) => {
                self.status_message = format!("Buffer is read-only ({:?})", info.editability);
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
                let _ = self.write_recovery_snapshot();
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
                self.cursor_byte = after_pos;
                self.ensure_cursor_visible();
                let _ = self.write_recovery_snapshot();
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
                self.cursor_byte = byte;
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

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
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
    path.to_string_lossy()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect()
}
