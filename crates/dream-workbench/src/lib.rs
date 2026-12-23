#![forbid(unsafe_code)]

//! Pure-Rust, GUI-agnostic IDE workbench state layer on top of [`dream_sdk`].
//!
//! Owns all non-rendering IDE state — multi-caret selections, atomic multi-caret undo
//! grouping, non-mutating IME preedit overlays, VS Code Modern themes, responsive layout
//! breakpoints with 40 px hysteresis, Explorer tree, Find bar, Command Palette, async
//! completion draining, and declarative [`WorkbenchEffect`]s — so `dream-ui` (GPUI)
//! remains a thin renderer and OS event adapter.

pub mod editor_state;
pub mod layout;
pub mod lsp_host;
pub mod settings;
pub mod syntax;
pub mod theme;

use dream_sdk::async_api::{
    AsyncTask, DreamRuntime, LoadedFile, RedrawCoalescer, SaveHandle, SdkError,
};
use dream_sdk::buffer::Editability;
use dream_sdk::buffer::recovery::PendingRecovery;
use dream_sdk::kernel::{
    BufferId, BufferInfo, BufferSource, ConflictResolution, EditOp, FsEntry, FsEntryKind, Kernel,
    KernelError, LineText, PositionEncoding, TextPosition,
};
use editor_state::{EditorViewState, FrameSample, FrameStats, FrameTimeHistogram, Selection, UndoGroupKind};
use layout::{
    ActivityView, FocusTarget, OverlayKind, PanelTab, StatusItem, StatusItemPriority,
    WorkbenchLayout,
};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Instant;
use theme::{DreamTheme, ThemeKind};

/// Declarative side-effects emitted by [`Workbench`] for the thin GUI shell (`dream-ui`)
/// to execute via platform APIs (keeping workbench logic 100% testable without a window).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkbenchEffect {
    CopyToClipboard(String),
    OpenFileDialog,
    OpenFolderDialog,
    SaveAsDialog(BufferId),
    ConfirmQuit { dirty_count: usize },
    QuitApp,
    ShowNotification { message: String, is_error: bool },
}

/// Returns the standard cross-OS crash-recovery directory shared with `dream-tui`.
#[must_use]
pub fn default_recovery_dir() -> PathBuf {
    if let Ok(xdg) = std::env::var("XDG_STATE_HOME")
        && !xdg.is_empty()
        && Path::new(&xdg).is_absolute()
    {
        return PathBuf::from(xdg).join("dream").join("recovery");
    }
    if let Ok(home) = std::env::var("HOME")
        && !home.is_empty()
        && Path::new(&home).is_absolute()
    {
        return PathBuf::from(home)
            .join(".local")
            .join("state")
            .join("dream")
            .join("recovery");
    }
    if let Ok(appdata) = std::env::var("LOCALAPPDATA")
        && !appdata.is_empty()
        && Path::new(&appdata).is_absolute()
    {
        return PathBuf::from(appdata).join("dream").join("recovery");
    }
    std::env::temp_dir().join("dream-recovery")
}

/// Returns the standard cross-OS session state file path (`session.conf`).
#[must_use]
pub fn default_session_path() -> PathBuf {
    dream_sdk::platform::DreamDirs::resolve().session_file()
}

fn validate_single_entry_name(name: &str) -> Result<&str, String> {
    let trimmed = name.trim();
    if trimmed.is_empty()
        || trimmed == "."
        || trimmed == ".."
        || trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed.contains('\0')
    {
        return Err("invalid file or folder name".to_owned());
    }
    Ok(trimmed)
}

/// One open editor tab bound to a `dream-kernel` buffer.
#[derive(Debug)]
pub struct EditorTab {
    pub buffer_id: BufferId,
    pub view: EditorViewState,
    /// Armed dirty-close guard (first close warns, second confirms discard).
    pub close_confirm_armed: bool,
    /// Stable crash-recovery document ID used for `DRMJRN03` delta journaling.
    pub recovery_doc_id: String,
    /// Latest flushed recovery journal/snapshot path on disk (cleared on clean save/close).
    pub recovery_snapshot_path: Option<PathBuf>,
    /// Matching unconsumed crash-recovery snapshot found when opening this file.
    pub pending_recovery: Option<PendingRecovery>,
    /// Per-tab 64-line checkpoint cache for multi-line syntax highlighting state.
    pub syntax_cache: syntax::SyntaxStateCache,
}

/// Flattened Folder Explorer tree row ready for virtualized GUI painting.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExplorerRow {
    pub entry: FsEntry,
    pub depth: usize,
    pub expanded: bool,
}

/// Command Palette entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaletteCommand {
    pub id: &'static str,
    pub title: &'static str,
    pub shortcut: &'static str,
}

/// Built-in workbench commands exposed in the Command Palette.
pub const BUILTIN_COMMANDS: &[PaletteCommand] = &[
    PaletteCommand {
        id: "file.new",
        title: "File: New Untitled File",
        shortcut: "Ctrl+N",
    },
    PaletteCommand {
        id: "file.open",
        title: "File: Open File...",
        shortcut: "Ctrl+O",
    },
    PaletteCommand {
        id: "file.openFolder",
        title: "File: Open Folder...",
        shortcut: "Ctrl+Shift+O",
    },
    PaletteCommand {
        id: "file.quickOpen",
        title: "Go to File...",
        shortcut: "Ctrl+P",
    },
    PaletteCommand {
        id: "edit.goToLine",
        title: "Go to Line/Column...",
        shortcut: "Ctrl+G",
    },
    PaletteCommand {
        id: "file.save",
        title: "File: Save",
        shortcut: "Ctrl+S",
    },
    PaletteCommand {
        id: "file.saveAs",
        title: "File: Save As...",
        shortcut: "Ctrl+Shift+S",
    },
    PaletteCommand {
        id: "file.closeTab",
        title: "View: Close Editor Tab",
        shortcut: "Ctrl+W",
    },
    PaletteCommand {
        id: "edit.find",
        title: "Edit: Find in File",
        shortcut: "Ctrl+F",
    },
    PaletteCommand {
        id: "edit.replace",
        title: "Edit: Find and Replace",
        shortcut: "Ctrl+H",
    },
    PaletteCommand {
        id: "edit.selectNextOccurrence",
        title: "Selection: Add Selection to Next Find Match",
        shortcut: "Ctrl+D",
    },
    PaletteCommand {
        id: "edit.selectLine",
        title: "Selection: Expand Line Selection",
        shortcut: "Ctrl+L",
    },
    PaletteCommand {
        id: "edit.deleteLine",
        title: "Edit: Delete Line",
        shortcut: "Ctrl+Shift+K",
    },
    PaletteCommand {
        id: "edit.duplicateLine",
        title: "Edit: Copy Line Down",
        shortcut: "Shift+Alt+Down",
    },
    PaletteCommand {
        id: "edit.moveLineUp",
        title: "Edit: Move Line Up",
        shortcut: "Alt+Up",
    },
    PaletteCommand {
        id: "edit.moveLineDown",
        title: "Edit: Move Line Down",
        shortcut: "Alt+Down",
    },
    PaletteCommand {
        id: "edit.toggleComment",
        title: "Edit: Toggle Line Comment",
        shortcut: "Ctrl+/",
    },
    PaletteCommand {
        id: "edit.indent",
        title: "Edit: Indent Line",
        shortcut: "Tab",
    },
    PaletteCommand {
        id: "edit.outdent",
        title: "Edit: Outdent Line",
        shortcut: "Shift+Tab",
    },
    PaletteCommand {
        id: "edit.transformUpper",
        title: "Transform to Uppercase",
        shortcut: "",
    },
    PaletteCommand {
        id: "edit.transformLower",
        title: "Transform to Lowercase",
        shortcut: "",
    },
    PaletteCommand {
        id: "edit.sortLinesAsc",
        title: "Sort Lines Ascending",
        shortcut: "",
    },
    PaletteCommand {
        id: "edit.sortLinesDesc",
        title: "Sort Lines Descending",
        shortcut: "",
    },
    PaletteCommand {
        id: "edit.trimTrailingWhitespace",
        title: "Trim Trailing Whitespace",
        shortcut: "",
    },
    PaletteCommand {
        id: "edit.joinLines",
        title: "Edit: Join Lines",
        shortcut: "",
    },
    PaletteCommand {
        id: "explorer.collapseAll",
        title: "Explorer: Collapse Folders in Explorer",
        shortcut: "",
    },
    PaletteCommand {
        id: "file.saveAll",
        title: "File: Save All",
        shortcut: "",
    },
    PaletteCommand {
        id: "file.revert",
        title: "File: Revert File",
        shortcut: "",
    },
    PaletteCommand {
        id: "edit.undo",
        title: "Edit: Undo",
        shortcut: "Ctrl+Z",
    },
    PaletteCommand {
        id: "edit.redo",
        title: "Edit: Redo",
        shortcut: "Ctrl+Y",
    },
    PaletteCommand {
        id: "view.toggleSidebar",
        title: "View: Toggle Primary Side Bar",
        shortcut: "Ctrl+B",
    },
    PaletteCommand {
        id: "view.togglePanel",
        title: "View: Toggle Panel",
        shortcut: "Ctrl+J",
    },
    PaletteCommand {
        id: "view.toggleTerminal",
        title: "View: Toggle Terminal",
        shortcut: "Ctrl+`",
    },
    PaletteCommand {
        id: "view.toggleTheme",
        title: "Preferences: Toggle Dark Modern / Light Modern Theme",
        shortcut: "Ctrl+K Ctrl+T",
    },
    PaletteCommand {
        id: "view.zoomIn",
        title: "View: Zoom In",
        shortcut: "Ctrl+=",
    },
    PaletteCommand {
        id: "view.zoomOut",
        title: "View: Zoom Out",
        shortcut: "Ctrl+-",
    },
    PaletteCommand {
        id: "view.zoomReset",
        title: "View: Reset Zoom",
        shortcut: "Ctrl+0",
    },
    PaletteCommand {
        id: "edit.duplicateLineUp",
        title: "Editor: Copy Line Up",
        shortcut: "Shift+Alt+Up",
    },
    PaletteCommand {
        id: "edit.jumpToBracket",
        title: "Go: Jump to Matching Bracket",
        shortcut: "Ctrl+Shift+\\",
    },
    PaletteCommand {
        id: "workbench.openSettings",
        title: "Preferences: Open Settings",
        shortcut: "Ctrl+,",
    },
    PaletteCommand {
        id: "view.toggleWordWrap",
        title: "View: Toggle Word Wrap",
        shortcut: "Alt+Z",
    },
    PaletteCommand {
        id: "view.problems",
        title: "View: Problems",
        shortcut: "Ctrl+Shift+M",
    },
    PaletteCommand {
        id: "lsp.start",
        title: "LSP: Trust Workspace & Start Language Server",
        shortcut: "",
    },
    PaletteCommand {
        id: "lsp.stop",
        title: "LSP: Stop Language Server",
        shortcut: "",
    },
    PaletteCommand {
        id: "view.toggleTelemetry",
        title: "Developer: Toggle 120 Hz Frame Telemetry",
        shortcut: "F12",
    },
    PaletteCommand {
        id: "buffer.allowLargeEdit",
        title: "Editor: Unlock Large File Editing (>64 MiB)",
        shortcut: "F5",
    },
];

/// Find & Replace widget state (supports non-blocking `search_buffer_async` up to 1 GiB+).
#[derive(Debug)]
pub struct FindState {
    pub visible: bool,
    pub replace_visible: bool,
    pub query: String,
    pub replace_text: String,
    pub case_sensitive: bool,
    pub last_match_offset: Option<usize>,
    /// Already-computed match line numbers (0-based) for the overview ruler (zero scan on paint).
    pub cached_match_lines: Vec<usize>,
    pub searching: bool,
    pub status: Option<String>,
}

impl Default for FindState {
    fn default() -> Self {
        Self {
            visible: false,
            replace_visible: false,
            query: String::new(),
            replace_text: String::new(),
            case_sensitive: true,
            last_match_offset: None,
            cached_match_lines: Vec::new(),
            searching: false,
            status: None,
        }
    }
}

/// A single match returned by workspace-wide Search in Files (`Ctrl+Shift+F`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceSearchMatch {
    pub path: PathBuf,
    pub rel_path: String,
    pub line_1based: usize,
    pub col_byte: usize,
    pub preview: String,
}

/// Complete GUI-agnostic Dream IDE workbench state.
pub struct Workbench {
    pub kernel: Kernel,
    pub runtime: DreamRuntime,
    pub theme: DreamTheme,
    pub layout: WorkbenchLayout,
    pub tabs: Vec<EditorTab>,
    pub active_tab: usize,
    pub workspace_root: PathBuf,
    pub recent_files: Vec<PathBuf>,
    pub recent_folders: Vec<PathBuf>,
    pub explorer_rows: Vec<ExplorerRow>,
    pub explorer_scroll_row: usize,
    pub expanded_dirs: HashSet<PathBuf>,
    dir_cache: HashMap<PathBuf, Vec<FsEntry>>,
    pub quick_open_query: String,
    pub quick_open_selected: usize,
    pub go_to_line_query: String,
    pub find: FindState,
    pub workspace_search_query: String,
    pub workspace_search_results: Vec<WorkspaceSearchMatch>,
    pub workspace_search_status: Option<String>,
    pub git_branch: Option<String>,
    pub settings: settings::DreamSettings,
    pub settings_path: PathBuf,
    pub settings_warnings: Vec<String>,
    pub settings_open: bool,
    pub lsp: lsp_host::LspHost,
    pending_jump_on_open: Option<(PathBuf, usize)>,
    pub palette_query: String,
    pub palette_selected: usize,
    pub status_message: String,
    pub quit_confirm_armed: bool,
    pub frame_histogram: FrameTimeHistogram,
    pub recovery_dir: PathBuf,
    next_recovery_doc_seq: u64,

    // In-flight async handles drained on RedrawCoalescer wakeups
    pending_opens: Vec<AsyncTask<LoadedFile>>,
    pending_saves: HashMap<BufferId, SaveHandle>,
    pending_journal_flushes: Vec<(BufferId, AsyncTask<PathBuf>)>,
    pending_search: Option<(BufferId, AsyncTask<Option<usize>>)>,
    pending_dir_scans: Vec<(PathBuf, AsyncTask<Vec<FsEntry>>)>,
    pending_effects: Vec<WorkbenchEffect>,
}

impl Workbench {
    /// Creates a new workbench anchored at `workspace_root` with an initial scratch buffer.
    pub fn new(workspace_root: PathBuf, redraw: Option<RedrawCoalescer>) -> Self {
        let mut kernel = Kernel::new();
        if let Some(ref coalescer) = redraw {
            kernel.set_waker(coalescer.as_waker_fn());
        }
        let runtime = DreamRuntime::new(redraw);
        let id = kernel
            .open_buffer(BufferSource::from_bytes("untitled", b""))
            .expect("empty scratch buffer must open");
        let mut expanded_dirs = HashSet::new();
        expanded_dirs.insert(workspace_root.clone());
        let initial_doc_id = format!("gui-{}-1", std::process::id());

        let settings_path = settings::DreamSettings::default_path();
        let loaded_settings = settings::DreamSettings::load_from_path(&settings_path);
        let mut settings_warnings = Vec::new();
        for key in loaded_settings.unknown_keys {
            settings_warnings.push(format!("unknown setting key ignored: {key}"));
        }
        settings_warnings.extend(loaded_settings.parse_warnings);
        let theme = if loaded_settings.settings.theme == "light" {
            DreamTheme::light_modern()
        } else {
            DreamTheme::dark_modern()
        };
        let layout = WorkbenchLayout {
            editor_font_size: loaded_settings.settings.font_size.clamp(10.0, 28.0),
            ..Default::default()
        };

        let mut wb = Self {
            kernel,
            runtime,
            theme,
            layout,
            tabs: vec![EditorTab {
                buffer_id: id,
                view: EditorViewState::new(),
                close_confirm_armed: false,
                recovery_doc_id: initial_doc_id,
                recovery_snapshot_path: None,
                pending_recovery: None,
                syntax_cache: syntax::SyntaxStateCache::new(),
            }],
            active_tab: 0,
            workspace_root: workspace_root.clone(),
            recent_files: Vec::new(),
            recent_folders: vec![workspace_root.clone()],
            explorer_rows: Vec::new(),
            explorer_scroll_row: 0,
            expanded_dirs,
            dir_cache: HashMap::new(),
            quick_open_query: String::new(),
            quick_open_selected: 0,
            go_to_line_query: String::new(),
            find: FindState::default(),
            workspace_search_query: String::new(),
            workspace_search_results: Vec::new(),
            workspace_search_status: None,
            git_branch: resolve_git_branch(&workspace_root),
            settings: loaded_settings.settings,
            settings_path,
            settings_warnings,
            settings_open: false,
            lsp: lsp_host::LspHost::new(),
            pending_jump_on_open: None,
            palette_query: String::new(),
            palette_selected: 0,
            status_message: "Ready".to_owned(),
            quit_confirm_armed: false,
            frame_histogram: FrameTimeHistogram::default(),
            recovery_dir: default_recovery_dir(),
            next_recovery_doc_seq: 2,
            pending_opens: Vec::new(),
            pending_saves: HashMap::new(),
            pending_journal_flushes: Vec::new(),
            pending_search: None,
            pending_dir_scans: Vec::new(),
            pending_effects: Vec::new(),
        };
        wb.request_dir_scan(workspace_root);
        wb
    }

    /// Overrides the crash-recovery directory (used by isolated tests and embedders).
    pub fn set_recovery_dir(&mut self, dir: PathBuf) {
        self.recovery_dir = dir;
    }

    fn alloc_recovery_doc_id(&mut self) -> String {
        let seq = self.next_recovery_doc_seq;
        self.next_recovery_doc_seq = self.next_recovery_doc_seq.wrapping_add(1);
        format!("gui-{}-{seq}", std::process::id())
    }

    /// Schedules an off-thread `DRMJRN03` delta journal flush on the reserved durable lane
    /// so unsaved edits survive `SIGKILL` immediately without stalling the UI thread.
    pub fn schedule_recovery_flush(&mut self, id: BufferId) {
        let Some(doc_id) = self
            .tabs
            .iter()
            .find(|t| t.buffer_id == id)
            .map(|t| t.recovery_doc_id.clone())
        else {
            return;
        };
        if let Ok(task) = self.runtime.flush_journal_async(
            &mut self.kernel,
            id,
            self.recovery_dir.clone(),
            doc_id,
        ) {
            self.pending_journal_flushes.push((id, task));
        }
        if let Some(path) = self.kernel.buffer_info(id).ok().and_then(|i| i.path) {
            self.lsp.sync_buffer(&mut self.kernel, id, &path);
        }
    }

    fn scan_matching_recovery(&self, opened_path: &Path) -> Option<PendingRecovery> {
        let canon_opened =
            std::fs::canonicalize(opened_path).unwrap_or_else(|_| opened_path.to_path_buf());
        let pending = self.kernel.scan_recoveries(&self.recovery_dir).ok()?;
        pending.into_iter().find(|r| {
            let Some(ref rec_path) = r.original_path else {
                return false;
            };
            let canon_rec =
                std::fs::canonicalize(rec_path).unwrap_or_else(|_| rec_path.clone());
            canon_rec == canon_opened
        })
    }

    /// Restores the active tab's pending crash-recovery snapshot (`DRMJRN03` / `DRMRCV01`),
    /// replacing the buffer with the recovered unsaved content and clearing the consumed file.
    pub fn restore_active_recovery(&mut self) -> Result<BufferId, String> {
        let Some(tab_idx) = (self.active_tab < self.tabs.len()).then_some(self.active_tab) else {
            return Err("no active tab".to_owned());
        };
        let Some(rec) = self.tabs[tab_idx].pending_recovery.take() else {
            return Err("no pending crash recovery for active tab".to_owned());
        };
        match self.kernel.restore_recovery(&rec) {
            Ok(new_id) => {
                let old_id = self.tabs[tab_idx].buffer_id;
                self.pending_saves.remove(&old_id);
                let _ = self.kernel.close_buffer(old_id);
                let _ = self.kernel.clear_recovery_snapshot(&rec.snapshot_path);
                let tab = &mut self.tabs[tab_idx];
                tab.buffer_id = new_id;
                tab.view = EditorViewState::new();
                tab.close_confirm_armed = false;
                tab.recovery_snapshot_path = None;
                self.status_message = if rec.partial_recovery {
                    format!(
                        "WARNING: Partial recovery — journal was truncated/corrupted ({} tail bytes discarded); verify edits before saving (Ctrl+S)",
                        rec.discarded_tail_bytes
                    )
                } else {
                    "Recovered unsaved edits from crash journal (Ctrl+S to save)".to_owned()
                };
                self.schedule_recovery_flush(new_id);
                Ok(new_id)
            }
            Err(e) => {
                self.tabs[tab_idx].pending_recovery = Some(rec);
                self.status_message = format!("Recovery failed: {e}");
                Err(e.to_string())
            }
        }
    }

    /// Discards the active tab's pending crash-recovery snapshot and deletes the journal file.
    pub fn discard_active_recovery(&mut self) {
        if let Some(tab) = self.tabs.get_mut(self.active_tab)
            && let Some(rec) = tab.pending_recovery.take()
        {
            let _ = self.kernel.clear_recovery_snapshot(&rec.snapshot_path);
            self.status_message = "Discarded crash-recovery snapshot".to_owned();
        }
    }

    /// Returns `true` when durable journal flushes are still in flight.
    #[must_use]
    pub fn has_pending_journal_flushes(&self) -> bool {
        !self.pending_journal_flushes.is_empty()
    }

    /// Resolves `(LanguageId, LineState)` at the start of `start_line` for `buffer_id`,
    /// using the tab's 64-line checkpoint cache (`<= 64 MiB`) or bounded 64 KiB lookback
    /// (`> 64 MiB` disk-paged files).
    pub fn syntax_entry_state_for_viewport(
        &mut self,
        buffer_id: BufferId,
        start_line: usize,
    ) -> (syntax::LanguageId, syntax::LineState) {
        let Ok(info) = self.kernel.buffer_info(buffer_id) else {
            return (syntax::LanguageId::Plain, syntax::LineState::Normal);
        };
        let lang = syntax::LanguageId::from_path(info.path.as_deref());
        if lang == syntax::LanguageId::Plain {
            return (lang, syntax::LineState::Normal);
        }
        let is_file_backed = self.kernel.is_file_backed(buffer_id).unwrap_or(false);
        let state = if let Some(tab) = self.tabs.iter_mut().find(|t| t.buffer_id == buffer_id) {
            tab.syntax_cache.entry_state_for_line(
                &self.kernel,
                buffer_id,
                info.rev,
                lang,
                start_line,
                is_file_backed,
            )
        } else {
            let mut ephemeral = syntax::SyntaxStateCache::new();
            ephemeral.entry_state_for_line(
                &self.kernel,
                buffer_id,
                info.rev,
                lang,
                start_line,
                is_file_backed,
            )
        };
        (lang, state)
    }

    /// Atomically persists theme, layout dimensions, font size, and open workspace tabs
    /// to `path` (zero extra dependencies, safe sibling temp-file rename).
    pub fn save_session(&self, path: &Path) {
        let Some(parent) = path.parent() else {
            return;
        };
        if std::fs::create_dir_all(parent).is_err() {
            return;
        }
        let mut out = String::new();
        out.push_str(&format!(
            "theme={}\n",
            match self.theme.kind {
                ThemeKind::DarkModern => "dark",
                ThemeKind::LightModern => "light",
            }
        ));
        out.push_str(&format!("sidebar_visible={}\n", self.layout.sidebar_visible));
        out.push_str(&format!("sidebar_width={:.1}\n", self.layout.sidebar_width));
        out.push_str(&format!("panel_visible={}\n", self.layout.panel_visible));
        out.push_str(&format!(
            "panel_height_ratio={:.3}\n",
            self.layout.panel_height_ratio
        ));
        out.push_str(&format!(
            "editor_font_size={:.1}\n",
            self.layout.editor_font_size
        ));
        for tab in self.tabs.iter().take(12) {
            if let Ok(info) = self.kernel.buffer_info(tab.buffer_id)
                && let Some(p) = info.path
            {
                let s = p.to_string_lossy();
                if s.len() <= 512 && !s.bytes().any(|b| b < 0x20 || b == 0x7F) {
                    out.push_str(&format!("open_file={s}\n"));
                }
            }
        }
        // Privacy-capped recent files list: max 10 entries, max 512 bytes each, no control chars
        for recent in self.recent_files.iter().take(10) {
            let s = recent.to_string_lossy();
            if s.len() <= 512 && !s.bytes().any(|b| b < 0x20 || b == 0x7F) {
                out.push_str(&format!("recent_file={s}\n"));
            }
        }
        let tmp = parent.join(format!(".session.tmp-{}", std::process::id()));
        if std::fs::write(&tmp, out).is_ok() {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
            }
            let _ = std::fs::rename(&tmp, path);
        }
    }

    /// Clears the persisted recent files list (privacy control on Welcome view).
    pub fn clear_recent_files(&mut self) {
        self.recent_files.clear();
    }

    /// Restores theme, layout dimensions, font size, and (when `reopen_files` is true)
    /// previously open files that still exist on disk.
    pub fn restore_session(&mut self, path: &Path, reopen_files: bool) {
        let Ok(text) = std::fs::read_to_string(path) else {
            return;
        };
        let mut files_to_open: Vec<PathBuf> = Vec::new();
        for line in text.lines() {
            let Some((k, v)) = line.split_once('=') else {
                continue;
            };
            let v = v.trim();
            match k.trim() {
                "theme" => {
                    self.theme = if v == "light" {
                        DreamTheme::light_modern()
                    } else {
                        DreamTheme::dark_modern()
                    };
                }
                "sidebar_visible" => self.layout.sidebar_visible = v == "true",
                "sidebar_width" => {
                    if let Ok(w) = v.parse::<f32>() {
                        self.layout.sidebar_width = w.clamp(170.0, 520.0);
                    }
                }
                "panel_visible" => self.layout.panel_visible = v == "true",
                "panel_height_ratio" => {
                    if let Ok(r) = v.parse::<f32>() {
                        self.layout.panel_height_ratio = r.clamp(0.15, 0.70);
                    }
                }
                "editor_font_size" => {
                    if let Ok(sz) = v.parse::<f32>() {
                        self.layout.editor_font_size = sz.clamp(10.0, 28.0);
                    }
                }
                "open_file" if reopen_files => {
                    if v.len() <= 512 && !v.bytes().any(|b| b < 0x20 || b == 0x7F) {
                        let p = PathBuf::from(v);
                        if p.is_file() && files_to_open.len() < 12 {
                            files_to_open.push(p);
                        }
                    }
                }
                "recent_file"
                    if v.len() <= 512
                        && !v.bytes().any(|b| b < 0x20 || b == 0x7F)
                        && self.recent_files.len() < 10 =>
                {
                    let p = PathBuf::from(v);
                    if p.is_file() && !self.recent_files.contains(&p) {
                        self.recent_files.push(p);
                    }
                }
                _ => {}
            }
        }
        for file in files_to_open {
            self.open_file_async(file);
        }
    }

    fn verify_within_workspace(&self, candidate: &Path) -> Result<(), String> {
        let root = std::fs::canonicalize(&self.workspace_root)
            .unwrap_or_else(|_| self.workspace_root.clone());
        let check_dir = if candidate.exists() {
            std::fs::canonicalize(candidate).map_err(|e| e.to_string())?
        } else {
            let parent = candidate
                .parent()
                .ok_or_else(|| "path has no parent directory".to_owned())?;
            std::fs::canonicalize(parent).map_err(|e| e.to_string())?
        };
        if !check_dir.starts_with(&root) {
            return Err("operation must stay inside the open workspace".to_owned());
        }
        Ok(())
    }

    /// Creates a new empty file inside `parent_dir`, refreshes Explorer, and opens it.
    pub fn explorer_create_file(
        &mut self,
        parent_dir: &Path,
        name: &str,
    ) -> Result<PathBuf, String> {
        let name = validate_single_entry_name(name)?;
        let target = parent_dir.join(name);
        self.verify_within_workspace(&target)?;
        if target.exists() {
            return Err(format!("'{name}' already exists"));
        }
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&target)
            .map_err(|e| format!("create file failed: {e}"))?;
        self.expanded_dirs.insert(parent_dir.to_path_buf());
        self.request_dir_scan(parent_dir.to_path_buf());
        self.open_file_async(target.clone());
        self.status_message = format!("Created {name}");
        Ok(target)
    }

    /// Creates a new directory inside `parent_dir`, expands it, and refreshes Explorer.
    pub fn explorer_create_folder(
        &mut self,
        parent_dir: &Path,
        name: &str,
    ) -> Result<PathBuf, String> {
        let name = validate_single_entry_name(name)?;
        let target = parent_dir.join(name);
        self.verify_within_workspace(&target)?;
        if target.exists() {
            return Err(format!("'{name}' already exists"));
        }
        std::fs::create_dir(&target).map_err(|e| format!("create folder failed: {e}"))?;
        self.expanded_dirs.insert(parent_dir.to_path_buf());
        self.expanded_dirs.insert(target.clone());
        self.request_dir_scan(parent_dir.to_path_buf());
        self.request_dir_scan(target.clone());
        self.status_message = format!("Created folder {name}");
        Ok(target)
    }

    /// Renames `old_path` to `new_name` within its parent directory and refreshes Explorer.
    pub fn explorer_rename_path(
        &mut self,
        old_path: &Path,
        new_name: &str,
    ) -> Result<PathBuf, String> {
        let new_name = validate_single_entry_name(new_name)?;
        self.verify_within_workspace(old_path)?;
        let parent = old_path
            .parent()
            .ok_or_else(|| "cannot rename workspace root".to_owned())?;
        let new_path = parent.join(new_name);
        self.verify_within_workspace(&new_path)?;
        if new_path.exists() {
            return Err(format!("'{new_name}' already exists"));
        }
        std::fs::rename(old_path, &new_path).map_err(|e| format!("rename failed: {e}"))?;
        self.request_dir_scan(parent.to_path_buf());
        self.status_message = format!("Renamed to {new_name}");
        Ok(new_path)
    }

    /// Deletes a file or directory inside the workspace (refusing to delete workspace root).
    pub fn explorer_delete_path(&mut self, target: &Path) -> Result<(), String> {
        self.verify_within_workspace(target)?;
        let root = std::fs::canonicalize(&self.workspace_root)
            .unwrap_or_else(|_| self.workspace_root.clone());
        let canon = std::fs::canonicalize(target).unwrap_or_else(|_| target.to_path_buf());
        if canon == root {
            return Err("cannot delete workspace root".to_owned());
        }
        let parent = target.parent().map(Path::to_path_buf);
        if target.is_dir() {
            std::fs::remove_dir_all(target).map_err(|e| format!("delete folder failed: {e}"))?;
        } else {
            std::fs::remove_file(target).map_err(|e| format!("delete file failed: {e}"))?;
        }
        if let Some(p) = parent {
            self.request_dir_scan(p);
        }
        self.status_message = format!(
            "Deleted {}",
            target
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("item")
        );
        Ok(())
    }

    /// Drains all declarative [`WorkbenchEffect`]s queued for the GUI shell.
    pub fn take_effects(&mut self) -> Vec<WorkbenchEffect> {
        std::mem::take(&mut self.pending_effects)
    }

    /// Toggles between VS Code Dark Modern and Light Modern themes.
    pub fn toggle_theme(&mut self) {
        self.theme = match self.theme.kind {
            ThemeKind::DarkModern => DreamTheme::light_modern(),
            ThemeKind::LightModern => DreamTheme::dark_modern(),
        };
    }

    /// Returns the active [`EditorTab`], if any.
    #[must_use]
    pub fn active_tab(&self) -> Option<&EditorTab> {
        self.tabs.get(self.active_tab)
    }

    /// Returns a mutable reference to the active [`EditorTab`], if any.
    pub fn active_tab_mut(&mut self) -> Option<&mut EditorTab> {
        self.tabs.get_mut(self.active_tab)
    }

    /// Active buffer's [`BufferInfo`] (zero syscalls).
    #[must_use]
    pub fn active_buffer_info(&self) -> Option<BufferInfo> {
        let tab = self.active_tab()?;
        self.kernel.buffer_info(tab.buffer_id).ok()
    }

    /// Reads visible viewport lines synchronously from `dream-kernel` for the active tab.
    #[must_use]
    pub fn read_active_viewport(&self, start_line: usize, count: usize) -> Vec<LineText> {
        let Some(tab) = self.active_tab() else {
            return Vec::new();
        };
        self.kernel
            .read_lines(tab.buffer_id, None, start_line, count)
            .unwrap_or_default()
    }

    /// Opens a fresh untitled tab and focuses it.
    pub fn new_untitled_tab(&mut self) -> BufferId {
        let id = self
            .kernel
            .open_buffer(BufferSource::from_bytes("untitled", b""))
            .expect("empty scratch buffer must open");
        let doc_id = self.alloc_recovery_doc_id();
        self.tabs.push(EditorTab {
            buffer_id: id,
            view: EditorViewState::new(),
            close_confirm_armed: false,
            recovery_doc_id: doc_id,
            recovery_snapshot_path: None,
            pending_recovery: None,
            syntax_cache: syntax::SyntaxStateCache::new(),
        });
        self.active_tab = self.tabs.len() - 1;
        self.layout.focus = FocusTarget::Editor;
        self.quit_confirm_armed = false;
        id
    }

    fn record_recent_file(&mut self, path: PathBuf) {
        self.recent_files.retain(|p| p != &path);
        self.recent_files.insert(0, path);
        self.recent_files.truncate(10);
    }

    fn record_recent_folder(&mut self, path: PathBuf) {
        self.recent_folders.retain(|p| p != &path);
        self.recent_folders.insert(0, path);
        self.recent_folders.truncate(10);
    }

    /// Returns `true` if any currently open tab has unsaved changes.
    #[must_use]
    pub fn has_dirty_tabs(&self) -> bool {
        self.tabs.iter().any(|t| {
            self.kernel
                .buffer_info(t.buffer_id)
                .is_ok_and(|i| i.is_dirty)
        })
    }

    /// Dispatches off-thread atomic saves for every dirty open tab that has a path on disk.
    pub fn save_all_async(&mut self) {
        let dirty_ids: Vec<BufferId> = self
            .tabs
            .iter()
            .filter_map(|t| {
                let info = self.kernel.buffer_info(t.buffer_id).ok()?;
                (info.is_dirty && info.path.is_some()).then_some(t.buffer_id)
            })
            .collect();
        let mut count = 0usize;
        for id in dirty_ids {
            if let Ok(handle) = self.runtime.save_buffer_async(&mut self.kernel, id) {
                self.pending_saves.insert(id, handle);
                count += 1;
            }
        }
        if count > 0 {
            self.status_message = format!("Saving {count} file(s)...");
        }
    }

    /// Opens the Search sidebar focused on Workspace Search in Files (`Ctrl+Shift+F`).
    pub fn open_workspace_search(&mut self) {
        self.layout.active_activity = ActivityView::Search;
        self.layout.sidebar_visible = true;
        if self.layout.breakpoint == layout::Breakpoint::Compact {
            self.layout.overlay = OverlayKind::ExplorerDrawer;
        }
        self.layout.focus = FocusTarget::WorkspaceSearchInput;
    }

    /// Runs a fast, bounded case-insensitive text search across workspace files (skipping
    /// `.git`, `target`, `node_modules`, binary files, and files > 2 MiB; capped at 250 matches).
    pub fn run_workspace_search(&mut self) {
        let query = self.workspace_search_query.trim().to_owned();
        self.workspace_search_results.clear();
        if query.is_empty() {
            self.workspace_search_status = None;
            return;
        }
        let needle = query.to_ascii_lowercase();
        let root = self.workspace_root.clone();
        let mut stack = vec![root.clone()];
        let mut files_scanned = 0usize;
        let mut matches = Vec::new();
        const MAX_FILES: usize = 2_000;
        const MAX_MATCHES: usize = 250;
        const MAX_FILE_BYTES: u64 = 2 * 1024 * 1024;

        'walk: while let Some(dir) = stack.pop() {
            let Ok(rd) = std::fs::read_dir(&dir) else {
                continue;
            };
            let mut entries: Vec<_> = rd.flatten().collect();
            entries.sort_by_key(|e| e.file_name());
            for entry in entries {
                let path = entry.path();
                let name = entry.file_name();
                let name_s = name.to_string_lossy();
                if name_s == ".git" || name_s == "target" || name_s == "node_modules" {
                    continue;
                }
                let Ok(ft) = entry.file_type() else {
                    continue;
                };
                if ft.is_symlink() {
                    continue;
                }
                if ft.is_dir() {
                    stack.push(path);
                    continue;
                }
                if !ft.is_file() {
                    continue;
                }
                if files_scanned >= MAX_FILES {
                    break 'walk;
                }
                let Ok(meta) = entry.metadata() else {
                    continue;
                };
                if meta.len() == 0 || meta.len() > MAX_FILE_BYTES {
                    continue;
                }
                let Ok(bytes) = std::fs::read(&path) else {
                    continue;
                };
                // Skip binary files quickly (NUL byte in first 4 KiB)
                if bytes.iter().take(4096).any(|&b| b == 0) {
                    continue;
                }
                files_scanned += 1;
                let Ok(text) = std::str::from_utf8(&bytes) else {
                    continue;
                };
                let rel_path = path
                    .strip_prefix(&root)
                    .unwrap_or(&path)
                    .to_string_lossy()
                    .replace('\\', "/");
                for (line_idx, line) in text.lines().enumerate() {
                    if let Some(col_byte) = line.to_ascii_lowercase().find(&needle) {
                        let trimmed = line.trim();
                        let preview = if trimmed.len() > 110 {
                            let mut end = 110;
                            while !trimmed.is_char_boundary(end) && end > 0 {
                                end -= 1;
                            }
                            format!("{}…", &trimmed[..end])
                        } else {
                            trimmed.to_owned()
                        };
                        matches.push(WorkspaceSearchMatch {
                            path: path.clone(),
                            rel_path: rel_path.clone(),
                            line_1based: line_idx + 1,
                            col_byte,
                            preview,
                        });
                        if matches.len() >= MAX_MATCHES {
                            break 'walk;
                        }
                    }
                }
            }
        }

        let count = matches.len();
        self.workspace_search_results = matches;
        self.workspace_search_status = Some(if count >= MAX_MATCHES {
            format!("{count}+ matches across {files_scanned} files (capped)")
        } else if count == 0 {
            format!("0 matches across {files_scanned} files")
        } else {
            format!("{count} matches across {files_scanned} files")
        });
    }

    /// Opens `path` asynchronously (or switches to its existing tab) and jumps straight to
    /// `line_1based` once attached.
    pub fn open_file_at_line(&mut self, path: PathBuf, line_1based: usize) {
        if let Some(existing_idx) = self.tabs.iter().position(|t| {
            self.kernel
                .buffer_info(t.buffer_id)
                .ok()
                .and_then(|i| i.path)
                .as_deref()
                == Some(path.as_path())
        }) {
            self.active_tab = existing_idx;
            self.jump_to_line(line_1based, None);
            return;
        }
        self.pending_jump_on_open = Some((path.clone(), line_1based));
        self.open_file_async(path);
    }

    /// Closes all clean tabs except `keep_index` (dirty tabs are kept safe unless clicked individually).
    pub fn close_other_tabs(&mut self, keep_index: usize) {
        if keep_index >= self.tabs.len() {
            return;
        }
        let keep_id = self.tabs[keep_index].buffer_id;
        let mut kept = Vec::with_capacity(self.tabs.len());
        let mut skipped_dirty = 0usize;
        for tab in self.tabs.drain(..) {
            if tab.buffer_id == keep_id {
                kept.push(tab);
            } else {
                let dirty = self
                    .kernel
                    .buffer_info(tab.buffer_id)
                    .is_ok_and(|i| i.is_dirty);
                if dirty {
                    skipped_dirty += 1;
                    kept.push(tab);
                } else {
                    let _ = self.kernel.close_buffer(tab.buffer_id);
                }
            }
        }
        self.tabs = kept;
        self.active_tab = self
            .tabs
            .iter()
            .position(|t| t.buffer_id == keep_id)
            .unwrap_or(0);
        if skipped_dirty > 0 {
            self.status_message = format!("Kept {skipped_dirty} unsaved tab(s)");
        }
    }

    /// Closes all clean open tabs (dirty tabs are preserved to avoid data loss).
    pub fn close_all_tabs(&mut self) {
        let mut kept = Vec::new();
        let mut skipped_dirty = 0usize;
        for tab in self.tabs.drain(..) {
            let dirty = self
                .kernel
                .buffer_info(tab.buffer_id)
                .is_ok_and(|i| i.is_dirty);
            if dirty {
                skipped_dirty += 1;
                kept.push(tab);
            } else {
                let _ = self.kernel.close_buffer(tab.buffer_id);
            }
        }
        self.tabs = kept;
        self.active_tab = self.active_tab.min(self.tabs.len().saturating_sub(1));
        if skipped_dirty > 0 {
            self.status_message = format!("Kept {skipped_dirty} unsaved tab(s)");
        }
    }

    /// Reverts the active buffer back to its on-disk contents (`File > Revert File`).
    pub fn revert_active_buffer(&mut self) {
        let Some(id) = self.active_tab().map(|t| t.buffer_id) else {
            return;
        };
        match self.kernel.reload_buffer(id) {
            Ok(()) => {
                if let Some(tab) = self.active_tab_mut() {
                    tab.view.set_caret(0);
                    tab.view.clear_undo_groups();
                    tab.view.scroll_line = 0;
                    tab.close_confirm_armed = false;
                }
                self.status_message = "Reverted file from disk".to_owned();
            }
            Err(e) => {
                self.status_message = format!("Revert failed: {e}");
                self.pending_effects.push(WorkbenchEffect::ShowNotification {
                    message: self.status_message.clone(),
                    is_error: true,
                });
            }
        }
    }

    /// Dispatches an off-thread file open via `DreamRuntime::open_file_async`.
    /// If `path` is already open in a tab, switches directly to that tab without re-reading.
    pub fn open_file_async(&mut self, path: PathBuf) {
        self.record_recent_file(path.clone());
        if let Some(existing_idx) = self.tabs.iter().position(|t| {
            self.kernel
                .buffer_info(t.buffer_id)
                .ok()
                .and_then(|i| i.path)
                .as_deref()
                == Some(path.as_path())
        }) {
            self.active_tab = existing_idx;
            self.layout.dismiss_overlay();
            self.layout.focus = FocusTarget::Editor;
            return;
        }
        match self.runtime.open_file_async(path.clone()) {
            Ok(task) => {
                self.pending_opens.push(task);
                self.status_message = format!("Opening {}...", path.display());
            }
            Err(SdkError::QueueFull) => {
                self.status_message = "Busy — retry opening file".to_owned();
            }
            Err(e) => {
                self.status_message = format!("Open failed: {e}");
            }
        }
    }

    /// Dispatches an off-thread atomic save for the active tab on `DreamRuntime`'s reserved
    /// durable lane (works for both `<= 64 MiB` and `> 64 MiB` F5-enabled paged buffers).
    pub fn save_active_async(&mut self) {
        let Some(id) = self.active_tab().map(|t| t.buffer_id) else {
            return;
        };
        match self.runtime.save_buffer_async(&mut self.kernel, id) {
            Ok(handle) => {
                // Inserting replaces any earlier SaveHandle for `id` (the superseded queued
                // save resolves Cancelled cleanly and is dropped here without an error toast).
                self.pending_saves.insert(id, handle);
                self.status_message = "Saving...".to_owned();
            }
            Err(SdkError::Kernel(KernelError::NoPathAssigned)) => {
                self.pending_effects.push(WorkbenchEffect::SaveAsDialog(id));
            }
            Err(SdkError::Kernel(KernelError::NotEditableText)) => {
                self.status_message =
                    "Large file is read-only — press F5 to unlock editing".to_owned();
            }
            Err(SdkError::Kernel(KernelError::DiskConflict)) => {
                self.status_message =
                    "Conflict: file changed on disk — reload or keep edits".to_owned();
            }
            Err(e) => {
                self.status_message = format!("Save failed: {e}");
                self.pending_effects.push(WorkbenchEffect::ShowNotification {
                    message: self.status_message.clone(),
                    is_error: true,
                });
            }
        }
    }

    /// Unlocks editing on a `LargeFileReadOnly` (`>64 MiB`) active buffer (`F5` / button).
    pub fn allow_large_file_editing_active(&mut self) {
        let Some(id) = self.active_tab().map(|t| t.buffer_id) else {
            return;
        };
        if self.kernel.allow_large_file_editing(id).is_ok() {
            self.status_message =
                "Large-file editing enabled (256 MiB dirty cap, Ctrl+S saves atomically)"
                    .to_owned();
        }
    }

    /// Resolves a flagged `DiskConflict` on the active buffer.
    pub fn resolve_active_conflict(&mut self, resolution: ConflictResolution) {
        let Some(id) = self.active_tab().map(|t| t.buffer_id) else {
            return;
        };
        match self.kernel.resolve_conflict(id, resolution) {
            Ok(()) => {
                if resolution == ConflictResolution::ReloadFromDisk
                    && let Some(tab) = self.active_tab_mut()
                {
                    tab.view.set_caret(0);
                    tab.view.clear_undo_groups();
                    tab.view.scroll_line = 0;
                }
                self.status_message = match resolution {
                    ConflictResolution::ReloadFromDisk => "Reloaded from disk".to_owned(),
                    ConflictResolution::KeepInMemory => {
                        "Kept in-memory edits — press Ctrl+S to overwrite".to_owned()
                    }
                    _ => "Conflict resolved".to_owned(),
                };
            }
            Err(e) => {
                self.status_message = format!("Conflict resolution failed: {e}");
            }
        }
    }

    /// Requests closing tab at `index` (arms dirty-close confirmation on first press if dirty).
    pub fn request_close_tab(&mut self, index: usize) {
        let Some(tab) = self.tabs.get(index) else {
            return;
        };
        let is_dirty = self
            .kernel
            .buffer_info(tab.buffer_id)
            .map(|i| i.is_dirty)
            .unwrap_or(false);
        if is_dirty && !tab.close_confirm_armed {
            if let Some(t) = self.tabs.get_mut(index) {
                t.close_confirm_armed = true;
            }
            self.status_message = "Unsaved changes — press Ctrl+W again to close".to_owned();
            return;
        }
        let removed = self.tabs.remove(index);
        self.pending_saves.remove(&removed.buffer_id);
        if let Some(ref snap) = removed.recovery_snapshot_path {
            let _ = self.kernel.clear_recovery_snapshot(snap);
        }
        let _ = self.kernel.close_buffer(removed.buffer_id);
        if self.tabs.is_empty() {
            self.active_tab = 0;
        } else if index < self.active_tab {
            // Preserve the exact active tab when closing a tab to its left (no focus steal!)
            self.active_tab = self.active_tab.saturating_sub(1);
        } else if self.active_tab >= self.tabs.len() {
            self.active_tab = self.tabs.len() - 1;
        }
    }

    /// Cycles active editor tab by `delta` (`+1` next, `-1` previous).
    pub fn cycle_tab(&mut self, delta: isize) {
        if self.tabs.len() <= 1 {
            return;
        }
        let len = self.tabs.len() as isize;
        self.active_tab = (self.active_tab as isize + delta).rem_euclid(len) as usize;
        self.layout.focus = FocusTarget::Editor;
    }

    /// Requests quitting the application (arms dirty guard if any tab has unsaved changes).
    pub fn request_quit(&mut self) {
        let dirty_count = self
            .tabs
            .iter()
            .filter(|t| {
                self.kernel
                    .buffer_info(t.buffer_id)
                    .map(|i| i.is_dirty)
                    .unwrap_or(false)
            })
            .count();
        if dirty_count > 0 && !self.quit_confirm_armed {
            self.quit_confirm_armed = true;
            self.status_message = format!(
                "{dirty_count} unsaved buffer(s) — press Ctrl+Q again to quit without saving"
            );
            self.pending_effects
                .push(WorkbenchEffect::ConfirmQuit { dirty_count });
            return;
        }
        self.runtime.shutdown();
        self.pending_effects.push(WorkbenchEffect::QuitApp);
    }

    /// Records a dev frame-time measurement (`shape`, `layout`, `paint` in microseconds).
    pub fn record_frame_timing(&mut self, sample: FrameSample) {
        self.frame_histogram.record(sample);
    }

    #[must_use]
    pub fn frame_stats(&self) -> FrameStats {
        self.frame_histogram.stats()
    }

    // -----------------------------------------------------------------------
    // Sync Fast-Path Editing (Multi-Caret + Non-Mutating IME + Undo Grouping)
    // -----------------------------------------------------------------------

    /// Updates the non-mutating IME preedit overlay (ZERO `Kernel::apply_edit`, ZERO dirty).
    pub fn set_ime_preedit(&mut self, text: String, cursor_in_preedit: usize) {
        if let Some(tab) = self.active_tab_mut() {
            tab.view.set_preedit(text, cursor_in_preedit);
        }
    }

    /// Cancels IME preedit without touching the kernel buffer.
    pub fn cancel_ime_preedit(&mut self) {
        if let Some(tab) = self.active_tab_mut() {
            tab.view.clear_preedit();
        }
    }

    /// Commits IME text as a normal atomic edit (clearing the preedit overlay first).
    pub fn commit_ime_text(&mut self, text: &str) {
        self.cancel_ime_preedit();
        if !text.is_empty() {
            self.insert_text(text, false);
        }
    }

    /// Inserts `text` at every active caret (bottom-to-top so earlier offsets never shift),
    /// recording 1 atomic logical undo group across all carets.
    pub fn insert_text(&mut self, text: &str, coalesce_typing: bool) {
        let Some(tab_idx) = (self.active_tab < self.tabs.len()).then_some(self.active_tab) else {
            return;
        };
        let id = self.tabs[tab_idx].buffer_id;
        let len = self.kernel.buffer_info(id).map(|i| i.byte_len).unwrap_or(0);
        self.tabs[tab_idx].view.normalize_selections(len);
        self.tabs[tab_idx].view.clear_preedit();
        let sels = self.tabs[tab_idx].view.selections.clone();

        let bytes = text.as_bytes();
        let is_plain_char = coalesce_typing
            && text.chars().count() == 1
            && !text.chars().any(|c| c.is_whitespace());

        // Apply bottom-to-top so higher ranges don't invalidate lower byte offsets
        let mut applied = 0usize;
        let mut deltas: Vec<(usize, usize, usize)> = Vec::with_capacity(sels.len());
        for sel in sels.iter().rev() {
            let range = sel.start()..sel.end();
            match self.kernel.apply_edit(
                id,
                EditOp::ReplaceBytes {
                    range: range.clone(),
                    bytes: bytes.to_vec(),
                },
            ) {
                Ok(_) => {
                    applied += 1;
                    deltas.push((range.start, range.end, bytes.len()));
                }
                Err(e) => {
                    self.status_message = format!("Edit refused: {e}");
                    break;
                }
            }
        }
        if applied == 0 {
            return;
        }

        // Recompute new caret positions cleanly in ascending order
        deltas.reverse();
        let mut shift: isize = 0;
        let mut new_sels = Vec::with_capacity(deltas.len());
        for (start, end, ins_len) in deltas {
            let new_start = (start as isize + shift).max(0) as usize;
            let new_pos = new_start + ins_len;
            new_sels.push(Selection::caret(new_pos));
            shift += ins_len as isize - (end - start) as isize;
        }
        let tab = &mut self.tabs[tab_idx];
        tab.view.selections = new_sels;
        tab.view.desired_col_bytes = None;
        tab.close_confirm_armed = false;
        tab.view
            .record_edit_group(applied, UndoGroupKind::InsertText, is_plain_char, Instant::now());
        self.quit_confirm_armed = false;
        self.schedule_recovery_flush(id);
    }
    /// Backspace across all carets using `Kernel::prev_char_boundary` (strict UTF-8/CRLF step).
    pub fn backspace(&mut self) {
        self.delete_step(true);
    }

    /// Forward delete across all carets using `Kernel::next_char_boundary` (strict UTF-8/CRLF step).
    pub fn delete_forward(&mut self) {
        self.delete_step(false);
    }

    fn delete_step(&mut self, backward: bool) {
        let Some(tab_idx) = (self.active_tab < self.tabs.len()).then_some(self.active_tab) else {
            return;
        };
        let id = self.tabs[tab_idx].buffer_id;
        let len = self.kernel.buffer_info(id).map(|i| i.byte_len).unwrap_or(0);
        self.tabs[tab_idx].view.normalize_selections(len);
        self.tabs[tab_idx].view.clear_preedit();
        let sels = self.tabs[tab_idx].view.selections.clone();

        let mut ranges = Vec::with_capacity(sels.len());
        for sel in &sels {
            if !sel.is_empty() {
                ranges.push(sel.start()..sel.end());
            } else if backward {
                let prev = self
                    .kernel
                    .prev_char_boundary(id, sel.focus)
                    .unwrap_or(sel.focus);
                if prev < sel.focus {
                    let mut del_end = sel.focus;
                    // Smart pair-delete: Backspace between an empty pair `()`, `[]`, `{}`, `""`, `''`
                    if sels.len() == 1
                        && sel.focus < len
                        && let Ok(pair) = self.kernel.read_bytes(id, None, prev..(sel.focus + 1))
                        && matches!(
                            pair.as_slice(),
                            b"()" | b"[]" | b"{}" | b"\"\"" | b"''"
                        )
                    {
                        del_end = sel.focus + 1;
                    }
                    ranges.push(prev..del_end);
                }
            } else {
                let next = self
                    .kernel
                    .next_char_boundary(id, sel.focus)
                    .unwrap_or(sel.focus);
                if next > sel.focus {
                    ranges.push(sel.focus..next);
                }
            }
        }
        if ranges.is_empty() {
            return;
        }

        let mut applied = 0usize;
        let mut deleted_ranges = Vec::with_capacity(ranges.len());
        for r in ranges.iter().rev() {
            match self.kernel.apply_edit(
                id,
                EditOp::ReplaceBytes {
                    range: r.clone(),
                    bytes: Vec::new(),
                },
            ) {
                Ok(_) => {
                    applied += 1;
                    deleted_ranges.push(r.clone());
                }
                Err(e) => {
                    self.status_message = format!("Edit refused: {e}");
                    break;
                }
            }
        }
        if applied == 0 {
            return;
        }

        deleted_ranges.reverse();
        let mut shift: usize = 0;
        let mut new_sels = Vec::with_capacity(deleted_ranges.len());
        for r in deleted_ranges {
            let new_pos = r.start.saturating_sub(shift);
            new_sels.push(Selection::caret(new_pos));
            shift = shift.saturating_add(r.end - r.start);
        }
        let tab = &mut self.tabs[tab_idx];
        tab.view.selections = new_sels;
        tab.view.desired_col_bytes = None;
        tab.close_confirm_armed = false;
        tab.view.record_edit_group(
            applied,
            UndoGroupKind::DeleteText,
            sels.len() == 1 && sels[0].is_empty(),
            Instant::now(),
        );
        self.quit_confirm_armed = false;
        self.schedule_recovery_flush(id);
    }

    /// Inserts `text` with VS Code smart auto-closing pairs (`()`, `[]`, `{}`, `""`, `''`):
    /// - Wraps active selection when typing an opening delimiter with text selected.
    /// - Skips over an existing matching closing delimiter when typing `)`, `]`, `}`, `"`, `'`.
    /// - Suppresses auto-close inside strings and comments (reusing the syntax tokenizer!).
    pub fn insert_text_smart_pairs(&mut self, text: &str) {
        if !self.settings.auto_close_pairs {
            self.insert_text(text, true);
            return;
        }
        let Some(tab_idx) = (self.active_tab < self.tabs.len()).then_some(self.active_tab) else {
            return;
        };
        if text.len() != 1 || self.tabs[tab_idx].view.selections.len() != 1 {
            self.insert_text(text, false);
            return;
        }
        let b = text.as_bytes()[0];
        let id = self.tabs[tab_idx].buffer_id;
        let sel = self.tabs[tab_idx].view.selections[0];
        let len = self.kernel.buffer_info(id).map(|i| i.byte_len).unwrap_or(0);

        let closing_for = |open: u8| -> Option<u8> {
            match open {
                b'(' => Some(b')'),
                b'[' => Some(b']'),
                b'{' => Some(b'}'),
                b'"' => Some(b'"'),
                b'\'' => Some(b'\''),
                _ => None,
            }
        };

        // 1. Wrap selection when typing an opening delimiter with non-empty selection
        if !sel.is_empty()
            && let Some(close_b) = closing_for(b)
            && let Ok(selected) = self.kernel.read_bytes(id, None, sel.start()..sel.end())
        {
            let mut wrapped = Vec::with_capacity(selected.len() + 2);
            wrapped.push(b);
            wrapped.extend_from_slice(&selected);
            wrapped.push(close_b);
            if self
                .kernel
                .apply_edit(
                    id,
                    EditOp::ReplaceBytes {
                        range: sel.start()..sel.end(),
                        bytes: wrapped,
                    },
                )
                .is_ok()
            {
                let tab = &mut self.tabs[tab_idx];
                tab.view.selections = vec![Selection {
                    anchor: sel.start() + 1,
                    focus: sel.end() + 1,
                }];
                tab.view.record_edit_group(1, UndoGroupKind::Other, false, Instant::now());
                self.schedule_recovery_flush(id);
                return;
            }
        }

        // 2. Type-over: if typing a closing delimiter that already sits immediately after caret
        if sel.is_empty()
            && matches!(b, b')' | b']' | b'}' | b'"' | b'\'')
            && sel.focus < len
            && let Ok(next_b) = self.kernel.read_bytes(id, None, sel.focus..(sel.focus + 1))
            && next_b.first().copied() == Some(b)
        {
            self.tabs[tab_idx].view.set_caret(sel.focus + 1);
            return;
        }

        // 3. Auto-close when caret is empty and NOT inside a string/comment (and next char is ws/delim/EOL)
        if sel.is_empty()
            && let Some(close_b) = closing_for(b)
        {
            let next_ok = if sel.focus >= len {
                true
            } else {
                self.kernel
                    .read_bytes(id, None, sel.focus..(sel.focus + 1))
                    .ok()
                    .and_then(|v| v.first().copied())
                    .is_none_or(|nb| {
                        matches!(
                            nb,
                            b' ' | b'\t' | b'\r' | b'\n' | b')' | b']' | b'}' | b',' | b';' | b':'
                        )
                    })
            };
            let in_str_or_comment = if let Ok(pos) =
                self.kernel
                    .byte_to_pos(id, sel.focus, PositionEncoding::Utf8Bytes)
            {
                let line_idx = pos.line as usize;
                let (lang, entry_state) = self.syntax_entry_state_for_viewport(id, line_idx);
                if let Ok(lines) = self.kernel.read_lines(id, None, line_idx, 1)
                    && let Some(LineText::Utf8(line_s)) = lines.first()
                {
                    syntax::is_offset_in_string_or_comment(
                        lang,
                        line_s.as_str(),
                        entry_state,
                        pos.col as usize,
                    )
                } else {
                    false
                }
            } else {
                false
            };
            // Don't auto-close `'` in Rust (lifetimes `'a`) unless surrounded by whitespace/parens
            let skip_rust_quote = b == b'\''
                && self
                    .active_buffer_info()
                    .and_then(|i| i.path)
                    .is_some_and(|p| syntax::LanguageId::from_path(Some(&p)) == syntax::LanguageId::Rust);

            if next_ok && !in_str_or_comment && !skip_rust_quote {
                let pair = [b, close_b];
                if self
                    .kernel
                    .apply_edit(
                        id,
                        EditOp::ReplaceBytes {
                            range: sel.focus..sel.focus,
                            bytes: pair.to_vec(),
                        },
                    )
                    .is_ok()
                {
                    let tab = &mut self.tabs[tab_idx];
                    tab.view.set_caret(sel.focus + 1);
                    tab.view.record_edit_group(1, UndoGroupKind::Other, false, Instant::now());
                    self.schedule_recovery_flush(id);
                    return;
                }
            }
        }

        self.insert_text(text, false);
    }

    /// Inserts a newline (`Enter`) preserving the current line's leading whitespace and adding
    /// one indent level when the line before the caret ends with `{`, `:`, `(`, or `[`.
    pub fn insert_newline_auto_indent(&mut self) {
        let Some(tab_idx) = (self.active_tab < self.tabs.len()).then_some(self.active_tab) else {
            return;
        };
        if self.tabs[tab_idx].view.selections.len() != 1 {
            self.insert_text("\n", false);
            return;
        }
        let id = self.tabs[tab_idx].buffer_id;
        let caret = self.tabs[tab_idx].view.primary().start();
        let Ok(pos) = self.kernel.byte_to_pos(id, caret, PositionEncoding::Utf8Bytes) else {
            self.insert_text("\n", false);
            return;
        };
        let line_idx = pos.line as usize;
        let Ok(lines) = self.kernel.read_lines(id, None, line_idx, 1) else {
            self.insert_text("\n", false);
            return;
        };
        let Some(LineText::Utf8(line_s)) = lines.first() else {
            self.insert_text("\n", false);
            return;
        };
        let col = (pos.col as usize).min(line_s.len());
        let before = &line_s[..col];
        let indent: String = before
            .chars()
            .take_while(|c| *c == ' ' || *c == '\t')
            .collect();
        let trimmed_before = before.trim_end();
        let extra = if trimmed_before.ends_with(['{', ':', '(', '[']) {
            if indent.starts_with('\t') { "\t" } else { "    " }
        } else {
            ""
        };
        let mut insert = String::with_capacity(1 + indent.len() + extra.len());
        insert.push('\n');
        insert.push_str(&indent);
        insert.push_str(extra);
        self.insert_text(&insert, false);
    }

    /// Returns the `(start_line, end_line_inclusive, byte_start, byte_end)` covering the primary selection.
    fn selected_line_span(&self, id: BufferId, sel: Selection) -> Option<(usize, usize, usize, usize)> {
        let info = self.kernel.buffer_info(id).ok()?;
        let start_pos = self
            .kernel
            .byte_to_pos(id, sel.start(), PositionEncoding::Utf8Bytes)
            .ok()?;
        let end_byte = if !sel.is_empty() && sel.end() > sel.start() {
            sel.end().saturating_sub(1)
        } else {
            sel.end()
        };
        let end_pos = self
            .kernel
            .byte_to_pos(id, end_byte, PositionEncoding::Utf8Bytes)
            .ok()?;
        let start_line = start_pos.line as usize;
        let end_line = end_pos.line as usize;
        let byte_start = self
            .kernel
            .pos_to_byte(
                id,
                TextPosition {
                    line: start_line as u32,
                    col: 0,
                },
                PositionEncoding::Utf8Bytes,
            )
            .ok()?;
        let byte_end = if end_line + 1 < info.line_count {
            self.kernel
                .pos_to_byte(
                    id,
                    TextPosition {
                        line: (end_line + 1) as u32,
                        col: 0,
                    },
                    PositionEncoding::Utf8Bytes,
                )
                .unwrap_or(info.byte_len)
        } else {
            info.byte_len
        };
        Some((start_line, end_line, byte_start, byte_end))
    }

    /// VS Code `Ctrl+/` / `Cmd+/`: toggles language-aware line comments on the active line or
    /// multi-line selection in a single atomic undo step.
    pub fn toggle_line_comment(&mut self) {
        let Some(tab_idx) = (self.active_tab < self.tabs.len()).then_some(self.active_tab) else {
            return;
        };
        let id = self.tabs[tab_idx].buffer_id;
        let lang = self
            .active_buffer_info()
            .and_then(|i| i.path)
            .map(|p| syntax::LanguageId::from_path(Some(&p)))
            .unwrap_or(syntax::LanguageId::Rust);
        let prefix = lang.line_comment_prefix().unwrap_or("//");
        let block_suffix: Option<&str> = match prefix {
            "<!--" => Some("-->"),
            "/*" => Some("*/"),
            _ => None,
        };
        let sel = self.tabs[tab_idx].view.primary();
        let Some((_, _, byte_start, byte_end)) = self.selected_line_span(id, sel) else {
            return;
        };
        let Ok(raw) = self.kernel.read_bytes(id, None, byte_start..byte_end) else {
            return;
        };
        let Ok(text) = String::from_utf8(raw) else {
            return;
        };
        let has_trailing_nl = text.ends_with('\n');
        let raw_lines: Vec<&str> = text.split('\n').collect();
        let effective_len = if has_trailing_nl {
            raw_lines.len().saturating_sub(1)
        } else {
            raw_lines.len()
        };
        let target_lines = &raw_lines[..effective_len];
        let all_commented = target_lines
            .iter()
            .filter(|l| !l.trim().is_empty())
            .all(|l| {
                let t = l.trim();
                if let Some(suf) = block_suffix {
                    t.starts_with(prefix) && t.ends_with(suf)
                } else {
                    t.starts_with(prefix)
                }
            });

        let mut out = String::with_capacity(text.len() + effective_len * 8);
        for (i, line) in target_lines.iter().enumerate() {
            let (clean, cr) = if let Some(s) = line.strip_suffix('\r') {
                (s, "\r")
            } else {
                (*line, "")
            };
            if clean.trim().is_empty() {
                out.push_str(clean);
            } else if all_commented {
                let ws_len = clean.len() - clean.trim_start().len();
                let ws = &clean[..ws_len];
                let rest = clean[ws_len..].trim_end();
                let mut body = rest.strip_prefix(prefix).unwrap_or(rest);
                if let Some(b) = body.strip_prefix(' ') {
                    body = b;
                }
                if let Some(suf) = block_suffix {
                    body = body.strip_suffix(suf).unwrap_or(body);
                    if let Some(b) = body.strip_suffix(' ') {
                        body = b;
                    }
                }
                out.push_str(ws);
                out.push_str(body);
            } else {
                let ws_len = clean.len() - clean.trim_start().len();
                let ws = &clean[..ws_len];
                let body = &clean[ws_len..];
                out.push_str(ws);
                out.push_str(prefix);
                out.push(' ');
                out.push_str(body);
                if let Some(suf) = block_suffix {
                    out.push(' ');
                    out.push_str(suf);
                }
            }
            out.push_str(cr);
            if i + 1 < effective_len || has_trailing_nl {
                out.push('\n');
            }
        }
        let new_len = out.len();
        if self
            .kernel
            .apply_edit(
                id,
                EditOp::ReplaceBytes {
                    range: byte_start..byte_end,
                    bytes: out.into_bytes(),
                },
            )
            .is_ok()
        {
            let tab = &mut self.tabs[tab_idx];
            if sel.is_empty() {
                tab.view.set_caret(byte_start);
            } else {
                tab.view.selections = vec![Selection {
                    anchor: byte_start,
                    focus: byte_start + new_len,
                }];
            }
            tab.view.record_edit_group(1, UndoGroupKind::Other, false, Instant::now());
            self.schedule_recovery_flush(id);
        }
    }

    /// Indents the active line or all lines in the active selection by 4 spaces (atomic undo).
    pub fn indent_selection(&mut self) {
        let Some(tab_idx) = (self.active_tab < self.tabs.len()).then_some(self.active_tab) else {
            return;
        };
        let sel = self.tabs[tab_idx].view.primary();
        if sel.is_empty() {
            self.insert_text("    ", false);
            return;
        }
        let id = self.tabs[tab_idx].buffer_id;
        let Some((_, _, byte_start, byte_end)) = self.selected_line_span(id, sel) else {
            return;
        };
        let Ok(raw) = self.kernel.read_bytes(id, None, byte_start..byte_end) else {
            return;
        };
        let Ok(text) = String::from_utf8(raw) else {
            return;
        };
        let has_trailing_nl = text.ends_with('\n');
        let raw_lines: Vec<&str> = text.split('\n').collect();
        let effective_len = if has_trailing_nl {
            raw_lines.len().saturating_sub(1)
        } else {
            raw_lines.len()
        };
        let mut out = String::with_capacity(text.len() + effective_len * 4);
        for (i, line) in raw_lines[..effective_len].iter().enumerate() {
            if !line.trim().is_empty() {
                out.push_str("    ");
            }
            out.push_str(line);
            if i + 1 < effective_len || has_trailing_nl {
                out.push('\n');
            }
        }
        let new_len = out.len();
        if self
            .kernel
            .apply_edit(
                id,
                EditOp::ReplaceBytes {
                    range: byte_start..byte_end,
                    bytes: out.into_bytes(),
                },
            )
            .is_ok()
        {
            let tab = &mut self.tabs[tab_idx];
            tab.view.selections = vec![Selection {
                anchor: byte_start,
                focus: byte_start + new_len,
            }];
            tab.view.record_edit_group(1, UndoGroupKind::Other, false, Instant::now());
            self.schedule_recovery_flush(id);
        }
    }

    /// Outdents (`Shift+Tab`) the active line or all lines in the active selection by up to 4 spaces or 1 tab.
    pub fn outdent_selection(&mut self) {
        let Some(tab_idx) = (self.active_tab < self.tabs.len()).then_some(self.active_tab) else {
            return;
        };
        let id = self.tabs[tab_idx].buffer_id;
        let sel = self.tabs[tab_idx].view.primary();
        let Some((_, _, byte_start, byte_end)) = self.selected_line_span(id, sel) else {
            return;
        };
        let Ok(raw) = self.kernel.read_bytes(id, None, byte_start..byte_end) else {
            return;
        };
        let Ok(text) = String::from_utf8(raw) else {
            return;
        };
        let has_trailing_nl = text.ends_with('\n');
        let raw_lines: Vec<&str> = text.split('\n').collect();
        let effective_len = if has_trailing_nl {
            raw_lines.len().saturating_sub(1)
        } else {
            raw_lines.len()
        };
        let mut out = String::with_capacity(text.len());
        let mut removed_any = false;
        for (i, line) in raw_lines[..effective_len].iter().enumerate() {
            let trimmed = if let Some(rest) = line.strip_prefix('\t') {
                removed_any = true;
                rest
            } else {
                let spaces = line.bytes().take(4).take_while(|b| *b == b' ').count();
                if spaces > 0 {
                    removed_any = true;
                }
                &line[spaces..]
            };
            out.push_str(trimmed);
            if i + 1 < effective_len || has_trailing_nl {
                out.push('\n');
            }
        }
        if !removed_any {
            return;
        }
        let new_len = out.len();
        if self
            .kernel
            .apply_edit(
                id,
                EditOp::ReplaceBytes {
                    range: byte_start..byte_end,
                    bytes: out.into_bytes(),
                },
            )
            .is_ok()
        {
            let tab = &mut self.tabs[tab_idx];
            if sel.is_empty() {
                tab.view.set_caret(byte_start);
            } else {
                tab.view.selections = vec![Selection {
                    anchor: byte_start,
                    focus: byte_start + new_len,
                }];
            }
            tab.view.record_edit_group(1, UndoGroupKind::Other, false, Instant::now());
            self.schedule_recovery_flush(id);
        }
    }

    /// Transforms the active selection (or current line if no selection) to uppercase or lowercase.
    pub fn transform_selection_case(&mut self, upper: bool) {
        let Some(tab_idx) = (self.active_tab < self.tabs.len()).then_some(self.active_tab) else {
            return;
        };
        let id = self.tabs[tab_idx].buffer_id;
        let sel = self.tabs[tab_idx].view.primary();
        let range = if !sel.is_empty() {
            sel.start()..sel.end()
        } else if let Some((_, _, s, e)) = self.selected_line_span(id, sel) {
            s..e
        } else {
            return;
        };
        let Ok(raw) = self.kernel.read_bytes(id, None, range.clone()) else {
            return;
        };
        let Ok(text) = String::from_utf8(raw) else {
            return;
        };
        let transformed = if upper {
            text.to_uppercase()
        } else {
            text.to_lowercase()
        };
        let new_len = transformed.len();
        if self
            .kernel
            .apply_edit(
                id,
                EditOp::ReplaceBytes {
                    range: range.clone(),
                    bytes: transformed.into_bytes(),
                },
            )
            .is_ok()
        {
            let tab = &mut self.tabs[tab_idx];
            tab.view.selections = vec![Selection {
                anchor: range.start,
                focus: range.start + new_len,
            }];
            tab.view.record_edit_group(1, UndoGroupKind::Other, false, Instant::now());
            self.schedule_recovery_flush(id);
        }
    }

    /// Sorts selected lines (or entire buffer if no selection and <= 2 MiB) ascending or descending.
    pub fn sort_lines(&mut self, ascending: bool) {
        let Some(tab_idx) = (self.active_tab < self.tabs.len()).then_some(self.active_tab) else {
            return;
        };
        let id = self.tabs[tab_idx].buffer_id;
        let Ok(info) = self.kernel.buffer_info(id) else {
            return;
        };
        let sel = self.tabs[tab_idx].view.primary();
        let (byte_start, byte_end) = if !sel.is_empty() {
            let Some((_, _, s, e)) = self.selected_line_span(id, sel) else {
                return;
            };
            (s, e)
        } else if info.byte_len <= 2 * 1024 * 1024 {
            (0, info.byte_len)
        } else {
            self.status_message = "Select lines to sort on >2 MiB files".to_owned();
            return;
        };
        let Ok(raw) = self.kernel.read_bytes(id, None, byte_start..byte_end) else {
            return;
        };
        let Ok(text) = String::from_utf8(raw) else {
            return;
        };
        let has_trailing_nl = text.ends_with('\n');
        let mut lines: Vec<&str> = text.split('\n').collect();
        if has_trailing_nl {
            lines.pop();
        }
        lines.sort_by(|a, b| {
            let ord = a.to_lowercase().cmp(&b.to_lowercase()).then_with(|| a.cmp(b));
            if ascending { ord } else { ord.reverse() }
        });
        let mut out = lines.join("\n");
        if has_trailing_nl {
            out.push('\n');
        }
        let new_len = out.len();
        if self
            .kernel
            .apply_edit(
                id,
                EditOp::ReplaceBytes {
                    range: byte_start..byte_end,
                    bytes: out.into_bytes(),
                },
            )
            .is_ok()
        {
            let tab = &mut self.tabs[tab_idx];
            tab.view.selections = vec![Selection {
                anchor: byte_start,
                focus: byte_start + new_len,
            }];
            tab.view.record_edit_group(1, UndoGroupKind::Other, false, Instant::now());
            self.schedule_recovery_flush(id);
            self.status_message = if ascending {
                "Sorted lines ascending".to_owned()
            } else {
                "Sorted lines descending".to_owned()
            };
        }
    }

    /// Trims trailing spaces/tabs from every line in the active buffer (<= 4 MiB).
    pub fn trim_trailing_whitespace(&mut self) {
        let Some(tab_idx) = (self.active_tab < self.tabs.len()).then_some(self.active_tab) else {
            return;
        };
        let id = self.tabs[tab_idx].buffer_id;
        let Ok(info) = self.kernel.buffer_info(id) else {
            return;
        };
        if info.byte_len > 4 * 1024 * 1024 {
            self.status_message = "Trim trailing whitespace skipped on >4 MiB file".to_owned();
            return;
        }
        let Ok(raw) = self.kernel.read_bytes(id, None, 0..info.byte_len) else {
            return;
        };
        let Ok(text) = String::from_utf8(raw) else {
            return;
        };
        let has_trailing_nl = text.ends_with('\n');
        let raw_lines: Vec<&str> = text.split('\n').collect();
        let effective_len = if has_trailing_nl {
            raw_lines.len().saturating_sub(1)
        } else {
            raw_lines.len()
        };
        let mut out = String::with_capacity(text.len());
        for (i, line) in raw_lines[..effective_len].iter().enumerate() {
            let (clean, cr) = if let Some(s) = line.strip_suffix('\r') {
                (s, "\r")
            } else {
                (*line, "")
            };
            out.push_str(clean.trim_end_matches([' ', '\t']));
            out.push_str(cr);
            if i + 1 < effective_len || has_trailing_nl {
                out.push('\n');
            }
        }
        if out == text {
            self.status_message = "No trailing whitespace found".to_owned();
            return;
        }
        let new_len = out.len();
        if self
            .kernel
            .apply_edit(
                id,
                EditOp::ReplaceBytes {
                    range: 0..info.byte_len,
                    bytes: out.into_bytes(),
                },
            )
            .is_ok()
        {
            let tab = &mut self.tabs[tab_idx];
            tab.view.normalize_selections(new_len);
            tab.view.record_edit_group(1, UndoGroupKind::Other, false, Instant::now());
            self.schedule_recovery_flush(id);
            self.status_message = "Trimmed trailing whitespace".to_owned();
        }
    }

    /// Joins the active line with the following line (or joins all selected lines) with a single space.
    pub fn join_lines(&mut self) {
        let Some(tab_idx) = (self.active_tab < self.tabs.len()).then_some(self.active_tab) else {
            return;
        };
        let id = self.tabs[tab_idx].buffer_id;
        let Ok(info) = self.kernel.buffer_info(id) else {
            return;
        };
        let sel = self.tabs[tab_idx].view.primary();
        let Some((start_line, mut end_line, byte_start, _)) = self.selected_line_span(id, sel)
        else {
            return;
        };
        if start_line == end_line && end_line + 1 < info.line_count {
            end_line += 1;
        }
        let byte_end = if end_line + 1 < info.line_count {
            self.kernel
                .pos_to_byte(
                    id,
                    TextPosition {
                        line: (end_line + 1) as u32,
                        col: 0,
                    },
                    PositionEncoding::Utf8Bytes,
                )
                .unwrap_or(info.byte_len)
        } else {
            info.byte_len
        };
        let Ok(raw) = self.kernel.read_bytes(id, None, byte_start..byte_end) else {
            return;
        };
        let Ok(text) = String::from_utf8(raw) else {
            return;
        };
        let has_trailing_nl = text.ends_with('\n');
        let raw_lines: Vec<&str> = text.split('\n').collect();
        let effective_len = if has_trailing_nl {
            raw_lines.len().saturating_sub(1)
        } else {
            raw_lines.len()
        };
        let mut joined = String::with_capacity(text.len());
        for (i, line) in raw_lines[..effective_len].iter().enumerate() {
            let clean = line.trim_end_matches('\r');
            if i == 0 {
                joined.push_str(clean.trim_end());
            } else {
                let t = clean.trim();
                if !t.is_empty() {
                    if !joined.is_empty() {
                        joined.push(' ');
                    }
                    joined.push_str(t);
                }
            }
        }
        if has_trailing_nl {
            joined.push('\n');
        }
        let new_caret = byte_start + joined.trim_end_matches('\n').len();
        if self
            .kernel
            .apply_edit(
                id,
                EditOp::ReplaceBytes {
                    range: byte_start..byte_end,
                    bytes: joined.into_bytes(),
                },
            )
            .is_ok()
        {
            let tab = &mut self.tabs[tab_idx];
            tab.view.set_caret(new_caret);
            tab.view.record_edit_group(1, UndoGroupKind::Other, false, Instant::now());
            self.schedule_recovery_flush(id);
        }
    }

    /// Collapses all expanded folders in the Explorer sidebar (keeping workspace root open).
    pub fn collapse_all_explorer_folders(&mut self) {
        self.expanded_dirs.clear();
        self.expanded_dirs.insert(self.workspace_root.clone());
        self.rebuild_explorer_rows();
    }

    /// Moves all carets horizontally via `prev_char_boundary` / `next_char_boundary`.
    pub fn move_horizontal(&mut self, right: bool, extend_selection: bool) {
        let Some(tab_idx) = (self.active_tab < self.tabs.len()).then_some(self.active_tab) else {
            return;
        };
        let id = self.tabs[tab_idx].buffer_id;
        let len = self.kernel.buffer_info(id).map(|i| i.byte_len).unwrap_or(0);
        let tab = &mut self.tabs[tab_idx];
        tab.view.clear_preedit();
        tab.view.break_undo_group();
        tab.view.desired_col_bytes = None;

        for sel in &mut tab.view.selections {
            if !extend_selection && !sel.is_empty() {
                let target = if right { sel.end() } else { sel.start() };
                *sel = Selection::caret(target);
                continue;
            }
            let next_focus = if right {
                self.kernel
                    .next_char_boundary(id, sel.focus)
                    .unwrap_or(sel.focus)
            } else {
                self.kernel
                    .prev_char_boundary(id, sel.focus)
                    .unwrap_or(sel.focus)
            };
            sel.focus = next_focus;
            if !extend_selection {
                sel.anchor = next_focus;
            }
        }
        tab.view.normalize_selections(len);
    }

    /// Moves primary caret vertically by `delta_lines` (preserving `desired_col_bytes`).
    pub fn move_vertical(&mut self, delta_lines: isize, extend_selection: bool) {
        let Some(tab_idx) = (self.active_tab < self.tabs.len()).then_some(self.active_tab) else {
            return;
        };
        let id = self.tabs[tab_idx].buffer_id;
        let primary = self.tabs[tab_idx].view.primary();
        let Ok(pos) = self
            .kernel
            .byte_to_pos(id, primary.focus, PositionEncoding::Utf8Bytes)
        else {
            return;
        };
        let desired_col = self.tabs[tab_idx]
            .view
            .desired_col_bytes
            .unwrap_or(pos.col as usize);
        let target_line = if delta_lines < 0 {
            (pos.line as usize).saturating_sub(delta_lines.unsigned_abs())
        } else {
            (pos.line as usize).saturating_add(delta_lines as usize)
        };
        let Ok(target_byte) = self.kernel.pos_to_byte(
            id,
            TextPosition {
                line: target_line as u32,
                col: desired_col as u32,
            },
            PositionEncoding::Utf8Bytes,
        ) else {
            return;
        };
        let tab = &mut self.tabs[tab_idx];
        tab.view.clear_preedit();
        tab.view.break_undo_group();
        tab.view.desired_col_bytes = Some(desired_col);
        let new_sel = if extend_selection {
            Selection {
                anchor: primary.anchor,
                focus: target_byte,
            }
        } else {
            Selection::caret(target_byte)
        };
        tab.view.selections = vec![new_sel];
    }

    /// Undoes one logical undo group (all carets + coalesced typing burst together).
    pub fn undo(&mut self) {
        let Some(tab_idx) = (self.active_tab < self.tabs.len()).then_some(self.active_tab) else {
            return;
        };
        let id = self.tabs[tab_idx].buffer_id;
        self.tabs[tab_idx].view.clear_preedit();
        let count = self.tabs[tab_idx].view.pop_undo_group();
        let mut last_focus = None;
        for _ in 0..count {
            match self.kernel.undo(id) {
                Ok(Some(caret)) => last_focus = Some(caret.focus),
                _ => break,
            }
        }
        if let Some(focus) = last_focus {
            let len = self.kernel.buffer_info(id).map(|i| i.byte_len).unwrap_or(0);
            self.tabs[tab_idx].view.set_caret(focus.min(len));
            self.schedule_recovery_flush(id);
        }
    }

    /// Redoes one logical undo group.
    pub fn redo(&mut self) {
        let Some(tab_idx) = (self.active_tab < self.tabs.len()).then_some(self.active_tab) else {
            return;
        };
        let id = self.tabs[tab_idx].buffer_id;
        self.tabs[tab_idx].view.clear_preedit();
        let count = self.tabs[tab_idx].view.pop_redo_group();
        let mut last_focus = None;
        for _ in 0..count {
            match self.kernel.redo(id) {
                Ok(Some(caret)) => last_focus = Some(caret.focus),
                _ => break,
            }
        }
        if let Some(focus) = last_focus {
            let len = self.kernel.buffer_info(id).map(|i| i.byte_len).unwrap_or(0);
            self.tabs[tab_idx].view.set_caret(focus.min(len));
            self.schedule_recovery_flush(id);
        }
    }

    /// Emits a [`WorkbenchEffect::CopyToClipboard`] for the active selection(s).
    pub fn copy_selection(&mut self) {
        let Some(tab) = self.active_tab() else {
            return;
        };
        let id = tab.buffer_id;
        let mut parts = Vec::new();
        for sel in &tab.view.selections {
            if !sel.is_empty()
                && let Ok(bytes) = self.kernel.read_bytes(id, None, sel.start()..sel.end())
            {
                parts.push(String::from_utf8_lossy(&bytes).into_owned());
            }
        }
        if !parts.is_empty() {
            self.pending_effects
                .push(WorkbenchEffect::CopyToClipboard(parts.join("\n")));
        }
    }

    // -----------------------------------------------------------------------
    // Explorer, Find Bar, Command Palette, & Status Bar
    // -----------------------------------------------------------------------

    /// Requests an off-thread directory scan for `dir` (coalesced by `DreamRuntime`).
    pub fn request_dir_scan(&mut self, dir: PathBuf) {
        if let Ok(task) = self.runtime.list_directory_async(dir.clone()) {
            self.pending_dir_scans.push((dir, task));
        }
    }

    /// Toggles expand/collapse on an Explorer directory row.
    pub fn toggle_explorer_dir(&mut self, dir: PathBuf) {
        if self.expanded_dirs.contains(&dir) {
            self.expanded_dirs.remove(&dir);
            self.rebuild_explorer_rows();
        } else {
            self.expanded_dirs.insert(dir.clone());
            if !self.dir_cache.contains_key(&dir) {
                self.request_dir_scan(dir);
            } else {
                self.rebuild_explorer_rows();
            }
        }
    }

    fn rebuild_explorer_rows(&mut self) {
        let mut out = Vec::new();
        let root = self.workspace_root.clone();
        self.collect_explorer_rows(&root, 0, &mut out);
        self.explorer_rows = out;
    }

    fn collect_explorer_rows(&self, dir: &Path, depth: usize, out: &mut Vec<ExplorerRow>) {
        if depth > 16 {
            return;
        }
        let Some(entries) = self.dir_cache.get(dir) else {
            return;
        };
        for entry in entries {
            let expanded =
                entry.kind == FsEntryKind::Directory && self.expanded_dirs.contains(&entry.path);
            out.push(ExplorerRow {
                entry: entry.clone(),
                depth,
                expanded,
            });
            if expanded {
                self.collect_explorer_rows(&entry.path, depth + 1, out);
            }
        }
    }

    /// Triggers an auto-superseding off-thread search (`search_buffer_async`, works on 1 GiB+).
    pub fn start_find_async(&mut self, query: String, start_offset: usize, wrap: bool) {
        self.find.visible = true;
        self.find.query = query.clone();
        if query.is_empty() {
            self.find.searching = false;
            self.find.last_match_offset = None;
            self.find.status = None;
            return;
        }
        let Some(id) = self.active_tab().map(|t| t.buffer_id) else {
            return;
        };
        if !self.find.case_sensitive
            && !self.kernel.is_file_backed(id).unwrap_or(false)
            && let Ok(info) = self.kernel.buffer_info(id)
            && let Ok(bytes) = self.kernel.read_bytes(id, None, 0..info.byte_len)
        {
            let q_lower: Vec<u8> = query.bytes().map(|b| b.to_ascii_lowercase()).collect();
            let find_from = |from: usize, to: usize| -> Option<usize> {
                if q_lower.is_empty() || to < from + q_lower.len() {
                    return None;
                }
                let mut p = from;
                while p + q_lower.len() <= to {
                    if bytes[p..p + q_lower.len()]
                        .iter()
                        .zip(&q_lower)
                        .all(|(a, b)| a.to_ascii_lowercase() == *b)
                    {
                        return Some(p);
                    }
                    p += 1;
                }
                None
            };
            let found = find_from(start_offset.min(bytes.len()), bytes.len()).or_else(|| {
                if wrap {
                    find_from(0, start_offset.min(bytes.len()))
                } else {
                    None
                }
            });
            self.pending_search = None;
            self.find.searching = false;
            if let Some(offset) = found {
                self.find.last_match_offset = Some(offset);
                let status = self.compute_time_budgeted_match_status(id, offset, &query, false);
                self.find.status = Some(status);
                if let Some(tab) = self.tabs.iter_mut().find(|t| t.buffer_id == id) {
                    tab.view.selections = vec![Selection {
                        anchor: offset,
                        focus: offset.saturating_add(query.len()),
                    }];
                    if let Ok(pos) =
                        self.kernel
                            .byte_to_pos(id, offset, PositionEncoding::Utf8Bytes)
                    {
                        tab.view.scroll_line = (pos.line as usize).saturating_sub(4);
                    }
                }
            } else {
                self.find.last_match_offset = None;
                self.find.status = Some("No matches".to_owned());
            }
            return;
        }
        match self.runtime.search_buffer_async(
            &mut self.kernel,
            id,
            start_offset,
            query.into_bytes(),
            wrap,
        ) {
            Ok(task) => {
                self.pending_search = Some((id, task));
                self.find.searching = true;
                self.find.status = Some("Searching...".to_owned());
            }
            Err(SdkError::QueueFull) => {
                self.find.status = Some("Search busy — retry".to_owned());
            }
            Err(e) => {
                self.find.searching = false;
                self.find.status = Some(format!("Search error: {e}"));
            }
        }
    }

    /// Opens the Command Palette overlay.
    pub fn open_command_palette(&mut self) {
        self.palette_query.clear();
        self.palette_selected = 0;
        self.layout.overlay = OverlayKind::CommandPalette;
        self.layout.focus = FocusTarget::CommandPalette;
    }

    /// Filters built-in commands case-insensitively by `palette_query`.
    #[must_use]
    pub fn filtered_palette_commands(&self) -> Vec<&'static PaletteCommand> {
        let q = self.palette_query.trim().to_lowercase();
        if q.is_empty() {
            return BUILTIN_COMMANDS.iter().collect();
        }
        BUILTIN_COMMANDS
            .iter()
            .filter(|cmd| cmd.title.to_lowercase().contains(&q))
            .collect()
    }

    /// Switches the open workspace folder, resetting the Explorer tree and scanning the new root.
    pub fn set_workspace_root(&mut self, root: PathBuf) {
        self.record_recent_folder(root.clone());
        self.lsp.reset_for_workspace(&mut self.kernel);
        self.workspace_root = root.clone();
        self.git_branch = resolve_git_branch(&root);
        self.explorer_rows.clear();
        self.explorer_scroll_row = 0;
        self.dir_cache.clear();
        self.expanded_dirs.clear();
        self.expanded_dirs.insert(root.clone());
        self.pending_dir_scans.clear();
        self.request_dir_scan(root.clone());
        self.status_message = format!("Opened folder {}", root.display());
    }

    /// Requests the platform Open File dialog.
    pub fn request_open_file_dialog(&mut self) {
        self.pending_effects.push(WorkbenchEffect::OpenFileDialog);
    }

    /// Requests the platform Open Folder dialog.
    pub fn request_open_folder_dialog(&mut self) {
        self.pending_effects.push(WorkbenchEffect::OpenFolderDialog);
    }

    /// Requests the platform Save As dialog for the active buffer.
    pub fn request_save_as_active(&mut self) {
        if let Some(id) = self.active_tab().map(|t| t.buffer_id) {
            self.pending_effects.push(WorkbenchEffect::SaveAsDialog(id));
        }
    }

    /// Saves `id` to a new destination `path` (used after native Save As dialog completes).
    pub fn save_buffer_as_path(&mut self, id: BufferId, path: PathBuf) {
        match self.kernel.save_buffer_as(id, path.clone()) {
            Ok(()) => {
                self.status_message = format!("Saved {}", path.display());
                if let Some(parent) = path.parent()
                    && parent.starts_with(&self.workspace_root)
                {
                    self.request_dir_scan(parent.to_path_buf());
                }
            }
            Err(e) => {
                self.status_message = format!("Save As failed: {e}");
                self.pending_effects.push(WorkbenchEffect::ShowNotification {
                    message: self.status_message.clone(),
                    is_error: true,
                });
            }
        }
    }

    /// Ensures the active tab's vertical `scroll_line` keeps the primary caret visible
    /// inside a viewport of `visible_rows` lines.
    pub fn ensure_caret_visible(&mut self, visible_rows: usize) {
        let rows = visible_rows.max(1);
        let Some(tab) = self.tabs.get(self.active_tab) else {
            return;
        };
        let id = tab.buffer_id;
        let focus = tab.view.primary().focus;
        let Ok(pos) = self
            .kernel
            .byte_to_pos(id, focus, PositionEncoding::Utf8Bytes)
        else {
            return;
        };
        let line = pos.line as usize;
        if let Some(tab) = self.tabs.get_mut(self.active_tab) {
            if line < tab.view.scroll_line {
                tab.view.scroll_line = line;
            } else if line >= tab.view.scroll_line + rows {
                tab.view.scroll_line = line.saturating_sub(rows.saturating_sub(1));
            }
        }
    }

    /// Opens VS Code Quick Open (`Ctrl+P`) to jump directly to workspace files.
    pub fn open_quick_open(&mut self) {
        self.quick_open_query.clear();
        self.quick_open_selected = 0;
        self.layout.overlay = OverlayKind::QuickOpen;
        self.layout.focus = FocusTarget::QuickOpen;
    }

    /// Returns matching workspace files `(full_path, relative_display)` for Quick Open (`Ctrl+P`),
    /// sorted with filename matches ranked before path matches (skips `.git` and `target`).
    #[must_use]
    pub fn filtered_quick_open_files(&self) -> Vec<(PathBuf, String)> {
        let q = self.quick_open_query.trim().to_lowercase();
        let mut all_files: Vec<(PathBuf, String)> = Vec::new();
        let mut seen: HashSet<PathBuf> = HashSet::new();

        // Include open tab paths first for instant switching
        for tab in &self.tabs {
            if let Ok(info) = self.kernel.buffer_info(tab.buffer_id)
                && let Some(p) = info.path
                && seen.insert(p.clone())
            {
                let rel = p
                    .strip_prefix(&self.workspace_root)
                    .unwrap_or(&p)
                    .to_string_lossy()
                    .into_owned();
                all_files.push((p, rel));
            }
        }

        // Include discovered files from Explorer cache + bounded 3-level walk of workspace_root
        let mut stack: Vec<(PathBuf, usize)> = vec![(self.workspace_root.clone(), 0)];
        while let Some((dir, depth)) = stack.pop() {
            if depth > 4 || all_files.len() >= 1_500 {
                break;
            }
            if let Some(entries) = self.dir_cache.get(&dir) {
                for e in entries {
                    if e.kind == FsEntryKind::Directory {
                        if !matches!(e.name.as_str(), ".git" | "target" | "node_modules") {
                            stack.push((e.path.clone(), depth + 1));
                        }
                    } else if seen.insert(e.path.clone()) {
                        let rel = e
                            .path
                            .strip_prefix(&self.workspace_root)
                            .unwrap_or(&e.path)
                            .to_string_lossy()
                            .into_owned();
                        all_files.push((e.path.clone(), rel));
                    }
                }
            } else if let Ok(rd) = std::fs::read_dir(&dir) {
                for item in rd.flatten().take(200) {
                    let path = item.path();
                    let name = item.file_name().to_string_lossy().into_owned();
                    if name.starts_with('.') || matches!(name.as_str(), "target" | "node_modules") {
                        continue;
                    }
                    if path.is_dir() {
                        stack.push((path, depth + 1));
                    } else if seen.insert(path.clone()) {
                        let rel = path
                            .strip_prefix(&self.workspace_root)
                            .unwrap_or(&path)
                            .to_string_lossy()
                            .into_owned();
                        all_files.push((path, rel));
                    }
                }
            }
        }

        if q.is_empty() {
            all_files.truncate(40);
            return all_files;
        }

        let mut scored: Vec<(u8, PathBuf, String)> = all_files
            .into_iter()
            .filter_map(|(path, rel)| {
                let rel_low = rel.to_lowercase();
                let fname_low = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("")
                    .to_lowercase();
                if fname_low.starts_with(&q) {
                    Some((0, path, rel))
                } else if fname_low.contains(&q) {
                    Some((1, path, rel))
                } else if rel_low.contains(&q) || fuzzy_subseq(&q, &rel_low) {
                    Some((2, path, rel))
                } else {
                    None
                }
            })
            .collect();
        scored.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.2.cmp(&b.2)));
        scored.truncate(40);
        scored.into_iter().map(|(_, p, r)| (p, r)).collect()
    }

    /// Opens VS Code Go to Line (`Ctrl+G` or `:` from Quick Open).
    pub fn open_go_to_line(&mut self) {
        self.go_to_line_query.clear();
        self.layout.overlay = OverlayKind::GoToLine;
        self.layout.focus = FocusTarget::GoToLine;
    }

    /// Jumps primary caret to 1-based `line_1based` (and optional 1-based `col_1based`),
    /// centering the viewport cleanly.
    pub fn jump_to_line(&mut self, line_1based: usize, col_1based: Option<usize>) {
        let Some(tab_idx) = (self.active_tab < self.tabs.len()).then_some(self.active_tab) else {
            return;
        };
        let id = self.tabs[tab_idx].buffer_id;
        let line_idx = line_1based.saturating_sub(1);
        let col_idx = col_1based.unwrap_or(1).saturating_sub(1);
        if let Ok(byte_off) = self.kernel.pos_to_byte(
            id,
            TextPosition {
                line: line_idx as u32,
                col: col_idx as u32,
            },
            PositionEncoding::Utf8Bytes,
        ) {
            let tab = &mut self.tabs[tab_idx];
            tab.view.set_caret(byte_off);
            tab.view.scroll_line = line_idx.saturating_sub(6);
            self.status_message = format!("Line {}, Column {}", line_idx + 1, col_idx + 1);
        }
        self.layout.dismiss_overlay();
        self.layout.focus = FocusTarget::Editor;
    }

    /// Returns `(line_start_byte, line_content_end_byte, line_full_end_byte, line_str)` for `line_idx`.
    fn line_bounds(&self, id: BufferId, line_idx: usize) -> Option<(usize, usize, usize, String)> {
        let start = self
            .kernel
            .pos_to_byte(
                id,
                TextPosition {
                    line: line_idx as u32,
                    col: 0,
                },
                PositionEncoding::Utf8Bytes,
            )
            .ok()?;
        let lines = self.kernel.read_lines(id, None, line_idx, 1).ok()?;
        let line = lines.into_iter().next()?;
        let text = match line {
            LineText::Utf8(s) => s,
            LineText::Raw(b) => String::from_utf8_lossy(&b).into_owned(),
            _ => String::new(),
        };
        let full_end = start.saturating_add(text.len());
        let trimmed_len = text.trim_end_matches(['\r', '\n']).len();
        let content_end = start.saturating_add(trimmed_len);
        Some((start, content_end, full_end, text))
    }

    /// Smart VS Code `Home` (toggles between first non-whitespace & col 0) and `End` (line end).
    pub fn move_to_line_boundary(&mut self, to_end: bool, extend_selection: bool) {
        let Some(tab_idx) = (self.active_tab < self.tabs.len()).then_some(self.active_tab) else {
            return;
        };
        let id = self.tabs[tab_idx].buffer_id;
        let primary = self.tabs[tab_idx].view.primary();
        let Ok(pos) = self
            .kernel
            .byte_to_pos(id, primary.focus, PositionEncoding::Utf8Bytes)
        else {
            return;
        };
        let Some((start, content_end, _, text)) = self.line_bounds(id, pos.line as usize) else {
            return;
        };
        let target = if to_end {
            content_end
        } else {
            let first_non_ws = text
                .trim_end_matches(['\r', '\n'])
                .bytes()
                .position(|b| !matches!(b, b' ' | b'\t'))
                .map(|rel| start + rel)
                .unwrap_or(start);
            if primary.focus == first_non_ws {
                start
            } else {
                first_non_ws
            }
        };
        let tab = &mut self.tabs[tab_idx];
        tab.view.clear_preedit();
        tab.view.break_undo_group();
        tab.view.desired_col_bytes = None;
        tab.view.selections = vec![if extend_selection {
            Selection {
                anchor: primary.anchor,
                focus: target,
            }
        } else {
            Selection::caret(target)
        }];
    }

    /// Computes word-jump target byte offset from `offset` (VS Code `Ctrl+Left` / `Ctrl+Right`).
    fn word_step_offset(&self, id: BufferId, offset: usize, right: bool) -> usize {
        let len = self.kernel.buffer_info(id).map(|i| i.byte_len).unwrap_or(0);
        if !right {
            if offset == 0 {
                return 0;
            }
            let win_start = offset.saturating_sub(256);
            let Ok(bytes) = self.kernel.read_bytes(id, None, win_start..offset) else {
                return self.kernel.prev_char_boundary(id, offset).unwrap_or(0);
            };
            let s = String::from_utf8_lossy(&bytes);
            let mut idx = s.len();
            // Skip trailing whitespace
            for (i, ch) in s.char_indices().rev() {
                if ch == '\n' {
                    return if idx == s.len() { win_start + i } else { win_start + idx };
                }
                if !ch.is_whitespace() {
                    break;
                }
                idx = i;
            }
            // Walk across one class (word chars vs punctuation)
            let target_is_word = s[..idx]
                .chars()
                .next_back()
                .is_some_and(is_word_char);
            for (i, ch) in s[..idx].char_indices().rev() {
                if ch.is_whitespace() || is_word_char(ch) != target_is_word {
                    break;
                }
                idx = i;
            }
            win_start + idx
        } else {
            if offset >= len {
                return len;
            }
            let win_end = offset.saturating_add(256).min(len);
            let Ok(bytes) = self.kernel.read_bytes(id, None, offset..win_end) else {
                return self.kernel.next_char_boundary(id, offset).unwrap_or(len);
            };
            let s = String::from_utf8_lossy(&bytes);
            let mut idx = 0usize;
            // Skip leading horizontal whitespace
            for (i, ch) in s.char_indices() {
                if ch == '\n' {
                    return if i == 0 { offset + 1 } else { offset + i };
                }
                if !ch.is_whitespace() {
                    idx = i;
                    break;
                }
                idx = i + ch.len_utf8();
            }
            if idx < s.len() {
                let first_is_word = s[idx..].chars().next().is_some_and(is_word_char);
                for (rel, ch) in s[idx..].char_indices() {
                    if ch.is_whitespace() || is_word_char(ch) != first_is_word {
                        return offset + idx + rel;
                    }
                }
                return offset + s.len();
            }
            offset + idx
        }
    }

    /// Moves all carets by one word (`Ctrl+Left` / `Ctrl+Right`, optionally extending selection).
    pub fn move_word(&mut self, right: bool, extend_selection: bool) {
        let Some(tab_idx) = (self.active_tab < self.tabs.len()).then_some(self.active_tab) else {
            return;
        };
        let id = self.tabs[tab_idx].buffer_id;
        let len = self.kernel.buffer_info(id).map(|i| i.byte_len).unwrap_or(0);
        let cur_sels = self.tabs[tab_idx].view.selections.clone();
        let mut next_sels = Vec::with_capacity(cur_sels.len());
        for mut sel in cur_sels {
            if !extend_selection && !sel.is_empty() {
                let target = if right { sel.end() } else { sel.start() };
                next_sels.push(Selection::caret(target));
                continue;
            }
            let target = self.word_step_offset(id, sel.focus, right);
            sel.focus = target;
            if !extend_selection {
                sel.anchor = target;
            }
            next_sels.push(sel);
        }
        let tab = &mut self.tabs[tab_idx];
        tab.view.clear_preedit();
        tab.view.break_undo_group();
        tab.view.desired_col_bytes = None;
        tab.view.selections = next_sels;
        tab.view.normalize_selections(len);
    }

    /// Deletes one word backward (`Ctrl+Backspace`) or forward (`Ctrl+Delete`).
    pub fn delete_word(&mut self, backward: bool) {
        let Some(tab_idx) = (self.active_tab < self.tabs.len()).then_some(self.active_tab) else {
            return;
        };
        let id = self.tabs[tab_idx].buffer_id;
        let cur_sels = self.tabs[tab_idx].view.selections.clone();
        let mut expanded = Vec::with_capacity(cur_sels.len());
        for sel in cur_sels {
            if !sel.is_empty() {
                expanded.push(sel);
            } else {
                let target = self.word_step_offset(id, sel.focus, !backward);
                expanded.push(Selection {
                    anchor: sel.focus,
                    focus: target,
                });
            }
        }
        self.tabs[tab_idx].view.selections = expanded;
        self.backspace();
    }

    /// Double-click word selection at byte `offset`.
    pub fn select_word_at(&mut self, offset: usize) {
        let Some(tab_idx) = (self.active_tab < self.tabs.len()).then_some(self.active_tab) else {
            return;
        };
        let id = self.tabs[tab_idx].buffer_id;
        let len = self.kernel.buffer_info(id).map(|i| i.byte_len).unwrap_or(0);
        let win_start = offset.saturating_sub(128);
        let win_end = offset.saturating_add(128).min(len);
        let Ok(bytes) = self.kernel.read_bytes(id, None, win_start..win_end) else {
            return;
        };
        let s = String::from_utf8_lossy(&bytes);
        let rel = offset.saturating_sub(win_start).min(s.len());
        let mut rel_char = rel;
        while rel_char > 0 && !s.is_char_boundary(rel_char) {
            rel_char -= 1;
        }
        let target_ch = s[rel_char..]
            .chars()
            .next()
            .or_else(|| s[..rel_char].chars().next_back());
        let Some(ch) = target_ch else {
            return;
        };
        let want_word = is_word_char(ch);
        let want_ws = ch.is_whitespace();
        let mut start = rel_char;
        for (i, c) in s[..rel_char].char_indices().rev() {
            if (want_ws && c.is_whitespace()) || (!want_ws && is_word_char(c) == want_word && !c.is_whitespace()) {
                start = i;
            } else {
                break;
            }
        }
        let mut end = rel_char;
        for (i, c) in s[rel_char..].char_indices() {
            if (want_ws && c.is_whitespace()) || (!want_ws && is_word_char(c) == want_word && !c.is_whitespace()) {
                end = rel_char + i + c.len_utf8();
            } else {
                break;
            }
        }
        let tab = &mut self.tabs[tab_idx];
        tab.view.clear_preedit();
        tab.view.break_undo_group();
        tab.view.selections = vec![Selection {
            anchor: win_start + start,
            focus: win_start + end,
        }];
    }

    /// Selects the entire line `line_idx` (triple-click, gutter click, or `Ctrl+L`).
    pub fn select_line_at(&mut self, line_idx: usize, extend_from_primary: bool) {
        let Some(tab_idx) = (self.active_tab < self.tabs.len()).then_some(self.active_tab) else {
            return;
        };
        let id = self.tabs[tab_idx].buffer_id;
        let Some((start, _, full_end, _)) = self.line_bounds(id, line_idx) else {
            return;
        };
        let anchor = if extend_from_primary {
            self.tabs[tab_idx].view.primary().start().min(start)
        } else {
            start
        };
        let tab = &mut self.tabs[tab_idx];
        tab.view.clear_preedit();
        tab.view.break_undo_group();
        tab.view.selections = vec![Selection {
            anchor,
            focus: full_end,
        }];
    }

    /// VS Code `Ctrl+L`: expands selection to cover the current (or next) full line.
    pub fn expand_select_line(&mut self) {
        let Some(tab_idx) = (self.active_tab < self.tabs.len()).then_some(self.active_tab) else {
            return;
        };
        let id = self.tabs[tab_idx].buffer_id;
        let primary = self.tabs[tab_idx].view.primary();
        let Ok(pos) = self
            .kernel
            .byte_to_pos(id, primary.end(), PositionEncoding::Utf8Bytes)
        else {
            return;
        };
        self.select_line_at(pos.line as usize, !primary.is_empty());
    }

    /// VS Code `Ctrl+D`: if caret has no selection, selects the word under cursor; otherwise
    /// adds a secondary multi-caret on the next occurrence of the selected text!
    pub fn select_next_occurrence(&mut self) {
        let Some(tab_idx) = (self.active_tab < self.tabs.len()).then_some(self.active_tab) else {
            return;
        };
        let primary = self.tabs[tab_idx].view.primary();
        if primary.is_empty() {
            self.select_word_at(primary.focus);
            return;
        }
        let id = self.tabs[tab_idx].buffer_id;
        let Ok(needle) = self
            .kernel
            .read_bytes(id, None, primary.start()..primary.end())
        else {
            return;
        };
        if needle.is_empty() || needle.len() > 256 {
            return;
        }
        let last_end = self.tabs[tab_idx]
            .view
            .selections
            .iter()
            .map(|s| s.end())
            .max()
            .unwrap_or(primary.end());
        if let Ok(Some(next_off)) = self.kernel.find_bytes(id, last_end, &needle, true) {
            let next_sel = Selection {
                anchor: next_off,
                focus: next_off + needle.len(),
            };
            let tab = &mut self.tabs[tab_idx];
            if !tab.view.selections.contains(&next_sel) {
                tab.view.selections.push(next_sel);
                let len = self.kernel.buffer_info(id).map(|i| i.byte_len).unwrap_or(0);
                tab.view.normalize_selections(len);
                tab.view.break_undo_group();
            }
        }
    }

    /// VS Code `Ctrl+Shift+K`: deletes the line(s) containing the primary caret.
    pub fn delete_active_line(&mut self) {
        let Some(tab_idx) = (self.active_tab < self.tabs.len()).then_some(self.active_tab) else {
            return;
        };
        let id = self.tabs[tab_idx].buffer_id;
        let focus = self.tabs[tab_idx].view.primary().focus;
        let Ok(pos) = self
            .kernel
            .byte_to_pos(id, focus, PositionEncoding::Utf8Bytes)
        else {
            return;
        };
        let Some((mut start, _, full_end, _)) = self.line_bounds(id, pos.line as usize) else {
            return;
        };
        let len = self.kernel.buffer_info(id).map(|i| i.byte_len).unwrap_or(0);
        if full_end == len && start > 0 {
            start -= 1; // also consume preceding newline when deleting the last line
        }
        if start < full_end
            && self
                .kernel
                .apply_edit(
                    id,
                    EditOp::ReplaceBytes {
                        range: start..full_end,
                        bytes: Vec::new(),
                    },
                )
                .is_ok()
        {
            let tab = &mut self.tabs[tab_idx];
            tab.view.set_caret(start);
            tab.view
                .record_edit_group(1, UndoGroupKind::DeleteText, false, Instant::now());
            self.schedule_recovery_flush(id);
        }
    }

    /// VS Code `Shift+Alt+Down`: duplicates the active line(s) below (multi-caret + atomic undo).
    pub fn duplicate_active_line(&mut self) {
        self.duplicate_active_lines(false);
    }

    /// VS Code `Shift+Alt+Up` / `Shift+Alt+Down`: duplicates the line(s) under all active
    /// carets above (`up == true`) or below (`up == false`) as a single atomic undo step.
    pub fn duplicate_active_lines(&mut self, up: bool) {
        let Some(tab_idx) = (self.active_tab < self.tabs.len()).then_some(self.active_tab) else {
            return;
        };
        let id = self.tabs[tab_idx].buffer_id;
        let orig_carets = self.tabs[tab_idx].view.selections.clone();
        if orig_carets.is_empty() {
            return;
        }

        // Collect unique sorted 0-based line indices across all carets.
        let mut line_indices: Vec<usize> = Vec::with_capacity(orig_carets.len());
        let mut caret_line_col: Vec<(usize, usize)> = Vec::with_capacity(orig_carets.len());
        for c in &orig_carets {
            let Ok(pos) = self
                .kernel
                .byte_to_pos(id, c.focus, PositionEncoding::Utf8Bytes)
            else {
                continue;
            };
            let line_idx = pos.line as usize;
            let line_start = self
                .line_bounds(id, line_idx)
                .map(|(s, _, _, _)| s)
                .unwrap_or(c.focus);
            let rel = c.focus.saturating_sub(line_start);
            caret_line_col.push((line_idx, rel));
            line_indices.push(line_idx);
        }
        line_indices.sort_unstable();
        line_indices.dedup();
        if line_indices.is_empty() {
            return;
        }

        // Gather `(line_idx, content_end, clean_text)` before mutating.
        let mut plan: Vec<(usize, usize, String)> = Vec::with_capacity(line_indices.len());
        for line_idx in &line_indices {
            if let Some((_, content_end, _, text)) = self.line_bounds(id, *line_idx) {
                let clean = text.trim_end_matches(['\r', '\n']).to_owned();
                plan.push((*line_idx, content_end, clean));
            }
        }
        if plan.is_empty() {
            return;
        }

        // Apply bottom-to-top so earlier byte offsets stay valid, grouped as one undo step.
        let mut applied_ops = 0usize;
        for (_, content_end, clean) in plan.iter().rev() {
            let insert = format!("\n{clean}");
            if self
                .kernel
                .apply_edit(
                    id,
                    EditOp::ReplaceBytes {
                        range: *content_end..*content_end,
                        bytes: insert.into_bytes(),
                    },
                )
                .is_ok()
            {
                applied_ops += 1;
            }
        }
        if applied_ops == 0 {
            return;
        }

        // Recompute every caret's updated byte offset.
        let mut updated_carets: Vec<Selection> = Vec::with_capacity(caret_line_col.len());
        for (line_idx, rel) in caret_line_col {
            // How many duplicated lines sit strictly above `line_idx`?
            let inserted_above = plan.iter().filter(|(l, _, _)| *l < line_idx).count();
            let target_line = if up {
                line_idx + inserted_above
            } else {
                line_idx + inserted_above + 1
            };
            if let Some((start, content_end, _, _)) = self.line_bounds(id, target_line) {
                let offset = start + rel.min(content_end.saturating_sub(start));
                updated_carets.push(Selection::caret(offset));
            }
        }
        let max_len = self
            .kernel
            .buffer_info(id)
            .map(|i| i.byte_len)
            .unwrap_or(usize::MAX);
        let tab = &mut self.tabs[tab_idx];
        if !updated_carets.is_empty() {
            tab.view.selections = updated_carets;
            tab.view.normalize_selections(max_len);
        }
        tab.view.record_edit_group(
            applied_ops,
            UndoGroupKind::Other,
            false,
            Instant::now(),
        );
        self.schedule_recovery_flush(id);
    }

    /// VS Code `Alt+Up` / `Alt+Down`: moves the line(s) under all active carets up or down
    /// as contiguous blocks in a single atomic undo step.
    pub fn move_active_line(&mut self, up: bool) {
        let Some(tab_idx) = (self.active_tab < self.tabs.len()).then_some(self.active_tab) else {
            return;
        };
        let id = self.tabs[tab_idx].buffer_id;
        let orig_carets = self.tabs[tab_idx].view.selections.clone();
        if orig_carets.is_empty() {
            return;
        }
        let total_lines = self
            .kernel
            .buffer_info(id)
            .map(|i| i.line_count)
            .unwrap_or(0);
        if total_lines < 2 {
            return;
        }

        let mut line_indices: Vec<usize> = Vec::with_capacity(orig_carets.len());
        let mut caret_line_col: Vec<(usize, usize)> = Vec::with_capacity(orig_carets.len());
        for c in &orig_carets {
            let Ok(pos) = self
                .kernel
                .byte_to_pos(id, c.focus, PositionEncoding::Utf8Bytes)
            else {
                continue;
            };
            let line_idx = pos.line as usize;
            let line_start = self
                .line_bounds(id, line_idx)
                .map(|(s, _, _, _)| s)
                .unwrap_or(c.focus);
            let rel = c.focus.saturating_sub(line_start);
            caret_line_col.push((line_idx, rel));
            line_indices.push(line_idx);
        }
        line_indices.sort_unstable();
        line_indices.dedup();
        if line_indices.is_empty() {
            return;
        }

        // Refuse partial moves if any caret is already at the boundary.
        if up && line_indices[0] == 0 {
            return;
        }
        if !up && *line_indices.last().unwrap_or(&0) + 1 >= total_lines {
            return;
        }

        // Merge contiguous line indices into `[start..=end]` blocks.
        let mut blocks: Vec<(usize, usize)> = Vec::new();
        for ln in line_indices {
            if let Some(last) = blocks.last_mut()
                && ln == last.1 + 1
            {
                last.1 = ln;
            } else {
                blocks.push((ln, ln));
            }
        }

        // Process blocks bottom-to-top so earlier byte ranges remain untouched.
        let mut applied_ops = 0usize;
        for &(b_start, b_end) in blocks.iter().rev() {
            if up {
                let Some((s_prev, _, _, t_prev)) = self.line_bounds(id, b_start - 1) else {
                    continue;
                };
                let Some((s_blk, _, _, _)) = self.line_bounds(id, b_start) else {
                    continue;
                };
                let Some((_, c_end, _, _)) = self.line_bounds(id, b_end) else {
                    continue;
                };
                let Ok(blk_bytes) = self.kernel.read_bytes(id, None, s_blk..c_end) else {
                    continue;
                };
                let prev_clean = t_prev.trim_end_matches(['\r', '\n']);
                let mut swapped = Vec::with_capacity(blk_bytes.len() + 1 + prev_clean.len());
                swapped.extend_from_slice(&blk_bytes);
                swapped.push(b'\n');
                swapped.extend_from_slice(prev_clean.as_bytes());
                if self
                    .kernel
                    .apply_edit(
                        id,
                        EditOp::ReplaceBytes {
                            range: s_prev..c_end,
                            bytes: swapped,
                        },
                    )
                    .is_ok()
                {
                    applied_ops += 1;
                }
            } else {
                let Some((s_blk, _, _, _)) = self.line_bounds(id, b_start) else {
                    continue;
                };
                let Some((_, c_blk_end, _, _)) = self.line_bounds(id, b_end) else {
                    continue;
                };
                let Some((_, c_next, _, t_next)) = self.line_bounds(id, b_end + 1) else {
                    continue;
                };
                let Ok(blk_bytes) = self.kernel.read_bytes(id, None, s_blk..c_blk_end) else {
                    continue;
                };
                let next_clean = t_next.trim_end_matches(['\r', '\n']);
                let mut swapped = Vec::with_capacity(next_clean.len() + 1 + blk_bytes.len());
                swapped.extend_from_slice(next_clean.as_bytes());
                swapped.push(b'\n');
                swapped.extend_from_slice(&blk_bytes);
                if self
                    .kernel
                    .apply_edit(
                        id,
                        EditOp::ReplaceBytes {
                            range: s_blk..c_next,
                            bytes: swapped,
                        },
                    )
                    .is_ok()
                {
                    applied_ops += 1;
                }
            }
        }
        if applied_ops == 0 {
            return;
        }

        let mut updated_carets: Vec<Selection> = Vec::with_capacity(caret_line_col.len());
        for (line_idx, rel) in caret_line_col {
            let target_line = if up {
                line_idx.saturating_sub(1)
            } else {
                line_idx.saturating_add(1)
            };
            if let Some((start, content_end, _, _)) = self.line_bounds(id, target_line) {
                let offset = start + rel.min(content_end.saturating_sub(start));
                updated_carets.push(Selection::caret(offset));
            }
        }
        let max_len = self
            .kernel
            .buffer_info(id)
            .map(|i| i.byte_len)
            .unwrap_or(usize::MAX);
        let tab = &mut self.tabs[tab_idx];
        if !updated_carets.is_empty() {
            tab.view.selections = updated_carets;
            tab.view.normalize_selections(max_len);
        }
        tab.view.record_edit_group(
            applied_ops,
            UndoGroupKind::Other,
            false,
            Instant::now(),
        );
        self.schedule_recovery_flush(id);
    }

    /// VS Code `Ctrl+Shift+\`: jumps primary caret to the matching `()`, `[]`, or `{}` bracket
    /// within a bounded ±8 KiB scan window (`O(1)` even on 1 GiB files).
    pub fn jump_to_matching_bracket(&mut self) {
        let Some(tab_idx) = (self.active_tab < self.tabs.len()).then_some(self.active_tab) else {
            return;
        };
        let id = self.tabs[tab_idx].buffer_id;
        let caret = self.tabs[tab_idx].view.primary().focus;
        let Ok(info) = self.kernel.buffer_info(id) else {
            return;
        };
        let win_start = caret.saturating_sub(8 * 1024);
        let win_end = (caret + 8 * 1024).min(info.byte_len);
        let Ok(bytes) = self.kernel.read_bytes(id, None, win_start..win_end) else {
            return;
        };
        let Some((a, b)) = find_matching_bracket_in_window(&bytes, win_start, caret) else {
            return;
        };
        let target = if caret == a || caret == a + 1 { b } else { a };
        self.tabs[tab_idx].view.set_caret(target);
        self.ensure_caret_visible(24);
    }

    /// Opens Find (`Ctrl+F`) or Find & Replace (`Ctrl+H`), auto-seeding query from active selection.
    pub fn open_find(&mut self, with_replace: bool) {
        self.find.visible = true;
        self.find.replace_visible = with_replace;
        self.layout.focus = FocusTarget::FindInput;
        if let Some(tab) = self.active_tab() {
            let sel = tab.view.primary();
            if !sel.is_empty()
                && sel.end() - sel.start() <= 128
                && let Ok(bytes) = self
                    .kernel
                    .read_bytes(tab.buffer_id, None, sel.start()..sel.end())
            {
                let seed = String::from_utf8_lossy(&bytes).into_owned();
                if !seed.contains('\n') && !seed.is_empty() {
                    self.start_find_async(seed, sel.start(), true);
                }
            }
        }
    }

    /// Replaces the currently selected match (if it equals `find.query`) and jumps to next match.
    pub fn replace_current_match(&mut self) {
        if self.find.query.is_empty() {
            return;
        }
        let Some(tab_idx) = (self.active_tab < self.tabs.len()).then_some(self.active_tab) else {
            return;
        };
        let id = self.tabs[tab_idx].buffer_id;
        let sel = self.tabs[tab_idx].view.primary();
        let query_bytes = self.find.query.as_bytes();
        let matches_sel = !sel.is_empty()
            && self
                .kernel
                .read_bytes(id, None, sel.start()..sel.end())
                .is_ok_and(|b| b == query_bytes);
        if matches_sel {
            let repl = self.find.replace_text.as_bytes().to_vec();
            let repl_len = repl.len();
            if self
                .kernel
                .apply_edit(
                    id,
                    EditOp::ReplaceBytes {
                        range: sel.start()..sel.end(),
                        bytes: repl,
                    },
                )
                .is_ok()
            {
                let next_off = sel.start() + repl_len;
                let tab = &mut self.tabs[tab_idx];
                tab.view.set_caret(next_off);
                tab.view
                    .record_edit_group(1, UndoGroupKind::Other, false, Instant::now());
                self.schedule_recovery_flush(id);
                let q = self.find.query.clone();
                self.start_find_async(q, next_off, true);
            }
        } else {
            let q = self.find.query.clone();
            self.start_find_async(q, sel.focus, true);
        }
    }

    /// Replaces all occurrences of `find.query` in the active buffer under 1 atomic undo group.
    pub fn replace_all_matches(&mut self) {
        if self.find.query.is_empty() {
            return;
        }
        let Some(tab_idx) = (self.active_tab < self.tabs.len()).then_some(self.active_tab) else {
            return;
        };
        let id = self.tabs[tab_idx].buffer_id;
        let needle = self.find.query.as_bytes().to_vec();
        let repl = self.find.replace_text.as_bytes().to_vec();

        // Collect up to 10,000 match offsets safely, then apply bottom-to-top
        let mut offsets = Vec::new();
        let mut cursor = 0usize;
        while offsets.len() < 10_000 {
            match self.kernel.find_bytes(id, cursor, &needle, false) {
                Ok(Some(off)) => {
                    offsets.push(off);
                    cursor = off.saturating_add(needle.len().max(1));
                }
                _ => break,
            }
        }
        if offsets.is_empty() {
            self.find.status = Some("0 replaced".to_owned());
            return;
        }
        let mut applied = 0usize;
        for off in offsets.into_iter().rev() {
            if self
                .kernel
                .apply_edit(
                    id,
                    EditOp::ReplaceBytes {
                        range: off..(off + needle.len()),
                        bytes: repl.clone(),
                    },
                )
                .is_ok()
            {
                applied += 1;
            } else {
                break;
            }
        }
        if applied > 0 {
            self.tabs[tab_idx].view.record_edit_group(
                applied,
                UndoGroupKind::Other,
                false,
                Instant::now(),
            );
            self.schedule_recovery_flush(id);
            self.find.status = Some(format!("Replaced {applied} occurrence(s)"));
        }
    }

    /// Executes a command by ID (from Command Palette or keyboard shortcut).
    pub fn execute_command(&mut self, cmd_id: &str) {
        self.layout.dismiss_overlay();
        match cmd_id {
            "file.new" => {
                self.new_untitled_tab();
            }
            "file.open" => {
                self.request_open_file_dialog();
            }
            "file.openFolder" => {
                self.request_open_folder_dialog();
            }
            "file.quickOpen" => {
                self.open_quick_open();
            }
            "edit.goToLine" => {
                self.open_go_to_line();
            }
            "file.save" => self.save_active_async(),
            "file.saveAs" => self.request_save_as_active(),
            "file.saveAll" => self.save_all_async(),
            "file.revert" => self.revert_active_buffer(),
            "file.closeTab" => self.request_close_tab(self.active_tab),
            "edit.find" => self.open_find(false),
            "edit.replace" => self.open_find(true),
            "edit.selectNextOccurrence" => self.select_next_occurrence(),
            "edit.selectLine" => self.expand_select_line(),
            "edit.deleteLine" => self.delete_active_line(),
            "edit.duplicateLine" => self.duplicate_active_line(),
            "edit.duplicateLineUp" => self.duplicate_active_lines(true),
            "edit.moveLineUp" => self.move_active_line(true),
            "edit.moveLineDown" => self.move_active_line(false),
            "edit.jumpToBracket" => self.jump_to_matching_bracket(),
            "edit.toggleComment" => self.toggle_line_comment(),
            "edit.indent" => self.indent_selection(),
            "edit.outdent" => self.outdent_selection(),
            "edit.transformUpper" => self.transform_selection_case(true),
            "edit.transformLower" => self.transform_selection_case(false),
            "edit.sortLinesAsc" => self.sort_lines(true),
            "edit.sortLinesDesc" => self.sort_lines(false),
            "edit.trimTrailingWhitespace" => self.trim_trailing_whitespace(),
            "edit.joinLines" => self.join_lines(),
            "explorer.collapseAll" => self.collapse_all_explorer_folders(),
            "edit.undo" => self.undo(),
            "edit.redo" => self.redo(),
            "view.toggleSidebar" => self.layout.toggle_sidebar(),
            "view.togglePanel" => self.layout.toggle_panel(),
            "view.toggleTerminal" => self.toggle_terminal(),
            "view.toggleTheme" => self.toggle_theme(),
            "view.zoomIn" => self.layout.zoom_in(),
            "view.zoomOut" => self.layout.zoom_out(),
            "view.zoomReset" => self.layout.zoom_reset(),
            "workbench.openSettings" => {
                self.settings_open = !self.settings_open;
            }
            "view.toggleWordWrap" => {
                self.toggle_word_wrap();
            }
            "view.problems" => {
                self.show_panel_tab(PanelTab::Problems);
            }
            "lsp.start" => {
                self.trust_and_start_lsp();
            }
            "lsp.stop" => {
                self.stop_lsp();
            }
            "view.toggleTelemetry" => {
                self.layout.show_frame_telemetry = !self.layout.show_frame_telemetry;
            }
            "buffer.allowLargeEdit" => self.allow_large_file_editing_active(),
            _ => {}
        }
    }

    /// Builds priority-ranked status bar items for the current window width.
    #[must_use]
    pub fn visible_status_items(&self) -> Vec<StatusItem> {
        let mut items = Vec::new();
        let Some(info) = self.active_buffer_info() else {
            return items;
        };
        let dirty_mark = if info.is_dirty { " ●" } else { "" };
        let file_label = format!("{}{dirty_mark}", info.name);
        items.push(StatusItem {
            id: "file",
            estimated_width_px: (file_label.len() as f32 * 7.5 + 16.0).min(240.0),
            label: file_label,
            priority: StatusItemPriority::FilenameDirty,
            align_right: false,
        });

        if info.has_disk_conflict {
            items.push(StatusItem {
                id: "conflict",
                label: "⚠ Disk Conflict".to_owned(),
                priority: StatusItemPriority::TrustConflict,
                estimated_width_px: 115.0,
                align_right: false,
            });
        }

        if let Some(tab) = self.active_tab()
            && let Ok(pos) = self.kernel.byte_to_pos(
                tab.buffer_id,
                tab.view.primary().focus,
                PositionEncoding::Utf8Bytes,
            )
        {
            let carets = tab.view.selections.len();
            let pos_label = if carets > 1 {
                format!("Ln {}, Col {} ({carets} carets)", pos.line + 1, pos.col + 1)
            } else {
                format!("Ln {}, Col {}", pos.line + 1, pos.col + 1)
            };
            items.push(StatusItem {
                id: "cursor",
                estimated_width_px: pos_label.len() as f32 * 7.2 + 14.0,
                label: pos_label,
                priority: StatusItemPriority::CursorPos,
                align_right: true,
            });
        }

        let lines_label = if info.line_count_exact {
            format!("{} lines", info.line_count)
        } else {
            format!("{}+ lines", info.line_count)
        };
        items.push(StatusItem {
            id: "lines",
            estimated_width_px: lines_label.len() as f32 * 7.2 + 14.0,
            label: lines_label,
            priority: StatusItemPriority::LineCount,
            align_right: true,
        });

        let edit_label = match info.editability {
            Editability::EditableText => "Editable".to_owned(),
            Editability::LargeFileReadOnly => "Read-Only (>64MiB · F5)".to_owned(),
            other => format!("{other:?}"),
        };
        items.push(StatusItem {
            id: "editability",
            estimated_width_px: edit_label.len() as f32 * 7.2 + 14.0,
            label: edit_label,
            priority: StatusItemPriority::Editability,
            align_right: true,
        });

        let enc_label = format!("{:?} · {:?}", info.charset, info.line_ending);
        items.push(StatusItem {
            id: "encoding",
            estimated_width_px: enc_label.len() as f32 * 7.2 + 14.0,
            label: enc_label,
            priority: StatusItemPriority::EncodingEol,
            align_right: true,
        });

        if self.layout.show_frame_telemetry {
            let st = self.frame_histogram.stats();
            let tel = format!(
                "p95 {:.2}ms (s:{:.1} l:{:.1} p:{:.1})",
                st.p95_total_us as f64 / 1000.0,
                st.p95_shape_us as f64 / 1000.0,
                st.p95_layout_us as f64 / 1000.0,
                st.p95_paint_us as f64 / 1000.0,
            );
            items.push(StatusItem {
                id: "telemetry",
                estimated_width_px: tel.len() as f32 * 7.0 + 14.0,
                label: tel,
                priority: StatusItemPriority::FrameTelemetry,
                align_right: true,
            });
        }

        self.layout.filter_status_items(&items)
    }

    // -----------------------------------------------------------------------
    // Async Completion Drain (Called on RedrawCoalescer Wakeup / Frame Start)
    // -----------------------------------------------------------------------

    /// Pumps `KernelInbox` and drains all completed async tasks (`open`, `save`, `search`,
    /// `list_directory`). Returns `true` if any state changed and a repaint is warranted.
    pub fn drain_completions(&mut self) -> bool {
        let mut changed = self.kernel.pump_inbox() > 0;

        // 1. Drain completed async file opens
        let pending_opens = std::mem::take(&mut self.pending_opens);
        let mut still_opening = Vec::with_capacity(pending_opens.len());
        let mut jump_after_open: Option<usize> = None;
        for mut task in pending_opens {
            match task.try_take() {
                Some(Ok(loaded)) => {
                    let opened_path = loaded.path.clone();
                    let path_disp = loaded.path.display().to_string();
                    let id = loaded.attach(&mut self.kernel);
                    // Replace untouched initial empty scratch tab if it's the only tab
                    if self.tabs.len() == 1
                        && self
                            .kernel
                            .buffer_info(self.tabs[0].buffer_id)
                            .is_ok_and(|i| i.path.is_none() && !i.is_dirty && i.byte_len == 0)
                    {
                        let old = self.tabs.remove(0);
                        let _ = self.kernel.close_buffer(old.buffer_id);
                    }
                    let doc_id = self.alloc_recovery_doc_id();
                    let pending_rec = self.scan_matching_recovery(&opened_path);
                    let has_rec = pending_rec.is_some();
                    self.tabs.push(EditorTab {
                        buffer_id: id,
                        view: EditorViewState::new(),
                        close_confirm_armed: false,
                        recovery_doc_id: doc_id,
                        recovery_snapshot_path: None,
                        pending_recovery: pending_rec,
                        syntax_cache: syntax::SyntaxStateCache::new(),
                    });
                    self.active_tab = self.tabs.len() - 1;
                    self.status_message = if has_rec {
                        format!(
                            "Crash recovery snapshot found for {path_disp} — click Recover or Discard"
                        )
                    } else {
                        format!("Opened {path_disp}")
                    };
                    self.layout.dismiss_overlay();
                    self.layout.focus = FocusTarget::Editor;
                    if let Some((jump_path, jump_line)) = self.pending_jump_on_open.take() {
                        if jump_path == opened_path {
                            jump_after_open = Some(jump_line);
                        } else {
                            self.pending_jump_on_open = Some((jump_path, jump_line));
                        }
                    }
                    changed = true;
                }
                Some(Err(SdkError::Cancelled)) => {}
                Some(Err(e)) => {
                    self.status_message = format!("Open failed: {e}");
                    self.pending_effects.push(WorkbenchEffect::ShowNotification {
                        message: self.status_message.clone(),
                        is_error: true,
                    });
                    changed = true;
                }
                None => still_opening.push(task),
            }
        }
        self.pending_opens = still_opening;
        if let Some(ln) = jump_after_open {
            self.jump_to_line(ln, None);
        }

        // 2. Drain completed durable saves (quietly ignore superseded Cancelled handles)
        let save_ids: Vec<BufferId> = self.pending_saves.keys().copied().collect();
        for id in save_ids {
            let done = self
                .pending_saves
                .get_mut(&id)
                .and_then(SaveHandle::try_take);
            if let Some(res) = done {
                self.pending_saves.remove(&id);
                match res {
                    Ok(outcome) => match outcome.commit(&mut self.kernel) {
                        Ok(true) => {
                            if let Some(tab) = self.tabs.iter_mut().find(|t| t.buffer_id == id) {
                                if let Some(snap) = tab.recovery_snapshot_path.take() {
                                    let _ = self.kernel.clear_recovery_snapshot(&snap);
                                }
                                if let Some(rec) = tab.pending_recovery.take() {
                                    let _ = self.kernel.clear_recovery_snapshot(&rec.snapshot_path);
                                }
                            }
                            self.status_message = format!("Saved {}", outcome.path.display());
                        }
                        Ok(false) => {
                            self.status_message =
                                format!("Saved {} (newer edits unsaved)", outcome.path.display());
                        }
                        Err(e) => {
                            self.status_message = format!("Save commit error: {e}");
                        }
                    },
                    Err(SdkError::Cancelled) => {
                        // Superseded by a newer Ctrl+S or explicitly aborted — never flash an error toast.
                    }
                    Err(e) => {
                        self.status_message = format!("Save failed: {e}");
                        self.pending_effects.push(WorkbenchEffect::ShowNotification {
                            message: self.status_message.clone(),
                            is_error: true,
                        });
                    }
                }
                changed = true;
            }
        }

        // 2b. Drain completed durable crash-recovery journal flushes
        let mut still_flushing = Vec::with_capacity(self.pending_journal_flushes.len());
        for (buf_id, mut task) in self.pending_journal_flushes.drain(..) {
            match task.try_take() {
                Some(Ok(path)) => {
                    if let Some(tab) = self.tabs.iter_mut().find(|t| t.buffer_id == buf_id) {
                        tab.recovery_snapshot_path = Some(path);
                    }
                }
                Some(Err(_)) => {}
                None => still_flushing.push((buf_id, task)),
            }
        }
        self.pending_journal_flushes = still_flushing;

        // 3. Drain active search
        if let Some((buf_id, mut task)) = self.pending_search.take() {
            match task.try_take() {
                Some(Ok(Some(offset))) => {
                    self.find.searching = false;
                    self.find.last_match_offset = Some(offset);
                    let status_text = self.compute_time_budgeted_match_status(
                        buf_id,
                        offset,
                        &self.find.query,
                        self.find.case_sensitive,
                    );
                    self.find.status = Some(status_text);
                    if let Some(tab) = self.tabs.iter_mut().find(|t| t.buffer_id == buf_id) {
                        let end = offset.saturating_add(self.find.query.len());
                        tab.view.selections = vec![Selection {
                            anchor: offset,
                            focus: end,
                        }];
                        if let Ok(pos) =
                            self.kernel
                                .byte_to_pos(buf_id, offset, PositionEncoding::Utf8Bytes)
                        {
                            tab.view.scroll_line = (pos.line as usize).saturating_sub(4);
                        }
                    }
                    changed = true;
                }
                Some(Ok(None)) => {
                    self.find.searching = false;
                    self.find.last_match_offset = None;
                    self.find.status = Some("No matches".to_owned());
                    changed = true;
                }
                Some(Err(SdkError::Cancelled)) => {
                    self.find.searching = false;
                }
                Some(Err(e)) => {
                    self.find.searching = false;
                    self.find.status = Some(format!("Search failed: {e}"));
                    changed = true;
                }
                None => {
                    self.pending_search = Some((buf_id, task));
                }
            }
        }

        // 4. Drain Explorer directory scans
        let mut still_scanning = Vec::with_capacity(self.pending_dir_scans.len());
        let mut rebuilt = false;
        for (dir, mut task) in self.pending_dir_scans.drain(..) {
            match task.try_take() {
                Some(Ok(entries)) => {
                    self.dir_cache.insert(dir, entries);
                    rebuilt = true;
                    changed = true;
                }
                Some(Err(_)) => {}
                None => still_scanning.push((dir, task)),
            }
        }
        self.pending_dir_scans = still_scanning;
        if rebuilt {
            self.rebuild_explorer_rows();
        }

        changed
    }

    /// Returns breadcrumbs path segments for the active tab relative to `workspace_root`.
    #[must_use]
    pub fn active_breadcrumbs(&self) -> Vec<String> {
        let Some(info) = self.active_buffer_info() else {
            return Vec::new();
        };
        let Some(path) = info.path else {
            return vec![info.name];
        };
        let rel = path.strip_prefix(&self.workspace_root).unwrap_or(&path);
        rel.components()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect()
    }

    /// Returns clickable breadcrumb entries `(label, Option<directory_path>)` for the active file.
    /// Parent folder segments carry `Some(dir_path)` so clicking reveals that folder in Explorer.
    #[must_use]
    pub fn active_breadcrumb_entries(&self) -> Vec<(String, Option<PathBuf>)> {
        let Some(info) = self.active_buffer_info() else {
            return Vec::new();
        };
        let Some(path) = info.path else {
            return vec![(info.name, None)];
        };
        let (base, rel) = match path.strip_prefix(&self.workspace_root) {
            Ok(r) => (self.workspace_root.clone(), r),
            Err(_) => (PathBuf::new(), path.as_path()),
        };
        let parts: Vec<String> = rel
            .components()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect();
        let mut out = Vec::with_capacity(parts.len());
        let mut accum = base;
        for (idx, part) in parts.iter().enumerate() {
            accum = accum.join(part);
            let is_dir = idx + 1 < parts.len();
            out.push((part.clone(), is_dir.then(|| accum.clone())));
        }
        out
    }

    /// Opens the Explorer sidebar and expands all ancestor directories down to `dir`.
    pub fn reveal_dir_in_explorer(&mut self, dir: &Path) {
        self.layout.active_activity = ActivityView::Explorer;
        self.layout.sidebar_visible = true;
        if let Ok(rel) = dir.strip_prefix(&self.workspace_root) {
            let mut accum = self.workspace_root.clone();
            self.expanded_dirs.insert(accum.clone());
            for comp in rel.components() {
                accum = accum.join(comp);
                self.expanded_dirs.insert(accum.clone());
            }
        } else {
            self.expanded_dirs.insert(dir.to_path_buf());
        }
        self.rebuild_explorer_rows();
    }

    /// Saves `self.settings` atomically to `self.settings_path`.
    pub fn save_settings(&mut self) {
        self.settings.font_size = self.layout.editor_font_size.clamp(10.0, 28.0);
        self.settings.theme = match self.theme.kind {
            ThemeKind::DarkModern => "dark".to_owned(),
            ThemeKind::LightModern => "light".to_owned(),
        };
        if let Err(err) = self.settings.save_to_path(&self.settings_path) {
            self.status_message = err;
        }
    }

    /// Toggles visual word wrap (`Alt+Z`) and persists to `settings.toml`.
    /// Note: automatically disabled on `>64 MiB` disk-paged buffers to preserve `O(1)` scroll math.
    pub fn toggle_word_wrap(&mut self) {
        self.settings.word_wrap = !self.settings.word_wrap;
        self.save_settings();
        if self.settings.word_wrap && !self.is_word_wrap_active_for_current_tab() {
            self.status_message =
                "Word wrap enabled (auto-disabled for >64 MiB paged files)".to_owned();
        } else {
            self.status_message = if self.settings.word_wrap {
                "Word wrap: ON".to_owned()
            } else {
                "Word wrap: OFF".to_owned()
            };
        }
    }

    /// Returns `true` if word wrap should be applied to the active tab (always `false` for `>64 MiB` paged files).
    #[must_use]
    pub fn is_word_wrap_active_for_current_tab(&self) -> bool {
        if !self.settings.word_wrap {
            return false;
        }
        let Some(tab) = self.active_tab() else {
            return false;
        };
        !self.kernel.is_file_backed(tab.buffer_id).unwrap_or(false)
    }

    /// Explicitly trusts the active workspace and starts the configured LSP server for the active file
    /// (falling back to `settings.lsp_rust_server`).
    pub fn trust_and_start_lsp(&mut self) {
        if !self.settings.lsp_enabled {
            self.status_message = "LSP is disabled in Settings (Ctrl+,)".to_owned();
            return;
        }
        let ext = self
            .active_buffer_info()
            .and_then(|i| i.path)
            .and_then(|p| p.extension().and_then(|e| e.to_str()).map(str::to_owned))
            .unwrap_or_else(|| "rs".to_owned());
        let cmd = self
            .settings
            .lsp_command_for_extension(&ext)
            .unwrap_or(self.settings.lsp_rust_server.as_str())
            .to_owned();
        let root = self.workspace_root.clone();
        match self.lsp.trust_and_start(&mut self.kernel, &root, &cmd) {
            Ok(()) => {
                self.status_message = format!("LSP started: {cmd}");
                self.sync_all_open_buffers_to_lsp();
            }
            Err(err) => {
                self.status_message = format!("LSP: {err}");
            }
        }
    }

    /// Stops any active workspace LSP server cleanly and revokes workspace trust.
    pub fn stop_lsp(&mut self) {
        self.lsp.stop(&mut self.kernel);
        self.status_message = "LSP server stopped".to_owned();
    }

    /// Pushes all open file-backed tabs (<= 64 MiB) to the active LSP server.
    pub fn sync_all_open_buffers_to_lsp(&mut self) {
        let pairs: Vec<(BufferId, PathBuf)> = self
            .tabs
            .iter()
            .filter_map(|t| {
                let path = self.kernel.buffer_info(t.buffer_id).ok()?.path?;
                Some((t.buffer_id, path))
            })
            .collect();
        for (bid, path) in pairs {
            self.lsp.sync_buffer(&mut self.kernel, bid, &path);
        }
    }

    /// Pushes the active tab to the active LSP server if running.
    pub fn sync_active_buffer_to_lsp(&mut self) {
        let Some(tab) = self.active_tab() else {
            return;
        };
        let bid = tab.buffer_id;
        if let Some(path) = self.kernel.buffer_info(bid).ok().and_then(|i| i.path) {
            self.lsp.sync_buffer(&mut self.kernel, bid, &path);
        }
    }

    /// Collects all diagnostic entries across all open tabs, sorted by file -> severity -> line.
    #[must_use]
    pub fn all_diagnostics(&self) -> Vec<lsp_host::DiagnosticEntry> {
        let mut all = Vec::new();
        for tab in &self.tabs {
            let Ok(info) = self.kernel.buffer_info(tab.buffer_id) else {
                continue;
            };
            all.extend(lsp_host::collect_buffer_diagnostics(
                &self.kernel,
                tab.buffer_id,
                &info.name,
                info.path,
            ));
        }
        all
    }

    /// Returns workspace-wide error/warning/info totals for the VS Code status bar pill.
    #[must_use]
    pub fn workspace_diagnostic_counts(&self) -> lsp_host::DiagnosticCounts {
        lsp_host::count_diagnostics(&self.all_diagnostics())
    }

    /// Returns diagnostics for a single buffer.
    #[must_use]
    pub fn diagnostics_for_buffer(&self, id: BufferId) -> Vec<lsp_host::DiagnosticEntry> {
        let Ok(info) = self.kernel.buffer_info(id) else {
            return Vec::new();
        };
        lsp_host::collect_buffer_diagnostics(&self.kernel, id, &info.name, info.path)
    }

    /// Returns diagnostic counts for a single buffer (for tab & Explorer badges).
    #[must_use]
    pub fn buffer_diagnostic_counts(&self, id: BufferId) -> lsp_host::DiagnosticCounts {
        lsp_host::count_diagnostics(&self.diagnostics_for_buffer(id))
    }

    /// Returns diagnostics intersecting `offset` (or on the same line) for hover/caret tooltips.
    #[must_use]
    pub fn diagnostics_at_offset(
        &self,
        id: BufferId,
        offset: usize,
    ) -> Vec<lsp_host::DiagnosticEntry> {
        self.diagnostics_for_buffer(id)
            .into_iter()
            .filter(|d| {
                (offset >= d.byte_range.start && offset <= d.byte_range.end)
                    || (d.byte_range.start == d.byte_range.end && offset == d.byte_range.start)
            })
            .collect()
    }

    /// Formats a human-readable Find match status (`"3 of 14 · Ln X, Col Y"` or `"Ln X, Col Y"`),
    /// using a strict 12 ms wall-clock budget (and 10,000 match cap) so Find never stalls even on
    /// huge files.
    #[must_use]
    pub fn compute_time_budgeted_match_status(
        &self,
        buf_id: BufferId,
        match_offset: usize,
        query: &str,
        case_sensitive: bool,
    ) -> String {
        let loc = self
            .kernel
            .byte_to_pos(buf_id, match_offset, PositionEncoding::Utf8Bytes)
            .map(|p| format!("Ln {}, Col {}", p.line + 1, p.col + 1))
            .unwrap_or_else(|_| format!("byte {match_offset}"));
        if query.is_empty() || self.kernel.is_file_backed(buf_id).unwrap_or(false) {
            return loc;
        }
        let Ok(info) = self.kernel.buffer_info(buf_id) else {
            return loc;
        };
        if info.byte_len == 0 {
            return loc;
        }
        let Ok(bytes) = self.kernel.read_bytes(buf_id, None, 0..info.byte_len) else {
            return loc;
        };
        let deadline = Instant::now() + std::time::Duration::from_millis(12);
        const MAX_COUNT: usize = 10_000;
        let q_bytes = query.as_bytes();
        let q_lower: Vec<u8> = if case_sensitive {
            Vec::new()
        } else {
            q_bytes.iter().map(u8::to_ascii_lowercase).collect()
        };
        let mut total = 0usize;
        let mut current_idx = 0usize;
        let mut pos = 0usize;
        let mut budget_hit = false;
        while pos + q_bytes.len() <= bytes.len() {
            if total.is_multiple_of(128) && Instant::now() >= deadline {
                budget_hit = true;
                break;
            }
            let matched = if case_sensitive {
                &bytes[pos..pos + q_bytes.len()] == q_bytes
            } else {
                bytes[pos..pos + q_bytes.len()]
                    .iter()
                    .zip(&q_lower)
                    .all(|(a, b)| a.to_ascii_lowercase() == *b)
            };
            if matched {
                total += 1;
                if pos == match_offset {
                    current_idx = total;
                }
                if total >= MAX_COUNT {
                    budget_hit = true;
                    break;
                }
                pos += q_bytes.len().max(1);
            } else {
                pos += 1;
            }
        }
        if budget_hit {
            format!("{loc} ({total}+)")
        } else if current_idx > 0 {
            format!("{current_idx} of {total} · {loc}")
        } else {
            format!("{total} matches · {loc}")
        }
    }

    /// Selects a panel tab and ensures the bottom panel is visible.
    pub fn show_panel_tab(&mut self, tab: PanelTab) {
        self.layout.panel_tab = tab;
        if self.layout.breakpoint == layout::Breakpoint::Compact {
            self.layout.overlay = OverlayKind::PanelDrawer;
            self.layout.focus = if tab == PanelTab::Terminal {
                FocusTarget::TerminalInput
            } else {
                FocusTarget::Panel
            };
        } else {
            self.layout.panel_visible = true;
            if tab == PanelTab::Terminal {
                self.layout.focus = FocusTarget::TerminalInput;
            }
        }
    }

    /// Toggles the integrated Terminal bottom panel (`Ctrl+\``).
    ///
    /// If the Terminal tab is already open and focused, hides the bottom panel and returns
    /// focus to the editor; otherwise opens directly to `PanelTab::Terminal` and focuses input.
    pub fn toggle_terminal(&mut self) {
        let terminal_open = if self.layout.breakpoint == layout::Breakpoint::Compact {
            self.layout.overlay == OverlayKind::PanelDrawer
                && self.layout.panel_tab == PanelTab::Terminal
        } else {
            self.layout.panel_visible && self.layout.panel_tab == PanelTab::Terminal
        };
        if terminal_open && self.layout.focus == FocusTarget::TerminalInput {
            if self.layout.breakpoint == layout::Breakpoint::Compact {
                self.layout.dismiss_overlay();
            } else {
                self.layout.panel_visible = false;
                self.layout.focus = FocusTarget::Editor;
            }
        } else {
            self.show_panel_tab(PanelTab::Terminal);
        }
    }

    /// Activity Bar click helper.
    pub fn click_activity(&mut self, view: ActivityView) {
        self.layout.select_activity(view);
        if view == ActivityView::Problems {
            self.show_panel_tab(PanelTab::Problems);
        }
    }
}

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn fuzzy_subseq(needle: &str, haystack: &str) -> bool {
    let mut chars = needle.chars();
    let Some(mut cur) = chars.next() else {
        return true;
    };
    for h in haystack.chars() {
        if h == cur {
            if let Some(next) = chars.next() {
                cur = next;
            } else {
                return true;
            }
        }
    }
    false
}

impl Drop for Workbench {
    fn drop(&mut self) {
        // Ensure any spawned LSP server receives shutdown/exit/kill cleanly on exit.
        self.lsp.stop(&mut self.kernel);
    }
}

/// Zero-dependency Git branch reader supporting standard `.git/HEAD`, worktrees & submodules
/// (`.git` file with `gitdir:` prefix, relative or absolute), detached HEAD (7-char SHA),
/// and nested subdirectories (walks up to 16 parents).
#[must_use]
pub fn resolve_git_branch(start_dir: &Path) -> Option<String> {
    let mut current = if start_dir.is_file() {
        start_dir.parent()?.to_path_buf()
    } else {
        start_dir.to_path_buf()
    };

    for _ in 0..16 {
        let dot_git = current.join(".git");
        if dot_git.is_dir() {
            return parse_git_head_file(&dot_git.join("HEAD"));
        }
        if dot_git.is_file()
            && let Ok(content) = std::fs::read_to_string(&dot_git)
            && let Some(first_line) = content.lines().next()
            && let Some(raw_dir) = first_line.trim().strip_prefix("gitdir:")
        {
            let target = PathBuf::from(raw_dir.trim());
            let git_dir = if target.is_absolute() {
                target
            } else {
                current.join(target)
            };
            return parse_git_head_file(&git_dir.join("HEAD"));
        }
        if !current.pop() {
            break;
        }
    }
    None
}

fn parse_git_head_file(head_path: &Path) -> Option<String> {
    let raw = std::fs::read_to_string(head_path).ok()?;
    let line = raw.lines().next()?.trim();
    if let Some(branch) = line.strip_prefix("ref: refs/heads/") {
        let b = branch.trim();
        return (!b.is_empty()).then(|| b.to_owned());
    }
    if let Some(tag_or_ref) = line.strip_prefix("ref: refs/") {
        let r = tag_or_ref.trim();
        return (!r.is_empty()).then(|| r.to_owned());
    }
    // Detached HEAD: 40-char (or 64-char SHA-256) hex object ID -> 7-char short hash
    if line.len() >= 7 && line.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Some(line[..7].to_owned());
    }
    None
}

/// Finds a matching `()`, `[]`, or `{}` bracket pair around `caret` inside a bounded
/// byte slice `window_bytes` starting at document offset `window_start`.
#[must_use]
pub fn find_matching_bracket_in_window(
    window_bytes: &[u8],
    window_start: usize,
    caret: usize,
) -> Option<(usize, usize)> {
    let rel = caret.checked_sub(window_start)?;
    let probe = |idx: usize| -> Option<(usize, u8, u8, bool)> {
        let b = *window_bytes.get(idx)?;
        match b {
            b'(' => Some((idx, b'(', b')', true)),
            b'[' => Some((idx, b'[', b']', true)),
            b'{' => Some((idx, b'{', b'}', true)),
            b')' => Some((idx, b')', b'(', false)),
            b']' => Some((idx, b']', b'[', false)),
            b'}' => Some((idx, b'}', b'{', false)),
            _ => None,
        }
    };
    let (start_idx, open_b, close_b, forward) =
        probe(rel).or_else(|| rel.checked_sub(1).and_then(probe))?;

    let mut depth = 0usize;
    if forward {
        for (i, &b) in window_bytes.iter().enumerate().skip(start_idx) {
            if b == open_b {
                depth += 1;
            } else if b == close_b {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return Some((window_start + start_idx, window_start + i));
                }
            }
        }
    } else {
        for i in (0..=start_idx).rev() {
            let b = window_bytes[i];
            if b == open_b {
                depth += 1;
            } else if b == close_b {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return Some((window_start + i, window_start + start_idx));
                }
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::editor_state::{ByteLruCache, ShapeCacheKey, cap_line_for_shaping};
    use crate::layout::Breakpoint;
    use std::time::Duration;

    #[test]
    fn test_breakpoint_hysteresis_and_overlay_dismissal() {
        let mut layout = WorkbenchLayout::new(1000.0, 700.0);
        assert_eq!(layout.breakpoint, Breakpoint::Medium);

        // Enter Compact at < 720
        layout.resize(710.0, 700.0);
        assert_eq!(layout.breakpoint, Breakpoint::Compact);
        // Stay Compact inside 720..=760 hysteresis deadband (no flicker!)
        layout.resize(740.0, 700.0);
        assert_eq!(layout.breakpoint, Breakpoint::Compact);
        // Open Explorer as overlay drawer -> Esc dismiss restores focus to Editor
        layout.toggle_sidebar();
        assert!(layout.is_sidebar_overlay());
        assert_eq!(layout.focus, FocusTarget::Sidebar);
        assert!(layout.dismiss_overlay());
        assert!(!layout.is_sidebar_overlay());
        assert_eq!(layout.focus, FocusTarget::Editor);

        // Exit Compact only above 760
        layout.resize(765.0, 700.0);
        assert_eq!(layout.breakpoint, Breakpoint::Medium);

        // Enter Wide > 1240, stay Wide down to 1200, exit < 1200
        layout.resize(1250.0, 700.0);
        assert_eq!(layout.breakpoint, Breakpoint::Wide);
        layout.resize(1210.0, 700.0);
        assert_eq!(layout.breakpoint, Breakpoint::Wide);
        layout.resize(1190.0, 700.0);
        assert_eq!(layout.breakpoint, Breakpoint::Medium);

        // Snap-to-collapse sidebar below 170 * 0.75
        layout.drag_sidebar_width(100.0);
        assert!(!layout.sidebar_visible);
        layout.drag_sidebar_width(220.0);
        assert!(layout.sidebar_visible);
        assert!((layout.sidebar_width - 220.0).abs() < 0.01);
    }

    #[test]
    fn test_status_bar_priority_and_tab_overflow() {
        let mut layout = WorkbenchLayout::new(360.0, 600.0);
        let items = vec![
            StatusItem {
                id: "file",
                label: "main.rs ●".into(),
                priority: StatusItemPriority::FilenameDirty,
                estimated_width_px: 100.0,
                align_right: false,
            },
            StatusItem {
                id: "cursor",
                label: "Ln 10, Col 4".into(),
                priority: StatusItemPriority::CursorPos,
                estimated_width_px: 100.0,
                align_right: true,
            },
            StatusItem {
                id: "conflict",
                label: "Conflict".into(),
                priority: StatusItemPriority::TrustConflict,
                estimated_width_px: 90.0,
                align_right: false,
            },
            StatusItem {
                id: "encoding",
                label: "Utf8 · Lf".into(),
                priority: StatusItemPriority::EncodingEol,
                estimated_width_px: 120.0,
                align_right: true,
            },
        ];
        let kept = layout.filter_status_items(&items);
        let ids: Vec<&str> = kept.iter().map(|i| i.id).collect();
        assert!(ids.contains(&"file"));
        assert!(ids.contains(&"cursor"));
        assert!(ids.contains(&"conflict"));
        assert!(!ids.contains(&"encoding"), "lowest priority item must drop first");

        // Tab overflow always keeps active tab visible
        layout.resize(400.0, 600.0);
        let widths = [140.0, 140.0, 140.0, 140.0];
        let tab_layout = layout.compute_tab_overflow(&widths, 3, 350.0);
        assert!(tab_layout.visible_indices.contains(&3));
        assert!(!tab_layout.overflow_indices.is_empty());
    }

    #[test]
    fn test_ime_preedit_never_mutates_kernel_and_multi_caret_undo_is_atomic() {
        let dir = tempfile::tempdir().unwrap();
        let mut wb = Workbench::new(dir.path().to_path_buf(), None);
        let id = wb.active_tab().unwrap().buffer_id;

        // Seed two lines
        wb.insert_text("foo\nfoo\n", false);
        let rev_before_ime = wb.kernel.buffer_rev(id).unwrap();
        let dirty_before = wb.kernel.buffer_info(id).unwrap().is_dirty;

        // IME preedit MUST NOT touch Kernel (zero rev bump, zero undo entry)
        wb.set_ime_preedit("にほんご".to_owned(), 6);
        assert_eq!(wb.kernel.buffer_rev(id).unwrap(), rev_before_ime);
        assert_eq!(wb.kernel.buffer_info(id).unwrap().is_dirty, dirty_before);
        assert_eq!(
            wb.active_tab().unwrap().view.preedit.as_ref().unwrap().text,
            "にほんご"
        );
        wb.cancel_ime_preedit();
        assert!(wb.active_tab().unwrap().view.preedit.is_none());
        assert_eq!(wb.kernel.buffer_rev(id).unwrap(), rev_before_ime);

        // Multi-caret edit at offset 0 and offset 4 -> 1 Ctrl+Z undoes BOTH carets!
        wb.active_tab_mut().unwrap().view.set_caret(0);
        wb.active_tab_mut().unwrap().view.add_caret(4);
        wb.insert_text("X", false);
        assert_eq!(
            wb.kernel.read_bytes(id, None, 0..10).unwrap(),
            b"Xfoo\nXfoo\n"
        );
        wb.undo();
        assert_eq!(wb.kernel.read_bytes(id, None, 0..8).unwrap(), b"foo\nfoo\n");
        wb.redo();
        assert_eq!(
            wb.kernel.read_bytes(id, None, 0..10).unwrap(),
            b"Xfoo\nXfoo\n"
        );
    }

    #[test]
    fn test_byte_bounded_shape_cache_minified_cap_and_frame_histogram() {
        let mut cache: ByteLruCache<ShapeCacheKey, String> = ByteLruCache::new(64 * 1024);
        for i in 0..500u32 {
            let line = format!("line {i}");
            let key = ShapeCacheKey::for_line(line.as_bytes(), 0, "Mono", 14.0, "", 4, None);
            cache.insert(key, line, 1024);
        }
        assert!(cache.used_bytes() <= cache.max_bytes());

        // Minified 32 KiB line caps cleanly at <= 8 KiB on UTF-8 boundary
        let long = "🦀".repeat(8_000);
        let (sliced, start) = cap_line_for_shaping(&long, 5);
        assert!(sliced.len() <= crate::theme::metrics::MAX_SHAPE_LINE_BYTES);
        assert!(long.is_char_boundary(start));

        // Frame histogram computes p50/p95/p99 against 8.33 ms budget
        let mut hist = FrameTimeHistogram::new(64);
        for i in 1..=20u64 {
            hist.record(FrameSample {
                shape_us: i * 100,
                layout_us: 200,
                paint_us: 300,
            });
        }
        let st = hist.stats();
        assert_eq!(st.samples, 20);
        assert_eq!(st.over_120hz_count, 0);
        assert!(st.p95_total_us < crate::theme::metrics::TARGET_FRAME_BUDGET_US);
    }

    #[test]
    fn test_workbench_async_open_save_and_dirty_quit_guard() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("demo.txt");
        std::fs::write(&file, "hello").unwrap();

        let mut wb = Workbench::new(dir.path().to_path_buf(), None);
        wb.open_file_async(file.clone());
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            if wb.drain_completions()
                && wb
                    .active_buffer_info()
                    .and_then(|i| i.path)
                    .as_deref()
                    == Some(file.as_path())
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(
            wb.active_buffer_info().and_then(|i| i.path),
            Some(file.clone())
        );

        wb.insert_text("!", false);
        assert!(wb.active_buffer_info().unwrap().is_dirty);

        // First quit emits ConfirmQuit, not QuitApp
        wb.request_quit();
        assert_eq!(
            wb.take_effects(),
            vec![WorkbenchEffect::ConfirmQuit { dirty_count: 1 }]
        );

        // Save async clears dirty cleanly
        wb.save_active_async();
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            if wb.drain_completions() && !wb.active_buffer_info().unwrap().is_dirty {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(!wb.active_buffer_info().unwrap().is_dirty);
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "!hello");

        // Clean quit emits QuitApp directly
        wb.request_quit();
        assert_eq!(wb.take_effects(), vec![WorkbenchEffect::QuitApp]);
    }

    #[test]
    fn test_resolve_git_branch_repo_worktree_and_detached_head() {
        let dir = tempfile::tempdir().unwrap();

        // 1. Standard .git/HEAD branch + nested subdir lookup
        let repo = dir.path().join("repo");
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        std::fs::create_dir_all(repo.join("src/nested")).unwrap();
        std::fs::write(repo.join(".git/HEAD"), "ref: refs/heads/feat/v056\n").unwrap();
        assert_eq!(
            resolve_git_branch(&repo.join("src/nested")).as_deref(),
            Some("feat/v056")
        );

        // 2. Detached HEAD (40-char SHA) -> 7-char short hash
        std::fs::write(
            repo.join(".git/HEAD"),
            "89ac87c1234567890abcdef1234567890abcdef1\n",
        )
        .unwrap();
        assert_eq!(resolve_git_branch(&repo).as_deref(), Some("89ac87c"));

        // 3. Worktree / submodule `.git` file pointing via relative `gitdir:`
        let wt = dir.path().join("worktree");
        let real_gitdir = dir.path().join("real-wt-git");
        std::fs::create_dir_all(&wt).unwrap();
        std::fs::create_dir_all(&real_gitdir).unwrap();
        std::fs::write(real_gitdir.join("HEAD"), "ref: refs/heads/worktree-main\n").unwrap();
        std::fs::write(wt.join(".git"), "gitdir: ../real-wt-git\n").unwrap();
        assert_eq!(resolve_git_branch(&wt).as_deref(), Some("worktree-main"));
    }

    #[test]
    fn test_multi_caret_move_and_duplicate_lines_atomic_undo() {
        let dir = tempfile::tempdir().unwrap();
        let mut wb = Workbench::new(dir.path().to_path_buf(), None);
        wb.insert_text("zero\none\ntwo\nthree\nfour", false);
        let id = wb.active_tab().unwrap().buffer_id;

        // Place two carets: line 1 ("one", offset 5) and line 3 ("three", offset 13)
        wb.active_tab_mut().unwrap().view.selections =
            vec![Selection::caret(5), Selection::caret(13)];
        wb.active_tab_mut().unwrap().view.normalize_selections(100);

        // Move both lines up atomically
        wb.move_active_line(true);
        let text = String::from_utf8(
            wb.kernel
                .read_bytes(id, None, 0..wb.kernel.buffer_info(id).unwrap().byte_len)
                .unwrap(),
        )
        .unwrap();
        assert_eq!(text, "one\nzero\nthree\ntwo\nfour");
        assert_eq!(wb.active_tab().unwrap().view.selections.len(), 2);

        // Single undo must revert BOTH moved lines atomically!
        wb.undo();
        let reverted = String::from_utf8(
            wb.kernel
                .read_bytes(id, None, 0..wb.kernel.buffer_info(id).unwrap().byte_len)
                .unwrap(),
        )
        .unwrap();
        assert_eq!(reverted, "zero\none\ntwo\nthree\nfour");

        // Multi-caret duplicate down + single atomic undo
        wb.active_tab_mut().unwrap().view.selections =
            vec![Selection::caret(5), Selection::caret(13)];
        wb.duplicate_active_lines(false);
        let duped = String::from_utf8(
            wb.kernel
                .read_bytes(id, None, 0..wb.kernel.buffer_info(id).unwrap().byte_len)
                .unwrap(),
        )
        .unwrap();
        assert_eq!(duped, "zero\none\none\ntwo\nthree\nthree\nfour");
        assert_eq!(wb.active_tab().unwrap().view.selections.len(), 2);

        wb.undo();
        let after_dup_undo = String::from_utf8(
            wb.kernel
                .read_bytes(id, None, 0..wb.kernel.buffer_info(id).unwrap().byte_len)
                .unwrap(),
        )
        .unwrap();
        assert_eq!(after_dup_undo, "zero\none\ntwo\nthree\nfour");
    }

    #[test]
    fn test_jump_to_matching_bracket() {
        let dir = tempfile::tempdir().unwrap();
        let mut wb = Workbench::new(dir.path().to_path_buf(), None);
        wb.insert_text("fn f() { let x = (1 + 2); }", false);
        // Caret on `{` at offset 7
        wb.active_tab_mut().unwrap().view.set_caret(7);
        wb.jump_to_matching_bracket();
        assert_eq!(wb.active_tab().unwrap().view.primary().focus, 26);
        // Jump back from `}`
        wb.jump_to_matching_bracket();
        assert_eq!(wb.active_tab().unwrap().view.primary().focus, 7);
    }
}
