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

/// Non-modal banner prompt requiring a single-key user choice.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PromptState {
    None,
    PendingRecovery(PendingRecovery),
    DiskConflict,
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
    quit_armed: bool,
    pub viewport_height: usize,
}

impl TuiApp {
    /// Opens `path` (or an empty scratch buffer if `None`) and checks `recovery_dir`
    /// for any matching crash-recovery snapshot.
    pub fn open(path: Option<PathBuf>, recovery_dir: PathBuf) -> Result<Self, KernelError> {
        let mut kernel = Kernel::new();
        let (source, doc_id) = match &path {
            Some(p) => {
                let id = doc_id_for_path(p);
                let src = if p.exists() {
                    BufferSource::FilePath(p.clone())
                } else {
                    let name = p
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or("untitled")
                        .to_owned();
                    BufferSource::from_bytes_with_path(name, p.clone(), b"")
                };
                (src, id)
            }
            None => (BufferSource::from_bytes("untitled", b""), "untitled".to_owned()),
        };

        let buffer_id = kernel.open_buffer(source)?;
        let info = kernel.buffer_info(buffer_id)?;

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
                "Ctrl+S Save | Ctrl+Z Undo | Ctrl+Y Redo | Ctrl+H Hex | Ctrl+Q Quit".to_owned(),
            ),
        };

        let mut prompt = PromptState::None;
        if let Ok(pending) = kernel.scan_recoveries(&recovery_dir) {
            if let Some(rec) = pending.into_iter().find(|r| {
                r.doc_id == doc_id
                    || (path.is_some() && r.original_path.as_deref() == path.as_deref())
            }) {
                status_message =
                    "Crash recovery snapshot found — press [R] to recover or [D] to discard"
                        .to_owned();
                prompt = PromptState::PendingRecovery(rec);
            }
        }

        Ok(Self {
            kernel,
            buffer_id,
            cursor_byte: 0,
            scroll_top: 0,
            hex_scroll_row: 0,
            view_mode,
            prompt,
            status_message,
            recovery_dir,
            doc_id,
            last_recovery_path: None,
            quit_armed: false,
            viewport_height: 20,
        })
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
        // Handle modal banner prompts first
        match self.prompt.clone() {
            PromptState::PendingRecovery(rec) => {
                match key.code {
                    KeyCode::Char('r' | 'R') => {
                        match self.kernel.restore_recovery(&rec) {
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
                            Err(e) => {
                                self.status_message = format!("Recovery failed: {e}");
                            }
                        }
                        return false;
                    }
                    KeyCode::Char('d' | 'D') => {
                        let _ = self.kernel.clear_recovery_snapshot(&rec.snapshot_path);
                        self.prompt = PromptState::None;
                        self.status_message = "Discarded crash-recovery snapshot".to_owned();
                        return false;
                    }
                    KeyCode::Char('q') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                        return true;
                    }
                    _ => return false,
                }
            }
            PromptState::DiskConflict => {
                match key.code {
                    KeyCode::Char('r' | 'R') => {
                        match self
                            .kernel
                            .resolve_conflict(self.buffer_id, ConflictResolution::ReloadFromDisk)
                        {
                            Ok(()) => {
                                self.cursor_byte = 0;
                                self.scroll_top = 0;
                                self.prompt = PromptState::None;
                                self.status_message = "Reloaded file from disk".to_owned();
                            }
                            Err(e) => {
                                self.status_message = format!("Reload failed: {e}");
                            }
                        }
                        return false;
                    }
                    KeyCode::Char('k' | 'K') => {
                        let _ = self
                            .kernel
                            .resolve_conflict(self.buffer_id, ConflictResolution::KeepInMemory);
                        self.prompt = PromptState::None;
                        self.status_message = "Kept in-memory edits".to_owned();
                        return false;
                    }
                    KeyCode::Char('q') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                        return true;
                    }
                    _ => return false,
                }
            }
            PromptState::None => {}
        }

        // Ctrl shortcuts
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
                KeyCode::Char('s') => {
                    self.quit_armed = false;
                    match self.kernel.save_buffer(self.buffer_id) {
                        Ok(()) => {
                            if let Some(p) = self.last_recovery_path.take() {
                                let _ = self.kernel.clear_recovery_snapshot(&p);
                            }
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

        self.quit_armed = false;

        // Hex view navigation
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
            return false;
        }

        // Text view navigation & editing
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

        false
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
