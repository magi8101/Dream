//! Sleek, reactive VS Code Modern GPUI workbench shell backed by [`dream_workbench::Workbench`].
//!
//! Features:
//! - Native OS file/folder/save-as pickers (`Ctrl+O`, `Ctrl+Shift+O`, `Ctrl+Shift+S`) via GPUI
//!   `prompt_for_paths` / `prompt_for_new_path` + window drag-and-drop (`ExternalPaths`).
//! - VS Code Quick Open (`Ctrl+P` / centered Titlebar Command Center): fuzzy file search,
//!   `>` switches to Command Palette (`Ctrl+Shift+P`), `:` switches to Go to Line (`Ctrl+G`).
//! - Floating VS Code Find & Replace widget (`Ctrl+F` / `Ctrl+H`) anchored top-right of the editor.
//! - Daily-driver editor ergonomics: smart `Home`/`End`, word jump/delete (`Ctrl+Left/Right/Backspace`),
//!   double-click word select, triple-click & gutter line select, `Ctrl+D` multi-caret next match,
//!   `Ctrl+L` select line, `Ctrl+Shift+K` delete line, `Shift+Alt+Down` duplicate line, `Alt+Up/Down` move line.
//! - Interactive `4 px` resize sashes for Sidebar (`170 px` snap-collapse) & Bottom Panel,
//!   plus draggable right-edge vertical scrollbar and VS Code Empty-Editor Watermark with keycaps.

use crate::editor_canvas::{
    EditorCanvasElement, PaintedLineLayout, SCROLLBAR_WIDTH_PX, scrollbar_geometry,
};
use crate::icons::{Icon, icon_svg, icon_svg_group_hover};
use crate::menubar::{
    MenubarState, activate_selected_menu_item, move_menu_selection, render_menubar_buttons,
    render_menubar_dropdown,
};
use crate::readers::{
    ReaderKind, ReaderViewState, TabViewMode, detect_reader_kind, flip_pdf_page,
    render_reader_pane,
};
use crate::terminal::{ArrowDir, TerminalCanvasElement, TerminalManager};
use crate::theme_bridge::c;
use dream_sdk::async_api::RedrawCoalescer;
use dream_sdk::buffer::Editability;
use dream_sdk::kernel::{BufferId, ConflictResolution, FsEntryKind, PositionEncoding};
use dream_workbench::editor_state::{ByteLruCache, Selection, ShapeCacheKey};
use dream_workbench::layout::{ActivityView, Breakpoint, FocusTarget, OverlayKind, PanelTab};
use dream_workbench::theme::{RgbaColor, ThemeKind, metrics};
use dream_workbench::{Workbench, WorkbenchEffect};
use gpui::{
    App, Bounds, BoxShadow, ClipboardItem, Context, CursorStyle, EntityInputHandler,
    ExternalPaths, FocusHandle, Focusable, FontWeight, KeyBinding, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, PathPromptOptions, Pixels, Point, Render, Role, ScrollDelta,
    ScrollEvent, ShapedLine, SharedString, Task, UTF16Selection, Window, actions, div, point,
    prelude::*, px,
};
use std::collections::HashMap;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;

actions!(
    dream_ui,
    [
        Save,
        SaveAs,
        OpenFile,
        OpenFolder,
        QuickOpen,
        GoToLine,
        NewTab,
        CloseTab,
        NextTab,
        PrevTab,
        Quit,
        Undo,
        Redo,
        Copy,
        Cut,
        Paste,
        SelectAll,
        Find,
        FindInFiles,
        Replace,
        SelectNextOccurrence,
        SelectLine,
        DeleteLine,
        DuplicateLine,
        DuplicateLineUp,
        MoveLineUp,
        MoveLineDown,
        JumpToMatchingBracket,
        ToggleComment,
        Outdent,
        ToggleSidebar,
        TogglePanel,
        ToggleTerminal,
        NewTerminal,
        SplitTerminal,
        SplitEditor,
        TogglePreview,
        ToggleSplitPreview,
        CommandPalette,
        OpenSettings,
        ToggleWordWrap,
        ShowProblems,
        ToggleTheme,
        ZoomIn,
        ZoomOut,
        ZoomReset,
        AllowLargeEdit,
        ToggleTelemetry,
        Escape,
        Backspace,
        WordBackspace,
        Delete,
        WordDelete,
        Enter,
        TabKey,
        Left,
        Right,
        WordLeft,
        WordRight,
        SelectWordLeft,
        SelectWordRight,
        Up,
        Down,
        SelectLeft,
        SelectRight,
        SelectUp,
        SelectDown,
        Home,
        End,
        SelectHome,
        SelectEnd,
        DocStart,
        DocEnd,
        PageUp,
        PageDown,
    ]
);

/// Target for right-click context menus on Tabs and Explorer rows.
#[derive(Debug, Clone)]
enum ContextMenuTarget {
    Tab(usize),
    Explorer { path: PathBuf, is_dir: bool },
}

/// Active floating right-click context menu anchored at cursor `(x, y)`.
#[derive(Debug, Clone)]
struct ContextMenuState {
    x: f32,
    y: f32,
    target: ContextMenuTarget,
}

/// Active interactive drag target (resize sashes or editor scrollbar thumb).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DragTarget {
    SidebarSash,
    PanelSash,
    SplitDivider,
    EditorScrollbar,
}

/// Registers VS Code-standard desktop keybindings on the GPUI [`App`].
pub fn register_keybindings(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("ctrl-s", Save, None),
        KeyBinding::new("cmd-s", Save, None),
        KeyBinding::new("ctrl-shift-s", SaveAs, None),
        KeyBinding::new("cmd-shift-s", SaveAs, None),
        KeyBinding::new("ctrl-o", OpenFile, None),
        KeyBinding::new("cmd-o", OpenFile, None),
        KeyBinding::new("ctrl-shift-o", OpenFolder, None),
        KeyBinding::new("cmd-shift-o", OpenFolder, None),
        KeyBinding::new("ctrl-p", QuickOpen, None),
        KeyBinding::new("cmd-p", QuickOpen, None),
        KeyBinding::new("ctrl-g", GoToLine, None),
        KeyBinding::new("cmd-g", GoToLine, None),
        KeyBinding::new("ctrl-n", NewTab, None),
        KeyBinding::new("cmd-n", NewTab, None),
        KeyBinding::new("ctrl-w", CloseTab, None),
        KeyBinding::new("cmd-w", CloseTab, None),
        KeyBinding::new("ctrl-tab", NextTab, None),
        KeyBinding::new("ctrl-pagedown", NextTab, None),
        KeyBinding::new("cmd-alt-right", NextTab, None),
        KeyBinding::new("ctrl-shift-tab", PrevTab, None),
        KeyBinding::new("ctrl-pageup", PrevTab, None),
        KeyBinding::new("cmd-alt-left", PrevTab, None),
        KeyBinding::new("ctrl-q", Quit, None),
        KeyBinding::new("cmd-q", Quit, None),
        KeyBinding::new("ctrl-z", Undo, None),
        KeyBinding::new("cmd-z", Undo, None),
        KeyBinding::new("ctrl-y", Redo, None),
        KeyBinding::new("ctrl-shift-z", Redo, None),
        KeyBinding::new("cmd-shift-z", Redo, None),
        KeyBinding::new("ctrl-c", Copy, None),
        KeyBinding::new("cmd-c", Copy, None),
        KeyBinding::new("ctrl-x", Cut, None),
        KeyBinding::new("cmd-x", Cut, None),
        KeyBinding::new("ctrl-v", Paste, None),
        KeyBinding::new("cmd-v", Paste, None),
        KeyBinding::new("ctrl-a", SelectAll, None),
        KeyBinding::new("cmd-a", SelectAll, None),
        KeyBinding::new("ctrl-f", Find, None),
        KeyBinding::new("cmd-f", Find, None),
        KeyBinding::new("ctrl-shift-f", FindInFiles, None),
        KeyBinding::new("cmd-shift-f", FindInFiles, None),
        KeyBinding::new("ctrl-h", Replace, None),
        KeyBinding::new("cmd-alt-f", Replace, None),
        KeyBinding::new("ctrl-d", SelectNextOccurrence, None),
        KeyBinding::new("cmd-d", SelectNextOccurrence, None),
        KeyBinding::new("ctrl-l", SelectLine, None),
        KeyBinding::new("cmd-l", SelectLine, None),
        KeyBinding::new("ctrl-shift-k", DeleteLine, None),
        KeyBinding::new("cmd-shift-k", DeleteLine, None),
        KeyBinding::new("shift-alt-down", DuplicateLine, None),
        KeyBinding::new("shift-alt-up", DuplicateLineUp, None),
        KeyBinding::new("alt-up", MoveLineUp, None),
        KeyBinding::new("alt-down", MoveLineDown, None),
        KeyBinding::new("ctrl-shift-\\", JumpToMatchingBracket, None),
        KeyBinding::new("cmd-shift-\\", JumpToMatchingBracket, None),
        KeyBinding::new("ctrl-/", ToggleComment, None),
        KeyBinding::new("cmd-/", ToggleComment, None),
        KeyBinding::new("shift-tab", Outdent, None),
        KeyBinding::new("ctrl-b", ToggleSidebar, None),
        KeyBinding::new("cmd-b", ToggleSidebar, None),
        KeyBinding::new("ctrl-j", TogglePanel, None),
        KeyBinding::new("cmd-j", TogglePanel, None),
        KeyBinding::new("ctrl-`", ToggleTerminal, None),
        KeyBinding::new("cmd-`", ToggleTerminal, None),
        KeyBinding::new("ctrl-shift-`", NewTerminal, None),
        KeyBinding::new("cmd-shift-`", NewTerminal, None),
        KeyBinding::new("ctrl-shift-5", SplitTerminal, None),
        KeyBinding::new("cmd-shift-5", SplitTerminal, None),
        KeyBinding::new("ctrl-\\", SplitEditor, None),
        KeyBinding::new("cmd-\\", SplitEditor, None),
        KeyBinding::new("ctrl-shift-v", TogglePreview, None),
        KeyBinding::new("cmd-shift-v", TogglePreview, None),
        KeyBinding::new("ctrl-alt-v", ToggleSplitPreview, None),
        KeyBinding::new("cmd-alt-v", ToggleSplitPreview, None),
        KeyBinding::new("ctrl-shift-p", CommandPalette, None),
        KeyBinding::new("cmd-shift-p", CommandPalette, None),
        KeyBinding::new("ctrl-,", OpenSettings, None),
        KeyBinding::new("cmd-,", OpenSettings, None),
        KeyBinding::new("alt-z", ToggleWordWrap, None),
        KeyBinding::new("ctrl-shift-m", ShowProblems, None),
        KeyBinding::new("cmd-shift-m", ShowProblems, None),
        KeyBinding::new("ctrl-alt-t", ToggleTheme, None),
        KeyBinding::new("cmd-alt-t", ToggleTheme, None),
        KeyBinding::new("ctrl-=", ZoomIn, None),
        KeyBinding::new("cmd-=", ZoomIn, None),
        KeyBinding::new("ctrl--", ZoomOut, None),
        KeyBinding::new("cmd--", ZoomOut, None),
        KeyBinding::new("ctrl-0", ZoomReset, None),
        KeyBinding::new("cmd-0", ZoomReset, None),
        KeyBinding::new("f5", AllowLargeEdit, None),
        KeyBinding::new("f12", ToggleTelemetry, None),
        KeyBinding::new("escape", Escape, None),
        KeyBinding::new("backspace", Backspace, None),
        KeyBinding::new("ctrl-backspace", WordBackspace, None),
        KeyBinding::new("alt-backspace", WordBackspace, None),
        KeyBinding::new("delete", Delete, None),
        KeyBinding::new("ctrl-delete", WordDelete, None),
        KeyBinding::new("alt-delete", WordDelete, None),
        KeyBinding::new("enter", Enter, None),
        KeyBinding::new("tab", TabKey, None),
        KeyBinding::new("left", Left, None),
        KeyBinding::new("right", Right, None),
        KeyBinding::new("ctrl-left", WordLeft, None),
        KeyBinding::new("alt-left", WordLeft, None),
        KeyBinding::new("ctrl-right", WordRight, None),
        KeyBinding::new("alt-right", WordRight, None),
        KeyBinding::new("ctrl-shift-left", SelectWordLeft, None),
        KeyBinding::new("alt-shift-left", SelectWordLeft, None),
        KeyBinding::new("ctrl-shift-right", SelectWordRight, None),
        KeyBinding::new("alt-shift-right", SelectWordRight, None),
        KeyBinding::new("up", Up, None),
        KeyBinding::new("down", Down, None),
        KeyBinding::new("shift-left", SelectLeft, None),
        KeyBinding::new("shift-right", SelectRight, None),
        KeyBinding::new("shift-up", SelectUp, None),
        KeyBinding::new("shift-down", SelectDown, None),
        KeyBinding::new("home", Home, None),
        KeyBinding::new("cmd-left", Home, None),
        KeyBinding::new("end", End, None),
        KeyBinding::new("cmd-right", End, None),
        KeyBinding::new("shift-home", SelectHome, None),
        KeyBinding::new("cmd-shift-left", SelectHome, None),
        KeyBinding::new("shift-end", SelectEnd, None),
        KeyBinding::new("cmd-shift-right", SelectEnd, None),
        KeyBinding::new("ctrl-home", DocStart, None),
        KeyBinding::new("cmd-up", DocStart, None),
        KeyBinding::new("ctrl-end", DocEnd, None),
        KeyBinding::new("cmd-down", DocEnd, None),
        KeyBinding::new("pageup", PageUp, None),
        KeyBinding::new("pagedown", PageDown, None),
    ]);
}

/// Color-coded file-extension badge `(label, accent_color)` for VS Code-style tabs & Explorer.
fn file_badge(name: &str) -> (&'static str, RgbaColor) {
    let ext = Path::new(name)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    match ext.as_str() {
        "rs" => ("RS", RgbaColor::rgb(0xDE935F)),
        "toml" => ("TM", RgbaColor::rgb(0x9C9C9C)),
        "md" | "mdx" | "markdown" => ("MD", RgbaColor::rgb(0x519ABA)),
        "csv" | "tsv" => ("TB", RgbaColor::rgb(0x4EC9B0)),
        "pdf" => ("PD", RgbaColor::rgb(0xF14C4C)),
        "png" | "jpg" | "jpeg" | "webp" | "gif" | "bmp" => ("IM", RgbaColor::rgb(0xC586C0)),
        "json" | "jsonc" => ("{}", RgbaColor::rgb(0xCBCB41)),
        "ts" | "tsx" => ("TS", RgbaColor::rgb(0x3178C6)),
        "js" | "jsx" | "mjs" => ("JS", RgbaColor::rgb(0xF1E05A)),
        "py" => ("PY", RgbaColor::rgb(0x3572A5)),
        "c" | "h" | "cpp" | "hpp" => ("C+", RgbaColor::rgb(0x5555FF)),
        "sh" | "bash" | "zsh" => ("SH", RgbaColor::rgb(0x89E051)),
        "css" | "scss" => ("CS", RgbaColor::rgb(0x563D7C)),
        "html" | "htm" => ("HT", RgbaColor::rgb(0xE34C26)),
        "yml" | "yaml" => ("YM", RgbaColor::rgb(0xCB171E)),
        "lock" => ("LK", RgbaColor::rgb(0x6E7681)),
        "txt" | "log" => ("TX", RgbaColor::rgb(0x8E95A0)),
        _ => ("··", RgbaColor::rgb(0x7A828E)),
    }
}

/// Subtle floating elevation shadow matching VS Code Modern overlays & Find widget.
pub(crate) fn floating_shadow() -> Vec<BoxShadow> {
    vec![BoxShadow {
        color: c(RgbaColor::rgba(0x00000077)).into(),
        offset: point(px(0.0), px(8.0)),
        blur_radius: px(20.0),
        spread_radius: px(0.0),
        inset: false,
    }]
}

/// Renders VS Code-style keyboard keycap pills for a shortcut string like `"Ctrl+Shift+P"`.
fn render_keycaps(shortcut: &str, theme: dream_workbench::theme::DreamTheme) -> gpui::Div {
    let mut row = div().flex().items_center().gap(px(3.0));
    if shortcut.is_empty() {
        return row;
    }
    for part in shortcut.split('+') {
        row = row.child(
            div()
                .px(px(5.0))
                .py(px(1.0))
                .rounded(px(3.0))
                .bg(c(theme.input_background))
                .border_1()
                .border_color(c(theme.input_border))
                .text_size(px(10.0))
                .text_color(c(theme.description_foreground))
                .child(part.to_owned()),
        );
    }
    row
}

/// Inline prompt shown at the top of the Explorer sidebar for file/folder management.
#[derive(Debug, Clone)]
pub enum ExplorerPromptKind {
    NewFile(PathBuf),
    NewFolder(PathBuf),
    Rename(PathBuf),
    DeleteConfirm(PathBuf),
}

#[derive(Debug, Clone)]
pub struct ExplorerPromptState {
    pub kind: ExplorerPromptKind,
    pub input: String,
}

/// Root GPUI view wrapping [`Workbench`].
pub struct DreamApp {
    pub workbench: Workbench,
    pub focus_handle: FocusHandle,
    pub redraw_coalescer: RedrawCoalescer,
    pub shape_cache: ByteLruCache<ShapeCacheKey, Arc<ShapedLine>>,
    pub painted_lines: Vec<PaintedLineLayout>,
    pub last_editor_bounds: Option<Bounds<Pixels>>,
    pub last_visible_rows: usize,
    pub last_gutter_width_px: f32,
    pub last_first_visible_byte: usize,
    scrollbar_grab_offset_px: f32,
    hovering_scrollbar: bool,
    pub is_selecting: bool,
    drag_target: Option<DragTarget>,
    toast: Option<(String, bool)>,
    context_menu: Option<ContextMenuState>,
    pub explorer_prompt: Option<ExplorerPromptState>,
    pub find_query_selected_all: bool,
    pub replace_text_selected_all: bool,
    session_path: Option<PathBuf>,
    pub reader_states: HashMap<BufferId, ReaderViewState>,
    pub split_ratio: f32,
    pub split_editor_buffer: Option<BufferId>,
    pub split_editor_active_right: bool,
    pub split_editor_scroll: usize,
    split_editor_scroll_accum: f32,
    pub panel_maximized: bool,
    pub menubar: MenubarState,
    pub terminal: TerminalManager,
    editor_scroll_accum: f32,
    explorer_scroll_accum: f32,
    pub wake_count: usize,
    pub hovered_editor_line: Option<usize>,
    _wake_task: Task<()>,
}

impl DreamApp {
    /// Creates a new `DreamApp` anchored at `workspace_root` with the zero-polling
    /// `RedrawCoalescer -> bounded(1) -> cx.notify()` foreground wake bridge.
    pub fn new(workspace_root: PathBuf, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let (tx, rx) = async_channel::bounded::<()>(1);
        let coalescer = RedrawCoalescer::new(move || {
            let _ = tx.try_send(());
        });
        let terminal = TerminalManager::new(workspace_root.clone(), Arc::new(coalescer.clone()));
        let workbench = Workbench::new(workspace_root, Some(coalescer.clone()));
        let focus_handle = cx.focus_handle();
        window.focus(&focus_handle, cx);

        cx.observe_window_activation(window, |this, window, cx| {
            if window.is_window_active() {
                window.focus(&this.focus_handle, cx);
                cx.notify();
            }
        })
        .detach();

        let wake_task = cx.spawn(async move |this, cx| {
            while rx.recv().await.is_ok() {
                let alive = this
                    .update(cx, |app, cx| {
                        app.redraw_coalescer.begin_frame();
                        app.wake_count = app.wake_count.saturating_add(1);
                        let wb_changed = app.workbench.drain_completions();
                        let term_changed = app.terminal.drain_events();
                        if wb_changed {
                            app.process_effects(cx);
                        }
                        if wb_changed || term_changed {
                            cx.notify();
                        }
                    })
                    .is_ok();
                if !alive {
                    break;
                }
            }
        });

        Self {
            workbench,
            focus_handle,
            redraw_coalescer: coalescer,
            shape_cache: ByteLruCache::with_default_budget(),
            painted_lines: Vec::new(),
            last_editor_bounds: None,
            last_visible_rows: 30,
            last_gutter_width_px: 52.0,
            last_first_visible_byte: 0,
            scrollbar_grab_offset_px: 14.0,
            hovering_scrollbar: false,
            is_selecting: false,
            drag_target: None,
            toast: None,
            context_menu: None,
            explorer_prompt: None,
            find_query_selected_all: false,
            replace_text_selected_all: false,
            session_path: None,
            reader_states: HashMap::new(),
            split_ratio: 0.5,
            split_editor_buffer: None,
            split_editor_active_right: false,
            split_editor_scroll: 0,
            split_editor_scroll_accum: 0.0,
            panel_maximized: false,
            menubar: MenubarState::default(),
            terminal,
            editor_scroll_accum: 0.0,
            explorer_scroll_accum: 0.0,
            wake_count: 0,
            hovered_editor_line: None,
            _wake_task: wake_task,
        }
    }

    pub fn reader_state(&self, id: BufferId) -> Option<&ReaderViewState> {
        self.reader_states.get(&id)
    }

    pub fn reader_state_mut(&mut self, id: BufferId) -> &mut ReaderViewState {
        self.reader_states.entry(id).or_default()
    }

    pub fn reader_scroll_row(&self, id: BufferId) -> usize {
        self.reader_states
            .get(&id)
            .map(|s| s.scroll_row)
            .unwrap_or(0)
    }

    /// Detects the native pure-Rust reader for the active buffer, if any.
    pub fn active_reader_kind(&self) -> Option<ReaderKind> {
        let info = self.workbench.active_buffer_info()?;
        detect_reader_kind(info.path.as_deref(), &info.name, info.editability)
    }

    /// Returns `(active_buffer_id, detected_reader_kind, active_view_mode)`, lazily
    /// initializing per-buffer reader state so PDFs, CSVs, images, and binaries open
    /// directly in their native reader while Markdown/JSON/TOML default to Editor.
    pub fn active_view_mode(&mut self) -> (Option<BufferId>, Option<ReaderKind>, TabViewMode) {
        let Some(tab) = self.workbench.active_tab() else {
            return (None, None, TabViewMode::Editor);
        };
        let buf_id = tab.buffer_id;
        let kind = self.active_reader_kind();
        let mode = self
            .reader_states
            .entry(buf_id)
            .or_insert_with(|| ReaderViewState::for_kind(kind))
            .mode;
        (Some(buf_id), kind, mode)
    }

    fn prune_reader_states(&mut self) {
        let open_ids: Vec<BufferId> = self.workbench.tabs.iter().map(|t| t.buffer_id).collect();
        self.reader_states.retain(|id, _| open_ids.contains(id));
        if let Some(sec_id) = self.split_editor_buffer
            && !open_ids.contains(&sec_id)
        {
            self.split_editor_buffer = None;
            self.split_editor_active_right = false;
        }
    }

    pub fn prune_reader_states_pub(&mut self) {
        self.prune_reader_states();
    }

    pub fn show_toast(&mut self, message: String, is_error: bool) {
        self.toast = Some((message, is_error));
    }

    /// Enables persistent theme/layout/tab session restore & save at `path`.
    pub fn enable_session_persistence(&mut self, path: PathBuf, reopen_files: bool) {
        self.workbench.restore_session(&path, reopen_files);
        self.session_path = Some(path);
    }

    /// Commits the active inline Explorer prompt (`NewFile`, `NewFolder`, `Rename`, `DeleteConfirm`).
    pub fn commit_explorer_prompt(&mut self) {
        let Some(prompt) = self.explorer_prompt.take() else {
            return;
        };
        let res: Result<String, String> = match prompt.kind {
            ExplorerPromptKind::NewFile(dir) => self
                .workbench
                .explorer_create_file(&dir, &prompt.input)
                .map(|p| format!("Created {}", p.file_name().and_then(|n| n.to_str()).unwrap_or("file"))),
            ExplorerPromptKind::NewFolder(dir) => self
                .workbench
                .explorer_create_folder(&dir, &prompt.input)
                .map(|p| format!("Created folder {}", p.file_name().and_then(|n| n.to_str()).unwrap_or("folder"))),
            ExplorerPromptKind::Rename(old) => self
                .workbench
                .explorer_rename_path(&old, &prompt.input)
                .map(|p| format!("Renamed to {}", p.file_name().and_then(|n| n.to_str()).unwrap_or("item"))),
            ExplorerPromptKind::DeleteConfirm(target) => {
                let name = target
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("item")
                    .to_owned();
                self.workbench
                    .explorer_delete_path(&target)
                    .map(|()| format!("Deleted {name}"))
            }
        };
        match res {
            Ok(msg) => self.show_toast(msg, false),
            Err(err) => self.show_toast(err, true),
        }
        self.workbench.layout.focus = FocusTarget::Editor;
    }

    pub fn toggle_active_preview_mode(&mut self) {
        let (Some(buf_id), _kind, cur_mode) = self.active_view_mode() else {
            return;
        };
        let next = if cur_mode == TabViewMode::Preview {
            TabViewMode::Editor
        } else {
            TabViewMode::Preview
        };
        self.reader_state_mut(buf_id).mode = next;
    }

    pub fn toggle_active_split_preview_mode(&mut self) {
        let (Some(buf_id), kind, cur_mode) = self.active_view_mode() else {
            return;
        };
        let supports_split = kind.is_some_and(ReaderKind::supports_split);
        let next = if !supports_split {
            if cur_mode == TabViewMode::Preview {
                TabViewMode::Editor
            } else {
                TabViewMode::Preview
            }
        } else if cur_mode == TabViewMode::SplitPreview {
            TabViewMode::Editor
        } else {
            TabViewMode::SplitPreview
        };
        self.reader_state_mut(buf_id).mode = next;
    }

    pub fn is_dragging_scrollbar(&self) -> bool {
        self.drag_target == Some(DragTarget::EditorScrollbar)
    }

    pub fn is_hovering_scrollbar(&self) -> bool {
        self.hovering_scrollbar
    }

    fn sync_caret_scroll(&mut self) {
        let rows = self.last_visible_rows.max(1);
        self.workbench.ensure_caret_visible(rows);
    }

    fn current_scrollbar_geometry(&self) -> Option<(f32, f32, f32)> {
        let bounds = self.last_editor_bounds?;
        let track_h = f32::from(bounds.size.height);
        let info = self.workbench.active_buffer_info()?;
        let scroll_line = self.workbench.active_tab()?.view.scroll_line;
        let vis_rows = self.last_visible_rows.max(1);
        let (thumb_top, thumb_h) = scrollbar_geometry(
            track_h,
            info.line_count.max(1),
            vis_rows,
            scroll_line,
            self.last_first_visible_byte,
            info.byte_len,
            info.line_count_exact,
        )?;
        Some((track_h, thumb_top, thumb_h))
    }

    fn scrub_scrollbar_to_y(&mut self, y: Pixels) {
        let Some(bounds) = self.last_editor_bounds else {
            return;
        };
        let Some(info) = self.workbench.active_buffer_info() else {
            return;
        };
        let Some((track_h, _thumb_top, thumb_h)) = self.current_scrollbar_geometry() else {
            return;
        };
        let usable = f64::from((track_h - thumb_h).max(1.0));
        let rel_top = f64::from(f32::from(y) - f32::from(bounds.top()) - self.scrollbar_grab_offset_px);
        let frac = (rel_top / usable).clamp(0.0, 1.0);

        if info.line_count_exact {
            let max_scroll = info.line_count.saturating_sub(self.last_visible_rows.max(1));
            if let Some(tab) = self.workbench.active_tab_mut() {
                tab.view.scroll_line = (frac * max_scroll as f64).round() as usize;
            }
        } else if let Some(buf_id) = self.workbench.active_tab().map(|t| t.buffer_id) {
            let target_byte = if info.byte_len == 0 {
                0
            } else {
                ((frac * info.byte_len.saturating_sub(1) as f64).round() as usize)
                    .min(info.byte_len.saturating_sub(1))
            };
            if let Ok(pos) =
                self.workbench
                    .kernel
                    .byte_to_pos(buf_id, target_byte, PositionEncoding::Utf8Bytes)
                && let Some(tab) = self.workbench.active_tab_mut()
            {
                tab.view.scroll_line = pos.line as usize;
                self.last_first_visible_byte = target_byte;
            }
        }
    }

    fn open_native_file_picker(&mut self, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some("Open File".into()),
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await {
                let _ = this.update(cx, |app, cx| {
                    for p in paths {
                        if p.is_dir() {
                            app.workbench.set_workspace_root(p);
                        } else {
                            app.workbench.open_file_async(p);
                        }
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn open_native_folder_picker(&mut self, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Open Folder".into()),
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(mut paths))) = rx.await
                && let Some(dir) = paths.pop()
            {
                let _ = this.update(cx, |app, cx| {
                    app.terminal.set_default_cwd(dir.clone());
                    app.workbench.set_workspace_root(dir);
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn open_native_save_as_picker(&mut self, buffer_id: BufferId, cx: &mut Context<Self>) {
        let dir = self
            .workbench
            .kernel
            .buffer_info(buffer_id)
            .ok()
            .and_then(|i| i.path)
            .and_then(|p| p.parent().map(Path::to_path_buf))
            .unwrap_or_else(|| self.workbench.workspace_root.clone());
        let suggested = self
            .workbench
            .kernel
            .buffer_info(buffer_id)
            .ok()
            .map(|i| i.name)
            .unwrap_or_else(|| "untitled.txt".to_owned());
        let rx = cx.prompt_for_new_path(&dir, Some(&suggested));
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(dest))) = rx.await {
                let _ = this.update(cx, |app, cx| {
                    app.workbench.save_buffer_as_path(buffer_id, dest);
                    app.process_effects(cx);
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Executes declarative [`WorkbenchEffect`]s emitted by [`Workbench`].
    pub fn process_effects(&mut self, cx: &mut Context<Self>) {
        for effect in self.workbench.take_effects() {
            match effect {
                WorkbenchEffect::CopyToClipboard(text) => {
                    cx.write_to_clipboard(ClipboardItem::new_string(text));
                }
                WorkbenchEffect::OpenFileDialog => {
                    self.open_native_file_picker(cx);
                }
                WorkbenchEffect::OpenFolderDialog => {
                    self.open_native_folder_picker(cx);
                }
                WorkbenchEffect::SaveAsDialog(buf_id) => {
                    self.open_native_save_as_picker(buf_id, cx);
                }
                WorkbenchEffect::ShowNotification { message, is_error } => {
                    self.toast = Some((message, is_error));
                }
                WorkbenchEffect::ConfirmQuit { dirty_count } => {
                    self.toast = Some((
                        format!("{dirty_count} unsaved file(s) — press Ctrl+Q again to quit"),
                        false,
                    ));
                }
                WorkbenchEffect::QuitApp => {
                    cx.quit();
                }
            }
        }
    }

    fn on_external_drop(
        &mut self,
        paths: &ExternalPaths,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        for p in paths.paths() {
            if p.is_dir() {
                self.workbench.set_workspace_root(p.clone());
            } else {
                self.workbench.open_file_async(p.clone());
            }
        }
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    fn hit_test_row(&self, pos: Point<Pixels>) -> Option<&PaintedLineLayout> {
        if self.painted_lines.is_empty() {
            return None;
        }
        if let Some(first) = self.painted_lines.first()
            && pos.y < first.origin.y
        {
            return Some(first);
        }
        for row in &self.painted_lines {
            let bottom = row.origin.y + row.line_height;
            if pos.y >= row.origin.y && pos.y < bottom {
                return Some(row);
            }
        }
        self.painted_lines.last()
    }

    fn hit_test_editor(&self, pos: Point<Pixels>) -> Option<usize> {
        let row = self.hit_test_row(pos)?;
        let local_x = (pos.x - row.origin.x).max(px(0.0));
        Some(row.byte_offset_for_x(local_x))
    }

    fn on_root_mouse_move(
        &mut self,
        event: &MouseMoveEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if event.pressed_button != Some(MouseButton::Left) {
            self.is_selecting = false;
            let mut dirty = self.drag_target.take().is_some();
            let new_hover = self.last_editor_bounds.and_then(|b| {
                if b.contains(&event.position) {
                    self.hit_test_row(event.position).map(|r| r.line_idx)
                } else {
                    None
                }
            });
            if self.hovered_editor_line != new_hover {
                self.hovered_editor_line = new_hover;
                dirty = true;
            }
            if dirty {
                cx.notify();
            }
            return;
        }
        if let Some(target) = self.drag_target {
            match target {
                DragTarget::SidebarSash => {
                    let act_w = if self.workbench.layout.breakpoint == Breakpoint::Compact {
                        metrics::ACTIVITYBAR_COMPACT_WIDTH
                    } else {
                        metrics::ACTIVITYBAR_WIDTH
                    };
                    let proposed = f32::from(event.position.x) - act_w;
                    self.workbench.layout.drag_sidebar_width(proposed);
                    cx.notify();
                }
                DragTarget::PanelSash => {
                    let bottom_edge =
                        self.workbench.layout.window_height - metrics::STATUSBAR_HEIGHT;
                    let proposed_h = bottom_edge - f32::from(event.position.y);
                    self.workbench.layout.set_panel_height_px(proposed_h);
                    cx.notify();
                }
                DragTarget::SplitDivider => {
                    let act_w = if self.workbench.layout.breakpoint == Breakpoint::Compact {
                        metrics::ACTIVITYBAR_COMPACT_WIDTH
                    } else {
                        metrics::ACTIVITYBAR_WIDTH
                    };
                    let sidebar_used = if self.workbench.layout.is_sidebar_docked() {
                        self.workbench.layout.sidebar_width + 4.0
                    } else {
                        0.0
                    };
                    let editor_left = act_w + sidebar_used;
                    let editor_w = (self.workbench.layout.window_width - editor_left).max(200.0);
                    let frac = (f32::from(event.position.x) - editor_left) / editor_w;
                    self.split_ratio = frac.clamp(0.2, 0.8);
                    cx.notify();
                }
                DragTarget::EditorScrollbar => {
                    self.scrub_scrollbar_to_y(event.position.y);
                    cx.notify();
                }
            }
        }
    }

    fn on_root_mouse_up(
        &mut self,
        _: &MouseUpEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.is_selecting = false;
        if self.drag_target.take().is_some() {
            cx.notify();
        }
    }

    fn on_editor_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.workbench.layout.dismiss_overlay();
        self.workbench.layout.focus = FocusTarget::Editor;
        window.focus(&self.focus_handle, cx);

        // 1. Check right-edge vertical scrollbar hit (14 px track)
        if let Some(bounds) = self.last_editor_bounds
            && event.position.x >= bounds.right() - px(SCROLLBAR_WIDTH_PX)
            && let Some((_track_h, thumb_top, thumb_h)) = self.current_scrollbar_geometry()
        {
            self.drag_target = Some(DragTarget::EditorScrollbar);
            let rel_y = f32::from(event.position.y) - f32::from(bounds.top());
            if rel_y >= thumb_top && rel_y <= thumb_top + thumb_h {
                // Preserve exact grab point inside the thumb so clicking never teleports
                self.scrollbar_grab_offset_px = rel_y - thumb_top;
            } else {
                // Clicked on track: center thumb smoothly on click position
                self.scrollbar_grab_offset_px = thumb_h * 0.5;
                self.scrub_scrollbar_to_y(event.position.y);
            }
            cx.notify();
            return;
        }

        // 2. Check line-number gutter click -> selects whole line (VS Code gutter_mouse)
        if let Some(bounds) = self.last_editor_bounds
            && event.position.x <= bounds.left() + px(self.last_gutter_width_px)
        {
            if let Some(line_idx) = self.hit_test_row(event.position).map(|r| r.line_idx) {
                self.workbench
                    .select_line_at(line_idx, event.modifiers.shift);
            }
            cx.notify();
            return;
        }

        // 3. Click inside text: double-click selects word, triple-click selects line
        if event.click_count >= 3 {
            if let Some(line_idx) = self.hit_test_row(event.position).map(|r| r.line_idx) {
                self.workbench.select_line_at(line_idx, false);
            }
            self.is_selecting = false;
            cx.notify();
            return;
        }
        if event.click_count == 2 {
            if let Some(offset) = self.hit_test_editor(event.position) {
                self.workbench.select_word_at(offset);
            }
            self.is_selecting = false;
            cx.notify();
            return;
        }

        self.is_selecting = true;
        if let Some(offset) = self.hit_test_editor(event.position)
            && let Some(tab) = self.workbench.active_tab_mut()
        {
            if event.modifiers.alt {
                tab.view.add_caret(offset);
            } else if event.modifiers.shift {
                let anchor = tab.view.primary().anchor;
                tab.view.selections = vec![Selection {
                    anchor,
                    focus: offset,
                }];
                tab.view.break_undo_group();
            } else {
                tab.view.set_caret(offset);
            }
            tab.view.clear_preedit();
        }
        cx.notify();
    }

    fn on_editor_mouse_move(
        &mut self,
        event: &MouseMoveEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let now_hovering_sb = self
            .last_editor_bounds
            .is_some_and(|b| event.position.x >= b.right() - px(SCROLLBAR_WIDTH_PX));
        if now_hovering_sb != self.hovering_scrollbar {
            self.hovering_scrollbar = now_hovering_sb;
            cx.notify();
        }
        if event.pressed_button != Some(MouseButton::Left) {
            self.is_selecting = false;
            return;
        }
        if !self.is_selecting || self.drag_target.is_some() {
            return;
        }
        if let Some(offset) = self.hit_test_editor(event.position)
            && let Some(tab) = self.workbench.active_tab_mut()
        {
            let anchor = tab.view.primary().anchor;
            tab.view.selections = vec![Selection {
                anchor,
                focus: offset,
            }];
            cx.notify();
        }
    }

    fn on_editor_mouse_up(
        &mut self,
        _: &MouseUpEvent,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) {
        self.is_selecting = false;
    }

    fn on_editor_scroll(
        &mut self,
        event: &ScrollEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let line_h = self.workbench.layout.line_height_px().max(12.0);
        // Wayland/OS already scales ScrollDelta::Lines by system lines (~3 per notch).
        let delta_lines: f32 = match event.delta {
            ScrollDelta::Lines(pt) => -pt.y,
            ScrollDelta::Pixels(pt) => -f32::from(pt.y) / line_h,
        };
        let delta_x: f32 = match event.delta {
            ScrollDelta::Lines(pt) => -pt.x * 16.0,
            ScrollDelta::Pixels(pt) => -f32::from(pt.x),
        };
        self.editor_scroll_accum += delta_lines;
        let step = self.editor_scroll_accum.trunc() as isize;
        if step != 0 {
            self.editor_scroll_accum -= step as f32;
        }
        let (max_line, line_count_exact) = self
            .workbench
            .active_buffer_info()
            .map(|i| (i.line_count.saturating_sub(1), i.line_count_exact))
            .unwrap_or((0, true));
        if let Some(tab) = self.workbench.active_tab_mut() {
            if step != 0 {
                let cur = tab.view.scroll_line as isize;
                let next = if line_count_exact {
                    (cur + step).clamp(0, max_line as isize) as usize
                } else {
                    // For lazily-paged >64 MiB files, allow scrolling past the current
                    // scanned-prefix frontier so viewport reads advance smoothly toward EOF.
                    (cur + step).max(0) as usize
                };
                if next == 0 || (line_count_exact && next == max_line) {
                    self.editor_scroll_accum = 0.0;
                }
                tab.view.scroll_line = next;
            }
            tab.view.scroll_x_px = (tab.view.scroll_x_px + delta_x).max(0.0);
            cx.notify();
        }
    }

    fn on_explorer_scroll(
        &mut self,
        event: &ScrollEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let delta_rows: f32 = match event.delta {
            ScrollDelta::Lines(pt) => -pt.y,
            ScrollDelta::Pixels(pt) => -f32::from(pt.y) / metrics::TREE_ROW_HEIGHT,
        };
        self.explorer_scroll_accum += delta_rows;
        let step = self.explorer_scroll_accum.trunc() as isize;
        if step == 0 {
            return;
        }
        self.explorer_scroll_accum -= step as f32;
        let max_row = self.workbench.explorer_rows.len().saturating_sub(1);
        let cur = self.workbench.explorer_scroll_row as isize;
        let next = (cur + step).clamp(0, max_row as isize) as usize;
        if next == 0 || next == max_row {
            self.explorer_scroll_accum = 0.0;
        }
        self.workbench.explorer_scroll_row = next;
        cx.notify();
    }

    // -----------------------------------------------------------------------
    // Action Handlers (Immediate Sync Dispatch)
    // -----------------------------------------------------------------------

    fn on_save(&mut self, _: &Save, _: &mut Window, cx: &mut Context<Self>) {
        self.workbench.execute_command("file.save");
        self.process_effects(cx);
        cx.notify();
    }

    fn on_save_as(&mut self, _: &SaveAs, _: &mut Window, cx: &mut Context<Self>) {
        self.workbench.execute_command("file.saveAs");
        self.process_effects(cx);
        cx.notify();
    }

    fn on_open_file(&mut self, _: &OpenFile, _: &mut Window, cx: &mut Context<Self>) {
        self.workbench.execute_command("file.open");
        self.process_effects(cx);
        cx.notify();
    }

    fn on_open_folder(&mut self, _: &OpenFolder, _: &mut Window, cx: &mut Context<Self>) {
        self.workbench.execute_command("file.openFolder");
        self.process_effects(cx);
        cx.notify();
    }

    fn on_quick_open(&mut self, _: &QuickOpen, _: &mut Window, cx: &mut Context<Self>) {
        self.workbench.open_quick_open();
        cx.notify();
    }

    fn on_go_to_line(&mut self, _: &GoToLine, _: &mut Window, cx: &mut Context<Self>) {
        self.workbench.open_go_to_line();
        cx.notify();
    }

    fn on_new_tab(&mut self, _: &NewTab, _: &mut Window, cx: &mut Context<Self>) {
        self.workbench.execute_command("file.new");
        cx.notify();
    }

    fn on_close_tab(&mut self, _: &CloseTab, _: &mut Window, cx: &mut Context<Self>) {
        self.workbench.execute_command("file.closeTab");
        self.prune_reader_states();
        cx.notify();
    }

    fn on_toggle_preview(&mut self, _: &TogglePreview, _: &mut Window, cx: &mut Context<Self>) {
        // Ctrl+Shift+V inside Terminal pastes into the PTY (standard Linux terminal shortcut)
        if self.workbench.layout.focus == FocusTarget::TerminalInput {
            if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                self.terminal.active_mut().paste_text(&text);
                cx.notify();
            }
            return;
        }
        self.toggle_active_preview_mode();
        cx.notify();
    }

    fn on_toggle_split_preview(
        &mut self,
        _: &ToggleSplitPreview,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.toggle_active_split_preview_mode();
        cx.notify();
    }

    fn on_next_tab(&mut self, _: &NextTab, _: &mut Window, cx: &mut Context<Self>) {
        self.workbench.cycle_tab(1);
        cx.notify();
    }

    fn on_prev_tab(&mut self, _: &PrevTab, _: &mut Window, cx: &mut Context<Self>) {
        self.workbench.cycle_tab(-1);
        cx.notify();
    }

    fn on_quit(&mut self, _: &Quit, _: &mut Window, cx: &mut Context<Self>) {
        self.workbench.request_quit();
        self.process_effects(cx);
        cx.notify();
    }

    fn on_undo(&mut self, _: &Undo, _: &mut Window, cx: &mut Context<Self>) {
        if self.workbench.layout.focus == FocusTarget::TerminalInput {
            self.terminal.active_mut().write_bytes(b"\x1a");
            cx.notify();
            return;
        }
        self.workbench.undo();
        self.sync_caret_scroll();
        cx.notify();
    }

    fn on_redo(&mut self, _: &Redo, _: &mut Window, cx: &mut Context<Self>) {
        if self.workbench.layout.focus == FocusTarget::TerminalInput {
            self.terminal.active_mut().write_bytes(b"\x19");
            cx.notify();
            return;
        }
        self.workbench.redo();
        self.sync_caret_scroll();
        cx.notify();
    }

    fn on_copy(&mut self, _: &Copy, _: &mut Window, cx: &mut Context<Self>) {
        if self.workbench.layout.focus == FocusTarget::TerminalInput {
            self.terminal.active_mut().write_bytes(b"\x03");
            cx.notify();
            return;
        }
        self.workbench.copy_selection();
        self.process_effects(cx);
    }

    fn on_cut(&mut self, _: &Cut, _: &mut Window, cx: &mut Context<Self>) {
        self.workbench.copy_selection();
        self.process_effects(cx);
        if self
            .workbench
            .active_tab()
            .is_some_and(|t| t.view.selections.iter().any(|s| !s.is_empty()))
        {
            self.workbench.backspace();
            self.sync_caret_scroll();
            cx.notify();
        }
    }

    fn on_paste(&mut self, _: &Paste, _: &mut Window, cx: &mut Context<Self>) {
        let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) else {
            return;
        };
        match self.workbench.layout.focus {
            FocusTarget::FindInput => {
                let mut q = self.workbench.find.query.clone();
                q.push_str(&text.replace('\n', " "));
                let offset = self
                    .workbench
                    .active_tab()
                    .map(|t| t.view.primary().focus)
                    .unwrap_or(0);
                self.workbench.start_find_async(q, offset, true);
            }
            FocusTarget::ReplaceInput => {
                self.workbench
                    .find
                    .replace_text
                    .push_str(&text.replace('\n', " "));
            }
            FocusTarget::WorkspaceSearchInput => {
                self.workbench
                    .workspace_search_query
                    .push_str(&text.replace('\n', " "));
            }
            FocusTarget::TerminalInput => {
                self.terminal.active_mut().paste_text(&text);
            }
            FocusTarget::CommandPalette => {
                self.workbench
                    .palette_query
                    .push_str(&text.replace('\n', " "));
                self.workbench.palette_selected = 0;
            }
            FocusTarget::QuickOpen => {
                self.workbench
                    .quick_open_query
                    .push_str(&text.replace('\n', " "));
                self.workbench.quick_open_selected = 0;
            }
            FocusTarget::GoToLine => {
                self.workbench.go_to_line_query.push_str(text.trim());
            }
            _ => {
                self.workbench.insert_text(&text, false);
                self.sync_caret_scroll();
            }
        }
        cx.notify();
    }

    fn on_select_all(&mut self, _: &SelectAll, _: &mut Window, cx: &mut Context<Self>) {
        if self.explorer_prompt.is_some() {
            if let Some(ref mut p) = self.explorer_prompt {
                p.input.clear();
            }
            cx.notify();
            return;
        }
        if self.workbench.layout.focus == FocusTarget::FindInput {
            self.find_query_selected_all = true;
            cx.notify();
            return;
        }
        if self.workbench.layout.focus == FocusTarget::ReplaceInput {
            self.replace_text_selected_all = true;
            cx.notify();
            return;
        }
        if self.workbench.layout.focus == FocusTarget::TerminalInput {
            self.terminal.active_mut().write_bytes(b"\x01");
            cx.notify();
            return;
        }
        if let Some(info) = self.workbench.active_buffer_info()
            && let Some(tab) = self.workbench.active_tab_mut()
        {
            tab.view.selections = vec![Selection {
                anchor: 0,
                focus: info.byte_len,
            }];
            tab.view.break_undo_group();
            cx.notify();
        }
    }

    fn on_find(&mut self, _: &Find, _: &mut Window, cx: &mut Context<Self>) {
        self.workbench.open_find(false);
        cx.notify();
    }

    fn on_find_in_files(&mut self, _: &FindInFiles, _: &mut Window, cx: &mut Context<Self>) {
        self.workbench.open_workspace_search();
        cx.notify();
    }

    fn on_replace(&mut self, _: &Replace, _: &mut Window, cx: &mut Context<Self>) {
        self.workbench.open_find(true);
        cx.notify();
    }

    fn on_select_next_occurrence(
        &mut self,
        _: &SelectNextOccurrence,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.workbench.layout.focus == FocusTarget::TerminalInput {
            self.terminal.active_mut().write_bytes(b"\x04");
            cx.notify();
            return;
        }
        if self.workbench.layout.focus == FocusTarget::Editor {
            self.workbench.select_next_occurrence();
            self.sync_caret_scroll();
            cx.notify();
        }
    }

    fn on_select_line(&mut self, _: &SelectLine, _: &mut Window, cx: &mut Context<Self>) {
        if self.workbench.layout.focus == FocusTarget::TerminalInput {
            self.terminal.active_mut().clear_screen();
            cx.notify();
            return;
        }
        if self.workbench.layout.focus == FocusTarget::Editor {
            self.workbench.expand_select_line();
            cx.notify();
        }
    }

    fn on_delete_line(&mut self, _: &DeleteLine, _: &mut Window, cx: &mut Context<Self>) {
        if self.workbench.layout.focus == FocusTarget::Editor {
            self.workbench.delete_active_line();
            self.sync_caret_scroll();
            cx.notify();
        }
    }

    fn on_duplicate_line(&mut self, _: &DuplicateLine, _: &mut Window, cx: &mut Context<Self>) {
        if self.workbench.layout.focus == FocusTarget::Editor {
            self.workbench.duplicate_active_lines(false);
            self.sync_caret_scroll();
            cx.notify();
        }
    }

    fn on_duplicate_line_up(&mut self, _: &DuplicateLineUp, _: &mut Window, cx: &mut Context<Self>) {
        if self.workbench.layout.focus == FocusTarget::Editor {
            self.workbench.duplicate_active_lines(true);
            self.sync_caret_scroll();
            cx.notify();
        }
    }

    fn on_jump_to_matching_bracket(
        &mut self,
        _: &JumpToMatchingBracket,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.workbench.layout.focus == FocusTarget::Editor {
            self.workbench.jump_to_matching_bracket();
            self.sync_caret_scroll();
            cx.notify();
        }
    }

    fn on_move_line_up(&mut self, _: &MoveLineUp, _: &mut Window, cx: &mut Context<Self>) {
        if self.workbench.layout.focus == FocusTarget::Editor {
            self.workbench.move_active_line(true);
            self.sync_caret_scroll();
            cx.notify();
        }
    }

    fn on_move_line_down(&mut self, _: &MoveLineDown, _: &mut Window, cx: &mut Context<Self>) {
        if self.workbench.layout.focus == FocusTarget::Editor {
            self.workbench.move_active_line(false);
            self.sync_caret_scroll();
            cx.notify();
        }
    }

    fn on_toggle_sidebar(&mut self, _: &ToggleSidebar, _: &mut Window, cx: &mut Context<Self>) {
        self.workbench.execute_command("view.toggleSidebar");
        cx.notify();
    }

    fn on_toggle_panel(&mut self, _: &TogglePanel, _: &mut Window, cx: &mut Context<Self>) {
        self.workbench.execute_command("view.togglePanel");
        cx.notify();
    }

    fn toggle_terminal_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.workbench.toggle_terminal();
        self.terminal
            .set_default_cwd(self.workbench.workspace_root.clone());
        if self.workbench.layout.panel_visible
            && self.workbench.layout.panel_tab == PanelTab::Terminal
        {
            self.terminal.ensure_active_spawned();
        }
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    fn on_toggle_terminal(&mut self, _: &ToggleTerminal, window: &mut Window, cx: &mut Context<Self>) {
        self.toggle_terminal_panel(window, cx);
    }

    pub fn open_new_terminal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.terminal
            .set_default_cwd(self.workbench.workspace_root.clone());
        self.workbench.layout.panel_visible = true;
        self.workbench.layout.panel_tab = PanelTab::Terminal;
        self.workbench.layout.focus = FocusTarget::TerminalInput;
        self.terminal.new_session();
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    pub fn split_active_terminal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.terminal
            .set_default_cwd(self.workbench.workspace_root.clone());
        self.workbench.layout.panel_visible = true;
        self.workbench.layout.panel_tab = PanelTab::Terminal;
        self.workbench.layout.focus = FocusTarget::TerminalInput;
        self.terminal.ensure_active_spawned();
        self.terminal.split_active_group();
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    pub fn toggle_split_editor(&mut self) {
        if self.split_editor_buffer.is_some() {
            self.split_editor_buffer = None;
            self.split_editor_active_right = false;
            self.split_editor_scroll = 0;
            return;
        }
        let Some(active_tab) = self.workbench.active_tab() else {
            return;
        };
        let active_id = active_tab.buffer_id;
        let active_scroll = active_tab.view.scroll_line;
        // Prefer an adjacent open tab so splitting immediately shows two different files;
        // if only one tab is open, split the same buffer side-by-side for comparing two regions.
        let secondary_id = self
            .workbench
            .tabs
            .iter()
            .find(|t| t.buffer_id != active_id)
            .map(|t| t.buffer_id)
            .unwrap_or(active_id);
        let secondary_scroll = self
            .workbench
            .tabs
            .iter()
            .find(|t| t.buffer_id == secondary_id)
            .map(|t| t.view.scroll_line)
            .unwrap_or(active_scroll);
        // Exit reader SplitPreview if active so the two split modes stay mutually clean
        if let Some(rs) = self.reader_states.get_mut(&active_id)
            && rs.mode == TabViewMode::SplitPreview
        {
            rs.mode = TabViewMode::Editor;
        }
        self.split_editor_buffer = Some(secondary_id);
        self.split_editor_active_right = false;
        self.split_editor_scroll = secondary_scroll;
        self.workbench.layout.focus = FocusTarget::Editor;
    }

    pub fn focus_secondary_editor_pane(&mut self) {
        let Some(sec_id) = self.split_editor_buffer else {
            return;
        };
        let Some(prev_active_tab) = self.workbench.active_tab() else {
            return;
        };
        let prev_active_id = prev_active_tab.buffer_id;
        let prev_active_scroll = prev_active_tab.view.scroll_line;
        let target_scroll = self.split_editor_scroll;

        // Swap which pane is active so both left and right panes are 100% live-editable!
        self.split_editor_buffer = Some(prev_active_id);
        self.split_editor_scroll = prev_active_scroll;
        self.split_editor_active_right = !self.split_editor_active_right;

        if let Some(idx) = self
            .workbench
            .tabs
            .iter()
            .position(|t| t.buffer_id == sec_id)
        {
            self.workbench.active_tab = idx;
            if let Some(tab) = self.workbench.active_tab_mut() {
                tab.view.scroll_line = target_scroll;
            }
        }
        self.workbench.layout.focus = FocusTarget::Editor;
    }

    fn on_new_terminal(&mut self, _: &NewTerminal, window: &mut Window, cx: &mut Context<Self>) {
        self.open_new_terminal(window, cx);
    }

    fn on_split_terminal(&mut self, _: &SplitTerminal, window: &mut Window, cx: &mut Context<Self>) {
        self.split_active_terminal(window, cx);
    }

    fn on_split_editor(&mut self, _: &SplitEditor, window: &mut Window, cx: &mut Context<Self>) {
        self.toggle_split_editor();
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    fn on_command_palette(&mut self, _: &CommandPalette, _: &mut Window, cx: &mut Context<Self>) {
        self.workbench.open_command_palette();
        cx.notify();
    }

    fn on_toggle_theme(&mut self, _: &ToggleTheme, _: &mut Window, cx: &mut Context<Self>) {
        self.workbench.toggle_theme();
        self.workbench.save_settings();
        self.shape_cache.clear();
        cx.notify();
    }

    fn on_open_settings(&mut self, _: &OpenSettings, _: &mut Window, cx: &mut Context<Self>) {
        self.workbench.settings_open = !self.workbench.settings_open;
        cx.notify();
    }

    fn on_toggle_word_wrap(&mut self, _: &ToggleWordWrap, _: &mut Window, cx: &mut Context<Self>) {
        self.workbench.toggle_word_wrap();
        cx.notify();
    }

    fn on_show_problems(&mut self, _: &ShowProblems, _: &mut Window, cx: &mut Context<Self>) {
        self.workbench.show_panel_tab(PanelTab::Problems);
        cx.notify();
    }

    fn on_zoom_in(&mut self, _: &ZoomIn, _: &mut Window, cx: &mut Context<Self>) {
        self.workbench.layout.zoom_in();
        self.shape_cache.clear();
        self.workbench.status_message =
            format!("Font size: {:.0}px", self.workbench.layout.editor_font_size);
        if let Some(ref path) = self.session_path {
            self.workbench.save_session(path);
        }
        cx.notify();
    }

    fn on_zoom_out(&mut self, _: &ZoomOut, _: &mut Window, cx: &mut Context<Self>) {
        self.workbench.layout.zoom_out();
        self.shape_cache.clear();
        self.workbench.status_message =
            format!("Font size: {:.0}px", self.workbench.layout.editor_font_size);
        if let Some(ref path) = self.session_path {
            self.workbench.save_session(path);
        }
        cx.notify();
    }

    fn on_zoom_reset(&mut self, _: &ZoomReset, _: &mut Window, cx: &mut Context<Self>) {
        self.workbench.layout.zoom_reset();
        self.shape_cache.clear();
        self.workbench.status_message =
            format!("Font size: {:.0}px (reset)", self.workbench.layout.editor_font_size);
        if let Some(ref path) = self.session_path {
            self.workbench.save_session(path);
        }
        cx.notify();
    }

    fn on_allow_large_edit(&mut self, _: &AllowLargeEdit, _: &mut Window, cx: &mut Context<Self>) {
        self.workbench.allow_large_file_editing_active();
        cx.notify();
    }

    fn on_toggle_telemetry(&mut self, _: &ToggleTelemetry, _: &mut Window, cx: &mut Context<Self>) {
        self.workbench.layout.show_frame_telemetry = !self.workbench.layout.show_frame_telemetry;
        cx.notify();
    }

    fn on_escape(&mut self, _: &Escape, _: &mut Window, cx: &mut Context<Self>) {
        if self.workbench.settings_open {
            self.workbench.settings_open = false;
            cx.notify();
            return;
        }
        if self.explorer_prompt.take().is_some() {
            self.workbench.layout.focus = FocusTarget::Editor;
            cx.notify();
            return;
        }
        self.find_query_selected_all = false;
        self.replace_text_selected_all = false;
        if self.context_menu.take().is_some() {
            cx.notify();
            return;
        }
        if self.menubar.is_open() {
            self.menubar.close();
            cx.notify();
            return;
        }
        if self.toast.take().is_some() && self.workbench.layout.overlay == OverlayKind::None {
            cx.notify();
        }
        if self.workbench.layout.dismiss_overlay() {
            cx.notify();
            return;
        }
        if self.workbench.find.visible {
            self.workbench.find.visible = false;
            self.workbench.layout.focus = FocusTarget::Editor;
            cx.notify();
            return;
        }
        if self.workbench.layout.focus == FocusTarget::TerminalInput {
            self.terminal.active_mut().write_bytes(b"\x1b");
            cx.notify();
            return;
        }
        if let Some(tab) = self.workbench.active_tab_mut() {
            if tab.view.preedit.is_some() {
                tab.view.clear_preedit();
            } else if tab.view.selections.len() > 1 {
                let primary = tab.view.primary();
                tab.view.set_caret(primary.focus);
            }
            cx.notify();
        }
    }

    fn on_backspace(&mut self, _: &Backspace, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(ref mut p) = self.explorer_prompt {
            p.input.pop();
            cx.notify();
            return;
        }
        match self.workbench.layout.focus {
            FocusTarget::FindInput => {
                let mut q = if self.find_query_selected_all {
                    self.find_query_selected_all = false;
                    String::new()
                } else {
                    let mut s = self.workbench.find.query.clone();
                    s.pop();
                    s
                };
                if q.is_empty() && self.workbench.find.query.is_empty() {
                    q.clear();
                }
                let offset = self
                    .workbench
                    .active_tab()
                    .map(|t| t.view.primary().focus)
                    .unwrap_or(0);
                self.workbench.start_find_async(q, offset, true);
            }
            FocusTarget::ReplaceInput => {
                if self.replace_text_selected_all {
                    self.replace_text_selected_all = false;
                    self.workbench.find.replace_text.clear();
                } else {
                    self.workbench.find.replace_text.pop();
                }
            }
            FocusTarget::WorkspaceSearchInput => {
                self.workbench.workspace_search_query.pop();
            }
            FocusTarget::TerminalInput => {
                self.terminal.active_mut().write_bytes(b"\x7f");
            }
            FocusTarget::CommandPalette => {
                if self.workbench.palette_query.is_empty() {
                    self.workbench.open_quick_open();
                } else {
                    self.workbench.palette_query.pop();
                    self.workbench.palette_selected = 0;
                }
            }
            FocusTarget::QuickOpen => {
                self.workbench.quick_open_query.pop();
                self.workbench.quick_open_selected = 0;
            }
            FocusTarget::GoToLine => {
                if self.workbench.go_to_line_query.is_empty() {
                    self.workbench.open_quick_open();
                } else {
                    self.workbench.go_to_line_query.pop();
                }
            }
            _ => {
                self.workbench.backspace();
                self.sync_caret_scroll();
            }
        }
        cx.notify();
    }

    fn on_word_backspace(&mut self, _: &WordBackspace, _: &mut Window, cx: &mut Context<Self>) {
        if self.workbench.layout.focus == FocusTarget::TerminalInput {
            self.terminal.active_mut().write_bytes(b"\x17");
            cx.notify();
            return;
        }
        if self.workbench.layout.focus == FocusTarget::Editor {
            self.workbench.delete_word(true);
            self.sync_caret_scroll();
            cx.notify();
        }
    }

    fn on_delete(&mut self, _: &Delete, _: &mut Window, cx: &mut Context<Self>) {
        if self.workbench.layout.focus == FocusTarget::TerminalInput {
            self.terminal.active_mut().write_bytes(b"\x1b[3~");
            cx.notify();
            return;
        }
        if self.workbench.layout.focus == FocusTarget::Editor {
            self.workbench.delete_forward();
            self.sync_caret_scroll();
            cx.notify();
        }
    }

    fn on_word_delete(&mut self, _: &WordDelete, _: &mut Window, cx: &mut Context<Self>) {
        if self.workbench.layout.focus == FocusTarget::Editor {
            self.workbench.delete_word(false);
            self.sync_caret_scroll();
            cx.notify();
        }
    }

    fn on_enter(&mut self, _: &Enter, window: &mut Window, cx: &mut Context<Self>) {
        if self.explorer_prompt.is_some() {
            self.commit_explorer_prompt();
            window.focus(&self.focus_handle, cx);
            cx.notify();
            return;
        }
        if self.menubar.is_open() {
            activate_selected_menu_item(self, window, cx);
            return;
        }
        match self.workbench.layout.focus {
            FocusTarget::CommandPalette => {
                let cmds = self.workbench.filtered_palette_commands();
                if let Some(cmd) = cmds.get(self.workbench.palette_selected) {
                    let id = cmd.id;
                    self.workbench.execute_command(id);
                    self.process_effects(cx);
                } else {
                    self.workbench.layout.dismiss_overlay();
                }
            }
            FocusTarget::QuickOpen => {
                let files = self.workbench.filtered_quick_open_files();
                if let Some((path, _)) = files.get(self.workbench.quick_open_selected) {
                    let path = path.clone();
                    self.workbench.layout.dismiss_overlay();
                    self.workbench.open_file_async(path);
                } else {
                    self.workbench.layout.dismiss_overlay();
                }
            }
            FocusTarget::GoToLine => {
                let raw = self.workbench.go_to_line_query.trim().to_owned();
                let mut parts = raw.split(':');
                let line = parts.next().and_then(|s| s.parse::<usize>().ok());
                let col = parts.next().and_then(|s| s.parse::<usize>().ok());
                if let Some(ln) = line {
                    self.workbench.jump_to_line(ln, col);
                } else {
                    self.workbench.layout.dismiss_overlay();
                }
            }
            FocusTarget::FindInput => {
                let q = self.workbench.find.query.clone();
                let start = self
                    .workbench
                    .find
                    .last_match_offset
                    .map(|o| o.saturating_add(1))
                    .unwrap_or(0);
                self.workbench.start_find_async(q, start, true);
            }
            FocusTarget::ReplaceInput => {
                self.workbench.replace_current_match();
            }
            FocusTarget::WorkspaceSearchInput => {
                self.workbench.run_workspace_search();
            }
            FocusTarget::TerminalInput => {
                self.terminal.active_mut().write_bytes(b"\r");
            }
            _ => {
                self.workbench.insert_newline_auto_indent();
                self.sync_caret_scroll();
            }
        }
        cx.notify();
    }

    fn on_tab_key(&mut self, _: &TabKey, _: &mut Window, cx: &mut Context<Self>) {
        match self.workbench.layout.focus {
            FocusTarget::FindInput if self.workbench.find.replace_visible => {
                self.workbench.layout.focus = FocusTarget::ReplaceInput;
                cx.notify();
            }
            FocusTarget::ReplaceInput => {
                self.workbench.layout.focus = FocusTarget::FindInput;
                cx.notify();
            }
            FocusTarget::TerminalInput => {
                self.terminal.active_mut().write_bytes(b"\t");
                cx.notify();
            }
            FocusTarget::Editor => {
                self.workbench.indent_selection();
                self.sync_caret_scroll();
                cx.notify();
            }
            _ => {}
        }
    }

    fn on_outdent(&mut self, _: &Outdent, _: &mut Window, cx: &mut Context<Self>) {
        if self.workbench.layout.focus == FocusTarget::Editor {
            self.workbench.outdent_selection();
            self.sync_caret_scroll();
            cx.notify();
        }
    }

    fn on_toggle_comment(&mut self, _: &ToggleComment, _: &mut Window, cx: &mut Context<Self>) {
        if self.workbench.layout.focus == FocusTarget::Editor {
            self.workbench.toggle_line_comment();
            self.sync_caret_scroll();
            cx.notify();
        }
    }

    fn on_left(&mut self, _: &Left, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(menu) = self.menubar.open_menu {
            if self.menubar.recent_submenu_open {
                self.menubar.recent_submenu_open = false;
            } else {
                self.menubar.open(menu.prev());
            }
            cx.notify();
            return;
        }
        if flip_pdf_page(self, -1) {
            cx.notify();
            return;
        }
        if self.workbench.layout.focus == FocusTarget::TerminalInput {
            self.terminal.active_mut().send_arrow(ArrowDir::Left);
            cx.notify();
            return;
        }
        if self.workbench.layout.focus == FocusTarget::Editor {
            self.workbench.move_horizontal(false, false);
            self.sync_caret_scroll();
            cx.notify();
        }
    }

    fn on_right(&mut self, _: &Right, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(menu) = self.menubar.open_menu {
            self.menubar.open(menu.next());
            cx.notify();
            return;
        }
        if flip_pdf_page(self, 1) {
            cx.notify();
            return;
        }
        if self.workbench.layout.focus == FocusTarget::TerminalInput {
            self.terminal.active_mut().send_arrow(ArrowDir::Right);
            cx.notify();
            return;
        }
        if self.workbench.layout.focus == FocusTarget::Editor {
            self.workbench.move_horizontal(true, false);
            self.sync_caret_scroll();
            cx.notify();
        }
    }

    fn on_word_left(&mut self, _: &WordLeft, _: &mut Window, cx: &mut Context<Self>) {
        if self.workbench.layout.focus == FocusTarget::Editor {
            self.workbench.move_word(false, false);
            self.sync_caret_scroll();
            cx.notify();
        }
    }

    fn on_word_right(&mut self, _: &WordRight, _: &mut Window, cx: &mut Context<Self>) {
        if self.workbench.layout.focus == FocusTarget::Editor {
            self.workbench.move_word(true, false);
            self.sync_caret_scroll();
            cx.notify();
        }
    }

    fn on_select_word_left(&mut self, _: &SelectWordLeft, _: &mut Window, cx: &mut Context<Self>) {
        if self.workbench.layout.focus == FocusTarget::Editor {
            self.workbench.move_word(false, true);
            self.sync_caret_scroll();
            cx.notify();
        }
    }

    fn on_select_word_right(
        &mut self,
        _: &SelectWordRight,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.workbench.layout.focus == FocusTarget::Editor {
            self.workbench.move_word(true, true);
            self.sync_caret_scroll();
            cx.notify();
        }
    }

    fn on_select_left(&mut self, _: &SelectLeft, _: &mut Window, cx: &mut Context<Self>) {
        if self.workbench.layout.focus == FocusTarget::Editor {
            self.workbench.move_horizontal(false, true);
            self.sync_caret_scroll();
            cx.notify();
        }
    }

    fn on_select_right(&mut self, _: &SelectRight, _: &mut Window, cx: &mut Context<Self>) {
        if self.workbench.layout.focus == FocusTarget::Editor {
            self.workbench.move_horizontal(true, true);
            self.sync_caret_scroll();
            cx.notify();
        }
    }

    fn on_up(&mut self, _: &Up, _: &mut Window, cx: &mut Context<Self>) {
        if self.menubar.open_menu.is_some() {
            move_menu_selection(self, -1);
            cx.notify();
            return;
        }
        match self.workbench.layout.focus {
            FocusTarget::CommandPalette => {
                self.workbench.palette_selected = self.workbench.palette_selected.saturating_sub(1);
                cx.notify();
            }
            FocusTarget::QuickOpen => {
                self.workbench.quick_open_selected =
                    self.workbench.quick_open_selected.saturating_sub(1);
                cx.notify();
            }
            FocusTarget::TerminalInput => {
                self.terminal.active_mut().send_arrow(ArrowDir::Up);
                cx.notify();
            }
            FocusTarget::Editor => {
                self.workbench.move_vertical(-1, false);
                self.sync_caret_scroll();
                cx.notify();
            }
            _ => {}
        }
    }

    fn on_down(&mut self, _: &Down, _: &mut Window, cx: &mut Context<Self>) {
        if self.menubar.open_menu.is_some() {
            move_menu_selection(self, 1);
            cx.notify();
            return;
        }
        match self.workbench.layout.focus {
            FocusTarget::CommandPalette => {
                let max = self
                    .workbench
                    .filtered_palette_commands()
                    .len()
                    .saturating_sub(1);
                self.workbench.palette_selected = (self.workbench.palette_selected + 1).min(max);
                cx.notify();
            }
            FocusTarget::QuickOpen => {
                let max = self
                    .workbench
                    .filtered_quick_open_files()
                    .len()
                    .saturating_sub(1);
                self.workbench.quick_open_selected =
                    (self.workbench.quick_open_selected + 1).min(max);
                cx.notify();
            }
            FocusTarget::TerminalInput => {
                self.terminal.active_mut().send_arrow(ArrowDir::Down);
                cx.notify();
            }
            FocusTarget::Editor => {
                self.workbench.move_vertical(1, false);
                self.sync_caret_scroll();
                cx.notify();
            }
            _ => {}
        }
    }

    fn on_select_up(&mut self, _: &SelectUp, _: &mut Window, cx: &mut Context<Self>) {
        if self.workbench.layout.focus == FocusTarget::Editor {
            self.workbench.move_vertical(-1, true);
            self.sync_caret_scroll();
            cx.notify();
        }
    }

    fn on_select_down(&mut self, _: &SelectDown, _: &mut Window, cx: &mut Context<Self>) {
        if self.workbench.layout.focus == FocusTarget::Editor {
            self.workbench.move_vertical(1, true);
            self.sync_caret_scroll();
            cx.notify();
        }
    }

    fn on_home(&mut self, _: &Home, _: &mut Window, cx: &mut Context<Self>) {
        if self.workbench.layout.focus == FocusTarget::TerminalInput {
            self.terminal.active_mut().write_bytes(b"\x1b[H");
            cx.notify();
            return;
        }
        if self.workbench.layout.focus == FocusTarget::Editor {
            self.workbench.move_to_line_boundary(false, false);
            self.sync_caret_scroll();
            cx.notify();
        }
    }

    fn on_end(&mut self, _: &End, _: &mut Window, cx: &mut Context<Self>) {
        if self.workbench.layout.focus == FocusTarget::TerminalInput {
            self.terminal.active_mut().write_bytes(b"\x1b[F");
            cx.notify();
            return;
        }
        if self.workbench.layout.focus == FocusTarget::Editor {
            self.workbench.move_to_line_boundary(true, false);
            self.sync_caret_scroll();
            cx.notify();
        }
    }

    fn on_select_home(&mut self, _: &SelectHome, _: &mut Window, cx: &mut Context<Self>) {
        if self.workbench.layout.focus == FocusTarget::Editor {
            self.workbench.move_to_line_boundary(false, true);
            self.sync_caret_scroll();
            cx.notify();
        }
    }

    fn on_select_end(&mut self, _: &SelectEnd, _: &mut Window, cx: &mut Context<Self>) {
        if self.workbench.layout.focus == FocusTarget::Editor {
            self.workbench.move_to_line_boundary(true, true);
            self.sync_caret_scroll();
            cx.notify();
        }
    }

    fn on_doc_start(&mut self, _: &DocStart, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(tab) = self.workbench.active_tab_mut() {
            tab.view.set_caret(0);
            tab.view.scroll_line = 0;
            cx.notify();
        }
    }

    fn on_doc_end(&mut self, _: &DocEnd, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(info) = self.workbench.active_buffer_info()
            && let Some(tab) = self.workbench.active_tab_mut()
        {
            tab.view.set_caret(info.byte_len);
            self.sync_caret_scroll();
            cx.notify();
        }
    }

    fn on_page_up(&mut self, _: &PageUp, _: &mut Window, cx: &mut Context<Self>) {
        if self.workbench.layout.focus == FocusTarget::TerminalInput {
            self.terminal.active_mut().write_bytes(b"\x1b[5~");
            cx.notify();
            return;
        }
        if flip_pdf_page(self, -1) {
            cx.notify();
            return;
        }
        if let (Some(buf_id), Some(kind), TabViewMode::Preview) = self.active_view_mode()
            && matches!(
                kind,
                ReaderKind::Csv | ReaderKind::Hex | ReaderKind::Json | ReaderKind::Toml
            )
        {
            let state = self.reader_state_mut(buf_id);
            state.scroll_row = state.scroll_row.saturating_sub(25);
            cx.notify();
            return;
        }
        if self.workbench.layout.focus == FocusTarget::Editor {
            let step = self.last_visible_rows.max(10);
            self.workbench.move_vertical(-(step as isize), false);
            if let Some(tab) = self.workbench.active_tab_mut() {
                tab.view.scroll_line = tab.view.scroll_line.saturating_sub(step);
            }
            cx.notify();
        }
    }

    fn on_page_down(&mut self, _: &PageDown, _: &mut Window, cx: &mut Context<Self>) {
        if self.workbench.layout.focus == FocusTarget::TerminalInput {
            self.terminal.active_mut().write_bytes(b"\x1b[6~");
            cx.notify();
            return;
        }
        if flip_pdf_page(self, 1) {
            cx.notify();
            return;
        }
        if let (Some(buf_id), Some(kind), TabViewMode::Preview) = self.active_view_mode()
            && matches!(
                kind,
                ReaderKind::Csv | ReaderKind::Hex | ReaderKind::Json | ReaderKind::Toml
            )
        {
            let state = self.reader_state_mut(buf_id);
            state.scroll_row = state.scroll_row.saturating_add(25);
            cx.notify();
            return;
        }
        if self.workbench.layout.focus == FocusTarget::Editor {
            let step = self.last_visible_rows.max(10);
            self.workbench.move_vertical(step as isize, false);
            let max_line = self
                .workbench
                .active_buffer_info()
                .map(|i| i.line_count.saturating_sub(1))
                .unwrap_or(0);
            if let Some(tab) = self.workbench.active_tab_mut() {
                tab.view.scroll_line = tab.view.scroll_line.saturating_add(step).min(max_line);
            }
            cx.notify();
        }
    }
}

impl Drop for DreamApp {
    fn drop(&mut self) {
        if let Some(ref path) = self.session_path {
            self.workbench.save_session(path);
        }
    }
}

impl Focusable for DreamApp {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

/// Routes OS keyboard text and IME composition cleanly into [`Workbench`].
///
/// `replace_and_mark_text_in_range` updates only [`Workbench::set_ime_preedit`]
/// (non-mutating overlay) — NEVER calling `Kernel::apply_edit` until IME commits.
impl EntityInputHandler for DreamApp {
    fn text_for_range(
        &mut self,
        _range_utf16: Range<usize>,
        _actual_range: &mut Option<Range<usize>>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<String> {
        Some(String::new())
    }

    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        Some(UTF16Selection {
            range: 0..0,
            reversed: false,
        })
    }

    fn marked_text_range(
        &self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Range<usize>> {
        self.workbench
            .active_tab()
            .and_then(|t| t.view.preedit.as_ref())
            .map(|p| 0..p.text.encode_utf16().count())
    }

    fn unmark_text(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        self.workbench.cancel_ime_preedit();
        cx.notify();
    }

    fn replace_text_in_range(
        &mut self,
        _range_utf16: Option<Range<usize>>,
        new_text: &str,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if new_text.is_empty() {
            return;
        }
        if let Some(ref mut p) = self.explorer_prompt {
            if !matches!(p.kind, ExplorerPromptKind::DeleteConfirm(_)) {
                p.input.push_str(new_text);
            }
            cx.notify();
            return;
        }
        match self.workbench.layout.focus {
            FocusTarget::FindInput => {
                let mut q = if self.find_query_selected_all {
                    self.find_query_selected_all = false;
                    String::new()
                } else {
                    self.workbench.find.query.clone()
                };
                q.push_str(new_text);
                let offset = self
                    .workbench
                    .active_tab()
                    .map(|t| t.view.primary().focus)
                    .unwrap_or(0);
                self.workbench.start_find_async(q, offset, true);
            }
            FocusTarget::ReplaceInput => {
                if self.replace_text_selected_all {
                    self.replace_text_selected_all = false;
                    self.workbench.find.replace_text.clear();
                }
                self.workbench.find.replace_text.push_str(new_text);
            }
            FocusTarget::WorkspaceSearchInput => {
                self.workbench.workspace_search_query.push_str(new_text);
            }
            FocusTarget::TerminalInput => {
                self.terminal.active_mut().write_bytes(new_text.as_bytes());
            }
            FocusTarget::CommandPalette => {
                self.workbench.palette_query.push_str(new_text);
                self.workbench.palette_selected = 0;
            }
            FocusTarget::QuickOpen => {
                // Exact VS Code UX: '>' -> Command Palette, ':' -> Go to Line!
                if self.workbench.quick_open_query.is_empty() && new_text == ">" {
                    self.workbench.open_command_palette();
                } else if self.workbench.quick_open_query.is_empty() && new_text == ":" {
                    self.workbench.open_go_to_line();
                } else {
                    self.workbench.quick_open_query.push_str(new_text);
                    self.workbench.quick_open_selected = 0;
                }
            }
            FocusTarget::GoToLine => {
                for ch in new_text.chars() {
                    if ch.is_ascii_digit() || ch == ':' {
                        self.workbench.go_to_line_query.push(ch);
                    }
                }
            }
            _ => {
                let had_preedit = self
                    .workbench
                    .active_tab()
                    .is_some_and(|t| t.view.preedit.is_some());
                if had_preedit {
                    self.workbench.commit_ime_text(new_text);
                } else {
                    self.workbench.insert_text_smart_pairs(new_text);
                }
                self.sync_caret_scroll();
            }
        }
        cx.notify();
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        _range_utf16: Option<Range<usize>>,
        new_text: &str,
        new_selected_range_utf16: Option<Range<usize>>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.workbench.layout.focus != FocusTarget::Editor {
            return;
        }
        let cursor_byte = new_selected_range_utf16
            .map(|r| utf16_offset_to_utf8(new_text, r.end))
            .unwrap_or(new_text.len());
        self.workbench
            .set_ime_preedit(new_text.to_owned(), cursor_byte);
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        _range_utf16: Range<usize>,
        element_bounds: Bounds<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        Some(Bounds::new(
            element_bounds.origin,
            gpui::size(px(2.0), px(self.workbench.layout.line_height_px())),
        ))
    }

    fn character_index_for_point(
        &mut self,
        _point: Point<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        Some(0)
    }
}

fn utf16_offset_to_utf8(s: &str, utf16_target: usize) -> usize {
    let mut u16_pos = 0usize;
    let mut u8_pos = 0usize;
    for ch in s.chars() {
        if u16_pos >= utf16_target {
            break;
        }
        u16_pos += ch.len_utf16();
        u8_pos += ch.len_utf8();
    }
    u8_pos
}

// ---------------------------------------------------------------------------
// Sleek VS Code Modern UI Rendering
// ---------------------------------------------------------------------------

impl DreamApp {
    fn render_titlebar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let t = self.workbench.theme;
        let compact = self.workbench.layout.breakpoint == Breakpoint::Compact;
        let h = if compact {
            metrics::TITLEBAR_COMPACT_HEIGHT
        } else {
            metrics::TITLEBAR_HEIGHT
        };
        let ws_name = self
            .workbench
            .workspace_root
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("Dream")
            .to_owned();
        let theme_icon = match t.kind {
            ThemeKind::DarkModern => Icon::Sun,
            ThemeKind::LightModern => Icon::Moon,
        };
        let sidebar_open = self.workbench.layout.is_sidebar_docked()
            || self.workbench.layout.is_sidebar_overlay();
        let panel_open = self.workbench.layout.is_panel_docked()
            || self.workbench.layout.overlay == OverlayKind::PanelDrawer;
        let term_open = panel_open && self.workbench.layout.panel_tab == PanelTab::Terminal;

        let left = render_menubar_buttons(self, cx);

        div()
            .id("titlebar")
            .role(Role::Banner)
            .aria_label("Title Bar")
            .h(px(h))
            .w_full()
            .flex_none()
            .flex()
            .items_center()
            .justify_between()
            .px_2()
            .bg(c(t.title_bar_background))
            .text_color(c(t.title_bar_foreground))
            .border_b_1()
            .border_color(c(t.border))
            .text_size(px(12.0))
            .child(left)
            // Center: VS Code Command Center pill (Ctrl+P Go to File, '>' Commands, ':' Go to Line)
            .child(
                div()
                    .id("command-center")
                    .role(Role::Button)
                    .aria_label("Go to File or Command Palette (Ctrl+P)")
                    .h(px(22.0))
                    .px_3()
                    .min_w(px(if compact { 120.0 } else { 220.0 }))
                    .max_w(px(460.0))
                    .flex_shrink(1.0)
                    .overflow_hidden()
                    .flex()
                    .items_center()
                    .justify_center()
                    .gap_2()
                    .rounded(px(6.0))
                    .bg(c(t.input_background))
                    .border_1()
                    .border_color(c(t.input_border))
                    .hover(|s| {
                        s.border_color(c(t.focus_border))
                            .bg(c(t.quick_input_background))
                    })
                    .cursor_pointer()
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.workbench.open_quick_open();
                        window.focus(&this.focus_handle, cx);
                        cx.notify();
                    }))
                    .child(icon_svg(Icon::Search, 13.0, t.description_foreground))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_color(c(t.title_bar_foreground))
                            .child(ws_name),
                    )
                    .when(!compact, |d| {
                        d.child(
                            div()
                                .flex_none()
                                .whitespace_nowrap()
                                .text_size(px(11.0))
                                .text_color(c(t.input_placeholder_foreground))
                                .child("Ctrl+P"),
                        )
                    }),
            )
            // Right: Sleek VS Code layout & theme vector toggles
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(2.0))
                    .child(
                        div()
                            .id("toggle-sidebar-btn")
                            .group("tb-sidebar")
                            .role(Role::Button)
                            .aria_label("Toggle Primary Side Bar (Ctrl+B)")
                            .w(px(26.0))
                            .h(px(24.0))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(px(4.0))
                            .hover(|s| s.bg(c(t.list_hover_background)))
                            .cursor_pointer()
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.workbench.layout.toggle_sidebar();
                                window.focus(&this.focus_handle, cx);
                                cx.notify();
                            }))
                            .child(icon_svg_group_hover(
                                if sidebar_open {
                                    Icon::SidebarLeftOn
                                } else {
                                    Icon::SidebarLeftOff
                                },
                                16.0,
                                if sidebar_open {
                                    t.activity_bar_foreground
                                } else {
                                    t.activity_bar_inactive_foreground
                                },
                                t.activity_bar_foreground,
                                "tb-sidebar",
                            )),
                    )
                    .child(
                        div()
                            .id("toggle-panel-btn")
                            .group("tb-panel")
                            .role(Role::Button)
                            .aria_label("Toggle Bottom Panel (Ctrl+J)")
                            .w(px(26.0))
                            .h(px(24.0))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(px(4.0))
                            .hover(|s| s.bg(c(t.list_hover_background)))
                            .cursor_pointer()
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.workbench.layout.toggle_panel();
                                window.focus(&this.focus_handle, cx);
                                cx.notify();
                            }))
                            .child(icon_svg_group_hover(
                                if panel_open {
                                    Icon::PanelBottomOn
                                } else {
                                    Icon::PanelBottomOff
                                },
                                16.0,
                                if panel_open {
                                    t.activity_bar_foreground
                                } else {
                                    t.activity_bar_inactive_foreground
                                },
                                t.activity_bar_foreground,
                                "tb-panel",
                            )),
                    )
                    .child(
                        div()
                            .id("toggle-terminal-btn")
                            .group("tb-terminal")
                            .role(Role::Button)
                            .aria_label("Toggle Terminal (Ctrl+`)")
                            .h(px(24.0))
                            .px(px(6.0))
                            .flex()
                            .items_center()
                            .justify_center()
                            .gap(px(4.0))
                            .rounded(px(4.0))
                            .text_size(px(11.0))
                            .font_weight(FontWeight::MEDIUM)
                            .bg(c(if term_open {
                                t.list_active_selection_background
                            } else {
                                RgbaColor(0)
                            }))
                            .text_color(c(if term_open {
                                t.activity_bar_foreground
                            } else {
                                t.activity_bar_inactive_foreground
                            }))
                            .hover(|s| {
                                s.bg(c(t.list_hover_background))
                                    .text_color(c(t.activity_bar_foreground))
                            })
                            .cursor_pointer()
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.toggle_terminal_panel(window, cx);
                            }))
                            .child(icon_svg_group_hover(
                                Icon::Terminal,
                                15.0,
                                if term_open {
                                    t.activity_bar_foreground
                                } else {
                                    t.activity_bar_inactive_foreground
                                },
                                t.activity_bar_foreground,
                                "tb-terminal",
                            ))
                            .when(!compact, |d| d.child("Terminal")),
                    )
                    .child(
                        div()
                            .id("toggle-theme-btn")
                            .group("tb-theme")
                            .role(Role::Button)
                            .aria_label("Toggle Dark / Light Modern Theme")
                            .w(px(26.0))
                            .h(px(24.0))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(px(4.0))
                            .hover(|s| s.bg(c(t.list_hover_background)))
                            .cursor_pointer()
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.workbench.toggle_theme();
                                this.shape_cache.clear();
                                window.focus(&this.focus_handle, cx);
                                cx.notify();
                            }))
                            .child(icon_svg_group_hover(
                                theme_icon,
                                15.0,
                                t.activity_bar_inactive_foreground,
                                t.activity_bar_foreground,
                                "tb-theme",
                            )),
                    ),
            )
    }

    fn render_activity_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let t = self.workbench.theme;
        let compact = self.workbench.layout.breakpoint == Breakpoint::Compact;
        let w = if compact {
            metrics::ACTIVITYBAR_COMPACT_WIDTH
        } else {
            metrics::ACTIVITYBAR_WIDTH
        };
        let icon_px = if compact { 20.0 } else { 24.0 };
        let active = self.workbench.layout.active_activity;
        let sidebar_open = self.workbench.layout.is_sidebar_docked()
            || self.workbench.layout.is_sidebar_overlay();
        let term_open = (self.workbench.layout.is_panel_docked()
            || self.workbench.layout.overlay == OverlayKind::PanelDrawer)
            && self.workbench.layout.panel_tab == PanelTab::Terminal;
        let term_alive = self.terminal.any_alive();

        // VS Code exact active indicator: 2px absolute vertical bar on the left edge so the
        // 24×24 vector icon stays dead-center without shifting 2px right.
        let active_bar = || {
            div()
                .absolute()
                .left_0()
                .top_0()
                .bottom_0()
                .w(px(metrics::ACTIVITYBAR_ACTIVE_BORDER))
                .bg(c(t.activity_bar_active_border))
        };

        let item = |id: &'static str,
                    label: &'static str,
                    icon: Icon,
                    view: ActivityView,
                    cx: &mut Context<Self>| {
            let is_active = active == view && sidebar_open;
            let color = if is_active {
                t.activity_bar_foreground
            } else {
                t.activity_bar_inactive_foreground
            };
            let mut el = div()
                .id(id)
                .group(id)
                .role(Role::Button)
                .aria_label(label)
                .relative()
                .w(px(w))
                .h(px(metrics::ACTIVITYBAR_ITEM_SIZE))
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.workbench.click_activity(view);
                    if view == ActivityView::Search {
                        this.workbench.open_find(false);
                    }
                    window.focus(&this.focus_handle, cx);
                    cx.notify();
                }));
            if is_active {
                el = el.child(active_bar());
            }
            el.child(icon_svg_group_hover(
                icon,
                icon_px,
                color,
                t.activity_bar_foreground,
                id,
            ))
        };

        div()
            .id("activity-bar")
            .role(Role::Navigation)
            .aria_label("Activity Bar")
            .w(px(w))
            .h_full()
            .flex_none()
            .flex()
            .flex_col()
            .items_center()
            .justify_between()
            .bg(c(t.activity_bar_background))
            .border_r_1()
            .border_color(c(t.border))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .child(item(
                        "act-explorer",
                        "Explorer (Ctrl+B)",
                        Icon::Explorer,
                        ActivityView::Explorer,
                        cx,
                    ))
                    .child(item(
                        "act-search",
                        "Search (Ctrl+F)",
                        Icon::Search,
                        ActivityView::Search,
                        cx,
                    ))
                    .child(item(
                        "act-problems",
                        "Problems (Ctrl+J)",
                        Icon::Problems,
                        ActivityView::Problems,
                        cx,
                    ))
                    .child({
                        let color = if term_open {
                            t.activity_bar_foreground
                        } else {
                            t.activity_bar_inactive_foreground
                        };
                        let mut el = div()
                            .id("act-terminal")
                            .group("act-terminal")
                            .role(Role::Button)
                            .aria_label("Terminal (Ctrl+`)")
                            .relative()
                            .w(px(w))
                            .h(px(metrics::ACTIVITYBAR_ITEM_SIZE))
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.toggle_terminal_panel(window, cx);
                            }));
                        if term_open {
                            el = el.child(active_bar());
                        }
                        el = el.child(icon_svg_group_hover(
                            Icon::Terminal,
                            icon_px,
                            color,
                            t.activity_bar_foreground,
                            "act-terminal",
                        ));
                        if term_alive {
                            el = el.child(
                                div()
                                    .absolute()
                                    .right(px(8.0))
                                    .bottom(px(9.0))
                                    .w(px(7.0))
                                    .h(px(7.0))
                                    .rounded_full()
                                    .bg(c(RgbaColor::rgb(0x23D18B)))
                                    .border_1()
                                    .border_color(c(t.activity_bar_background)),
                            );
                        }
                        el
                    }),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .pb_1()
                    .child({
                        let telemetry_on = self.workbench.layout.show_frame_telemetry;
                        div()
                            .id("act-telemetry")
                            .group("act-telemetry")
                            .role(Role::Button)
                            .aria_label("Toggle 120 Hz Telemetry (F12)")
                            .w(px(w))
                            .h(px(metrics::ACTIVITYBAR_ITEM_SIZE))
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.workbench.layout.show_frame_telemetry =
                                    !this.workbench.layout.show_frame_telemetry;
                                window.focus(&this.focus_handle, cx);
                                cx.notify();
                            }))
                            .child(icon_svg_group_hover(
                                Icon::Telemetry,
                                icon_px - 2.0,
                                if telemetry_on {
                                    t.focus_border
                                } else {
                                    t.activity_bar_inactive_foreground
                                },
                                t.activity_bar_foreground,
                                "act-telemetry",
                            ))
                    })
                    .child(
                        div()
                            .id("act-commands")
                            .group("act-commands")
                            .role(Role::Button)
                            .aria_label("Manage / Command Palette (Ctrl+Shift+P)")
                            .w(px(w))
                            .h(px(metrics::ACTIVITYBAR_ITEM_SIZE))
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.workbench.open_command_palette();
                                window.focus(&this.focus_handle, cx);
                                cx.notify();
                            }))
                            .child(icon_svg_group_hover(
                                Icon::Settings,
                                icon_px - 1.0,
                                t.activity_bar_inactive_foreground,
                                t.activity_bar_foreground,
                                "act-commands",
                            )),
                    ),
            )
    }

    fn render_sidebar_contents(&self, width_px: f32, cx: &mut Context<Self>) -> impl IntoElement {
        let t = self.workbench.theme;

        if self.workbench.layout.active_activity == ActivityView::Search {
            let ws_q = if self.workbench.workspace_search_query.is_empty() {
                "Search across workspace (Enter)...".to_owned()
            } else {
                self.workbench.workspace_search_query.clone()
            };
            let ws_status = self
                .workbench
                .workspace_search_status
                .clone()
                .unwrap_or_else(|| "Ctrl+Shift+F searches workspace · Ctrl+F searches active file".to_owned());

            let mut results_list = div()
                .id("workspace-search-results")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .flex()
                .flex_col()
                .gap(px(2.0))
                .px_2()
                .pb_3();

            for (idx, m) in self
                .workbench
                .workspace_search_results
                .iter()
                .take(150)
                .enumerate()
            {
                let path = m.path.clone();
                let line_1based = m.line_1based;
                let file_lbl = format!("{}:{}", m.rel_path, m.line_1based);
                let snippet = m.preview.clone();
                results_list = results_list.child(
                    div()
                        .id(("ws-search-hit", idx))
                        .role(Role::MenuItem)
                        .aria_label(SharedString::from(file_lbl.clone()))
                        .px_2()
                        .py(px(4.0))
                        .rounded(px(4.0))
                        .overflow_hidden()
                        .flex()
                        .flex_col()
                        .gap(px(1.0))
                        .cursor_pointer()
                        .hover(|s| s.bg(c(t.list_hover_background)))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.workbench.open_file_at_line(path.clone(), line_1based);
                            window.focus(&this.focus_handle, cx);
                            cx.notify();
                        }))
                        .child(
                            div()
                                .truncate()
                                .text_size(px(11.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(c(t.focus_border))
                                .child(file_lbl),
                        )
                        .child(
                            div()
                                .truncate()
                                .font_family("monospace")
                                .text_size(px(11.0))
                                .text_color(c(t.side_bar_foreground))
                                .child(snippet),
                        ),
                );
            }

            return div()
                .id("primary-sidebar")
                .role(Role::Region)
                .aria_label("Search Sidebar")
                .w(px(width_px))
                .h_full()
                .flex_none()
                .flex()
                .flex_col()
                .bg(c(t.side_bar_background))
                .child(
                    div()
                        .h(px(metrics::SIDEBAR_HEADER_HEIGHT))
                        .flex_none()
                        .px_3()
                        .flex()
                        .items_center()
                        .justify_between()
                        .text_size(px(11.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(c(t.side_bar_title_foreground))
                        .child("SEARCH IN FILES")
                        .child(
                            div()
                                .id("sidebar-active-find-btn")
                                .role(Role::Button)
                                .aria_label("Find in Active File (Ctrl+F)")
                                .px_1()
                                .rounded(px(3.0))
                                .text_size(px(10.5))
                                .hover(|s| s.bg(c(t.list_hover_background)))
                                .cursor_pointer()
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.workbench.open_find(false);
                                    window.focus(&this.focus_handle, cx);
                                    cx.notify();
                                }))
                                .child("Ctrl+F"),
                        ),
                )
                .child(
                    div()
                        .flex_none()
                        .px_3()
                        .py_2()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_1()
                                .child(
                                    div()
                                        .id("sidebar-workspace-search-input")
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .px_2()
                                        .py(px(5.0))
                                        .rounded(px(4.0))
                                        .bg(c(t.input_background))
                                        .border_1()
                                        .border_color(c(
                                            if self.workbench.layout.focus
                                                == FocusTarget::WorkspaceSearchInput
                                            {
                                                t.focus_border
                                            } else {
                                                t.input_border
                                            },
                                        ))
                                        .text_size(px(12.0))
                                        .text_color(c(
                                            if self.workbench.workspace_search_query.is_empty() {
                                                t.input_placeholder_foreground
                                            } else {
                                                t.quick_input_foreground
                                            },
                                        ))
                                        .cursor_text()
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.workbench.layout.focus =
                                                FocusTarget::WorkspaceSearchInput;
                                            window.focus(&this.focus_handle, cx);
                                            cx.notify();
                                        }))
                                        .child(ws_q),
                                )
                                .child(
                                    div()
                                        .id("sidebar-workspace-search-go")
                                        .role(Role::Button)
                                        .aria_label("Run Workspace Search")
                                        .px_2()
                                        .py(px(5.0))
                                        .rounded(px(4.0))
                                        .bg(c(t.button_background))
                                        .text_color(c(t.button_foreground))
                                        .hover(|s| s.bg(c(t.button_hover_background)))
                                        .text_size(px(11.5))
                                        .cursor_pointer()
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.workbench.run_workspace_search();
                                            window.focus(&this.focus_handle, cx);
                                            cx.notify();
                                        }))
                                        .child("Go"),
                                ),
                        )
                        .child(
                            div()
                                .text_size(px(11.0))
                                .text_color(c(t.description_foreground))
                                .child(ws_status),
                        ),
                )
                .child(results_list);
        }

        let active_path = self.workbench.active_buffer_info().and_then(|i| i.path);
        let ws_title = self
            .workbench
            .workspace_root
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("WORKSPACE")
            .to_uppercase();

        let start = self
            .workbench
            .explorer_scroll_row
            .min(self.workbench.explorer_rows.len());
        let rows: Vec<_> = self
            .workbench
            .explorer_rows
            .iter()
            .skip(start)
            .take(80)
            .cloned()
            .collect();

        let mut list = div()
            .id("explorer-tree")
            .role(Role::Tree)
            .aria_label("Workspace Files")
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .overflow_hidden()
            .on_scroll(cx.listener(Self::on_explorer_scroll));

        if rows.is_empty() {
            list = list.child(
                div()
                    .p_3()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .text_size(px(12.0))
                    .text_color(c(t.description_foreground))
                    .child("No files loaded in folder.")
                    .child(
                        div()
                            .id("empty-open-folder-btn")
                            .role(Role::Button)
                            .aria_label("Open Folder")
                            .px_3()
                            .py(px(5.0))
                            .rounded(px(4.0))
                            .bg(c(t.button_background))
                            .text_color(c(t.button_foreground))
                            .hover(|s| s.bg(c(t.button_hover_background)))
                            .cursor_pointer()
                            .flex()
                            .justify_center()
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.workbench.execute_command("file.openFolder");
                                this.process_effects(cx);
                                cx.notify();
                            }))
                            .child("Open Folder"),
                    ),
            );
        } else {
            for (i, row) in rows.into_iter().enumerate() {
                let is_dir = row.entry.kind == FsEntryKind::Directory;
                let is_selected = !is_dir && active_path.as_deref() == Some(row.entry.path.as_path());
                let indent = px(10.0 + row.depth as f32 * metrics::TREE_INDENT_PX);
                let path = row.entry.path.clone();
                let name = row.entry.name.clone();

                let icon_el = if is_dir {
                    div()
                        .flex_none()
                        .flex()
                        .items_center()
                        .gap(px(3.0))
                        .child(icon_svg(
                            if row.expanded {
                                Icon::ChevronDown
                            } else {
                                Icon::ChevronRight
                            },
                            14.0,
                            t.description_foreground,
                        ))
                        .child(icon_svg(
                            if row.expanded {
                                Icon::FolderOpen
                            } else {
                                Icon::Folder
                            },
                            15.0,
                            t.side_bar_foreground,
                        ))
                } else {
                    let (_, color) = file_badge(&name);
                    div()
                        .w(px(18.0))
                        .flex_none()
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(icon_svg(
                            match Path::new(&row.entry.name)
                                .extension()
                                .and_then(|e| e.to_str())
                                .unwrap_or("")
                                .to_ascii_lowercase()
                                .as_str()
                            {
                                "rs" | "ts" | "tsx" | "js" | "jsx" | "mjs" | "cjs" | "py" | "c"
                                | "h" | "cpp" | "hpp" | "go" | "sh" | "html" | "astro" | "css" => {
                                    Icon::FileCode
                                }
                                "json" | "jsonc" | "toml" | "yaml" | "yml" => Icon::FileJson,
                                "md" | "mdx" | "markdown" => Icon::FileMarkdown,
                                "wasm" | "pdf" | "png" | "jpg" | "exe" | "so" | "dll" | "bin" => {
                                    Icon::FileBinary
                                }
                                _ => Icon::File,
                            },
                            14.0,
                            color,
                        ))
                };

                let path_ctx = path.clone();
                list = list.child(
                    div()
                        .id(("explorer-row", start + i))
                        .role(Role::TreeItem)
                        .aria_label(SharedString::from(name.clone()))
                        .h(px(metrics::TREE_ROW_HEIGHT))
                        .mx(px(4.0))
                        .rounded(px(4.0))
                        .flex_none()
                        .overflow_hidden()
                        .pl(indent)
                        .pr_2()
                        .flex()
                        .items_center()
                        .gap(px(5.0))
                        .text_size(px(13.0))
                        .border_l_2()
                        .border_color(c(if is_selected {
                            t.focus_border
                        } else {
                            t.side_bar_background
                        }))
                        .bg(c(if is_selected {
                            t.list_active_selection_background
                        } else {
                            t.side_bar_background
                        }))
                        .text_color(c(if is_selected {
                            t.list_active_selection_foreground
                        } else {
                            t.side_bar_foreground
                        }))
                        .hover(|s| {
                            if is_selected {
                                s
                            } else {
                                s.bg(c(t.list_hover_background))
                                    .text_color(c(t.tab_active_foreground))
                                    .border_color(c(t.list_hover_background))
                            }
                        })
                        .cursor_pointer()
                        .on_mouse_down(
                            MouseButton::Right,
                            cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                                cx.stop_propagation();
                                this.menubar.close();
                                this.context_menu = Some(ContextMenuState {
                                    x: f32::from(ev.position.x),
                                    y: f32::from(ev.position.y),
                                    target: ContextMenuTarget::Explorer {
                                        path: path_ctx.clone(),
                                        is_dir,
                                    },
                                });
                                cx.notify();
                            }),
                        )
                        .on_click(cx.listener(move |this, _, window, cx| {
                            if is_dir {
                                this.workbench.toggle_explorer_dir(path.clone());
                            } else {
                                this.workbench.open_file_async(path.clone());
                                this.workbench.layout.focus = FocusTarget::Editor;
                                window.focus(&this.focus_handle, cx);
                            }
                            cx.notify();
                        }))
                        .child(icon_el)
                        .child(div().flex_1().min_w_0().truncate().child(name)),
                );
            }
        }

        div()
            .id("primary-sidebar")
            .role(Role::Region)
            .aria_label("Explorer Sidebar")
            .w(px(width_px))
            .h_full()
            .flex_none()
            .flex()
            .flex_col()
            .bg(c(t.side_bar_background))
            .child(
                div()
                    .h(px(metrics::SIDEBAR_HEADER_HEIGHT))
                    .flex_none()
                    .px_3()
                    .flex()
                    .items_center()
                    .justify_between()
                    .text_size(px(11.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(c(t.side_bar_title_foreground))
                    .child("EXPLORER")
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(2.0))
                            .child(
                                div()
                                    .id("sidebar-new-file")
                                    .group("sidebar-new-file")
                                    .role(Role::Button)
                                    .aria_label("New File in Workspace")
                                    .w(px(22.0))
                                    .h(px(22.0))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .rounded(px(3.0))
                                    .hover(|s| s.bg(c(t.list_hover_background)))
                                    .cursor_pointer()
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        let dir = this.workbench.workspace_root.clone();
                                        this.explorer_prompt = Some(ExplorerPromptState {
                                            kind: ExplorerPromptKind::NewFile(dir),
                                            input: String::new(),
                                        });
                                        this.workbench.layout.focus = FocusTarget::Sidebar;
                                        window.focus(&this.focus_handle, cx);
                                        cx.notify();
                                    }))
                                    .child(icon_svg_group_hover(
                                        Icon::NewFile,
                                        14.0,
                                        t.description_foreground,
                                        t.side_bar_title_foreground,
                                        "sidebar-new-file",
                                    )),
                            )
                            .child(
                                div()
                                    .id("sidebar-new-folder")
                                    .group("sidebar-new-folder")
                                    .role(Role::Button)
                                    .aria_label("New Folder in Workspace")
                                    .w(px(22.0))
                                    .h(px(22.0))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .rounded(px(3.0))
                                    .hover(|s| s.bg(c(t.list_hover_background)))
                                    .cursor_pointer()
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        let dir = this.workbench.workspace_root.clone();
                                        this.explorer_prompt = Some(ExplorerPromptState {
                                            kind: ExplorerPromptKind::NewFolder(dir),
                                            input: String::new(),
                                        });
                                        this.workbench.layout.focus = FocusTarget::Sidebar;
                                        window.focus(&this.focus_handle, cx);
                                        cx.notify();
                                    }))
                                    .child(icon_svg_group_hover(
                                        Icon::NewFolder,
                                        14.0,
                                        t.description_foreground,
                                        t.side_bar_title_foreground,
                                        "sidebar-new-folder",
                                    )),
                            )
                            .child(
                                div()
                                    .id("sidebar-refresh")
                                    .group("sidebar-refresh")
                                    .role(Role::Button)
                                    .aria_label("Refresh Explorer")
                                    .w(px(22.0))
                                    .h(px(22.0))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .rounded(px(3.0))
                                    .hover(|s| s.bg(c(t.list_hover_background)))
                                    .cursor_pointer()
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        let root = this.workbench.workspace_root.clone();
                                        this.workbench.request_dir_scan(root);
                                        cx.notify();
                                    }))
                                    .child(icon_svg_group_hover(
                                        Icon::Refresh,
                                        14.0,
                                        t.description_foreground,
                                        t.side_bar_title_foreground,
                                        "sidebar-refresh",
                                    )),
                            )
                            .child(
                                div()
                                    .id("sidebar-collapse-all")
                                    .group("sidebar-collapse-all")
                                    .role(Role::Button)
                                    .aria_label("Collapse Folders in Explorer")
                                    .w(px(22.0))
                                    .h(px(22.0))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .rounded(px(3.0))
                                    .hover(|s| s.bg(c(t.list_hover_background)))
                                    .cursor_pointer()
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.workbench.collapse_all_explorer_folders();
                                        cx.notify();
                                    }))
                                    .child(icon_svg_group_hover(
                                        Icon::CollapseAll,
                                        14.0,
                                        t.description_foreground,
                                        t.side_bar_title_foreground,
                                        "sidebar-collapse-all",
                                    )),
                            ),
                    ),
            )
            .when_some(self.explorer_prompt.clone(), |el, prompt| {
                let (title, is_delete) = match &prompt.kind {
                    ExplorerPromptKind::NewFile(_) => ("New file (Enter / Esc)", false),
                    ExplorerPromptKind::NewFolder(_) => ("New folder (Enter / Esc)", false),
                    ExplorerPromptKind::Rename(_) => ("Rename to (Enter / Esc)", false),
                    ExplorerPromptKind::DeleteConfirm(p) => {
                        let _ = p;
                        ("Confirm Delete (Enter / Esc)", true)
                    }
                };
                let display_val = if is_delete {
                    if let ExplorerPromptKind::DeleteConfirm(ref p) = prompt.kind {
                        format!(
                            "Delete '{}'?",
                            p.file_name().and_then(|n| n.to_str()).unwrap_or("item")
                        )
                    } else {
                        String::new()
                    }
                } else if prompt.input.is_empty() {
                    "type name...".to_owned()
                } else {
                    format!("{}|", prompt.input)
                };
                el.child(
                    div()
                        .id("explorer-inline-prompt")
                        .mx_2()
                        .mb_1()
                        .p(px(6.0))
                        .rounded(px(4.0))
                        .bg(c(t.input_background))
                        .border_1()
                        .border_color(c(if is_delete {
                            t.error_foreground
                        } else {
                            t.focus_border
                        }))
                        .flex()
                        .flex_col()
                        .gap(px(3.0))
                        .child(
                            div()
                                .text_size(px(10.0))
                                .text_color(c(t.description_foreground))
                                .child(title),
                        )
                        .child(
                            div()
                                .text_size(px(12.0))
                                .text_color(c(if is_delete {
                                    t.error_foreground
                                } else if prompt.input.is_empty() {
                                    t.input_placeholder_foreground
                                } else {
                                    t.side_bar_foreground
                                }))
                                .truncate()
                                .child(display_val),
                        ),
                )
            })
            .child(
                div()
                    .h(px(22.0))
                    .flex_none()
                    .overflow_hidden()
                    .px_2()
                    .flex()
                    .items_center()
                    .gap_1()
                    .border_t_1()
                    .border_color(c(t.border))
                    .text_size(px(11.0))
                    .font_weight(FontWeight::BOLD)
                    .text_color(c(t.side_bar_title_foreground))
                    .child(div().flex_none().child("▾"))
                    .child(div().flex_1().min_w_0().truncate().child(ws_title)),
            )
            .child(list)
    }

    fn render_tabs_bar(
        &self,
        active_buf_id: Option<BufferId>,
        reader_kind: Option<ReaderKind>,
        view_mode: TabViewMode,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let t = self.workbench.theme;
        let sidebar_used = if self.workbench.layout.is_sidebar_docked() {
            self.workbench.layout.sidebar_width
        } else {
            0.0
        };
        let act_w = if self.workbench.layout.breakpoint == Breakpoint::Compact {
            metrics::ACTIVITYBAR_COMPACT_WIDTH
        } else {
            metrics::ACTIVITYBAR_WIDTH
        };
        let actions_reserve = if reader_kind.is_some_and(ReaderKind::supports_split) {
            210.0
        } else {
            150.0
        };
        let avail_w = (self.workbench.layout.window_width - sidebar_used - act_w - actions_reserve)
            .max(140.0);

        let tab_meta: Vec<(String, bool, f32)> = self
            .workbench
            .tabs
            .iter()
            .map(|tab| {
                let info = self.workbench.kernel.buffer_info(tab.buffer_id).ok();
                let name = info
                    .as_ref()
                    .map(|i| i.name.clone())
                    .unwrap_or_else(|| "untitled".to_owned());
                let dirty = info.as_ref().is_some_and(|i| i.is_dirty);
                let est = (name.len() as f32 * 8.0 + 64.0)
                    .clamp(metrics::TAB_MIN_WIDTH, metrics::TAB_MAX_WIDTH);
                (name, dirty, est)
            })
            .collect();
        let widths: Vec<f32> = tab_meta.iter().map(|(_, _, w)| *w).collect();
        let overflow =
            self.workbench
                .layout
                .compute_tab_overflow(&widths, self.workbench.active_tab, avail_w);

        let mut bar = div()
            .id("tabs-bar")
            .role(Role::TabList)
            .aria_label("Open Editors")
            .h(px(metrics::TABS_HEIGHT))
            .w_full()
            .flex_none()
            .overflow_hidden()
            .flex()
            .items_center()
            .bg(c(t.tabs_background))
            .border_b_1()
            .border_color(c(t.border));

        for idx in overflow.visible_indices {
            let (name, dirty, _) = &tab_meta[idx];
            let is_active = idx == self.workbench.active_tab;
            let (badge, badge_color) = file_badge(name);

            let mut tab_el = div()
                .id(("editor-tab", idx))
                .role(Role::Tab)
                .aria_label(SharedString::from(name.clone()))
                .h(px(metrics::TABS_HEIGHT))
                .min_w(px(metrics::TAB_MIN_WIDTH))
                .max_w(px(metrics::TAB_MAX_WIDTH))
                .flex_none()
                .overflow_hidden()
                .px_3()
                .flex()
                .items_center()
                .justify_between()
                .gap_2()
                .text_size(px(13.0))
                .cursor_pointer()
                .border_r_1()
                .border_color(c(t.border))
                .bg(c(if is_active {
                    t.tab_active_background
                } else {
                    t.tab_inactive_background
                }))
                .text_color(c(if is_active {
                    t.tab_active_foreground
                } else {
                    t.tab_inactive_foreground
                }))
                .hover(|s| {
                    if is_active {
                        s
                    } else {
                        s.bg(c(t.tab_hover_background))
                    }
                })
                .on_mouse_down(
                    MouseButton::Middle,
                    cx.listener(move |this, _, window, cx| {
                        cx.stop_propagation();
                        this.workbench.request_close_tab(idx);
                        this.prune_reader_states();
                        window.focus(&this.focus_handle, cx);
                        cx.notify();
                    }),
                )
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                        cx.stop_propagation();
                        this.menubar.close();
                        this.context_menu = Some(ContextMenuState {
                            x: f32::from(ev.position.x),
                            y: f32::from(ev.position.y),
                            target: ContextMenuTarget::Tab(idx),
                        });
                        cx.notify();
                    }),
                )
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.workbench.active_tab = idx;
                    this.workbench.layout.focus = FocusTarget::Editor;
                    window.focus(&this.focus_handle, cx);
                    cx.notify();
                }));
            if is_active {
                tab_el = tab_el
                    .border_t(px(metrics::TAB_ACTIVE_TOP_BORDER))
                    .border_color(c(t.tab_active_border_top));
            }
            tab_el = tab_el
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .overflow_hidden()
                        .child(
                            div()
                                .flex_none()
                                .text_size(px(9.0))
                                .font_weight(FontWeight::BOLD)
                                .text_color(c(badge_color))
                                .child(badge),
                        )
                        .child(div().flex_1().min_w_0().truncate().child(name.clone())),
                )
                .child(
                    div()
                        .id(("close-tab", idx))
                        .role(Role::Button)
                        .aria_label(if *dirty {
                            "Unsaved Changes — Click to Close Tab"
                        } else {
                            "Close Tab"
                        })
                        .w(px(20.0))
                        .h(px(20.0))
                        .flex_none()
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(5.0))
                        .hover(|s| s.bg(c(t.list_hover_background)))
                        .cursor_pointer()
                        .on_mouse_down(MouseButton::Left, |_, _, cx| {
                            cx.stop_propagation();
                        })
                        .on_click(cx.listener(move |this, _, window, cx| {
                            cx.stop_propagation();
                            this.workbench.request_close_tab(idx);
                            this.prune_reader_states();
                            window.focus(&this.focus_handle, cx);
                            cx.notify();
                        }))
                        .child(if *dirty {
                            icon_svg(Icon::DirtyDot, 12.0, t.focus_border)
                        } else {
                            icon_svg(
                                Icon::Close,
                                13.0,
                                if is_active {
                                    t.tab_active_foreground
                                } else {
                                    t.description_foreground
                                },
                            )
                        }),
                );
            bar = bar.child(tab_el);
        }

        bar = bar.child(
            div()
                .id("add-tab-btn")
                .role(Role::Button)
                .aria_label("New Untitled Tab (Ctrl+N)")
                .w(px(26.0))
                .h(px(26.0))
                .ml_1()
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(5.0))
                .hover(|s| s.bg(c(t.list_hover_background)))
                .cursor_pointer()
                .on_click(cx.listener(|this, _, window, cx| {
                    this.workbench.new_untitled_tab();
                    window.focus(&this.focus_handle, cx);
                    cx.notify();
                }))
                .child(icon_svg(Icon::Plus, 14.0, t.tab_inactive_foreground)),
        );

        if !self.workbench.tabs.is_empty() {
            let total_tabs = self.workbench.tabs.len();
            let hidden = overflow.overflow_indices.len();
            let label = if hidden > 0 {
                format!("{total_tabs} (+{hidden}) ▾")
            } else {
                format!("{total_tabs} ▾")
            };
            bar = bar.child(
                div()
                    .id("tab-overflow-btn")
                    .role(Role::Button)
                    .aria_label("Open Tabs Menu")
                    .h_full()
                    .px_2()
                    .flex()
                    .items_center()
                    .text_size(px(11.5))
                    .text_color(c(if self.workbench.layout.overlay == OverlayKind::TabOverflowMenu {
                        t.tab_active_foreground
                    } else {
                        t.tab_inactive_foreground
                    }))
                    .hover(|s| {
                        s.bg(c(t.list_hover_background))
                            .text_color(c(t.tab_active_foreground))
                    })
                    .cursor_pointer()
                    .on_click(cx.listener(|this, _, _, cx| {
                        if this.workbench.layout.overlay == OverlayKind::TabOverflowMenu {
                            this.workbench.layout.dismiss_overlay();
                        } else {
                            this.workbench.layout.overlay = OverlayKind::TabOverflowMenu;
                        }
                        cx.notify();
                    }))
                    .child(label),
            );
        }

        // Right-aligned VS Code Editor Actions strip (Code / Split / Native Pure-Rust Reader)
        // Double-clicking the empty tab-bar spacer opens a fresh untitled tab (VS Code behavior).
        bar = bar.child(
            div()
                .id("tab-bar-empty-spacer")
                .flex_1()
                .h_full()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, ev: &MouseDownEvent, window, cx| {
                        if ev.click_count >= 2 {
                            this.workbench.new_untitled_tab();
                            this.workbench.layout.focus = FocusTarget::Editor;
                            window.focus(&this.focus_handle, cx);
                            cx.notify();
                        }
                    }),
                ),
        );
        if let Some(buf_id) = active_buf_id {
            let preview_label = reader_kind
                .map(ReaderKind::button_label)
                .unwrap_or("Hex");
            let show_split = reader_kind.is_some_and(ReaderKind::supports_split);
            let is_editor = view_mode == TabViewMode::Editor;
            let is_split = view_mode == TabViewMode::SplitPreview;
            let is_preview = view_mode == TabViewMode::Preview;

            let mut actions_strip = div()
                .id("editor-actions-strip")
                .flex_none()
                .flex()
                .items_center()
                .gap(px(2.0))
                .px_2()
                .child(
                    div()
                        .id("mode-btn-code")
                        .role(Role::Button)
                        .aria_label("Code Editor View")
                        .px_2()
                        .py(px(3.0))
                        .rounded(px(4.0))
                        .text_size(px(11.5))
                        .cursor_pointer()
                        .bg(c(if is_editor {
                            t.tab_active_background
                        } else {
                            t.tabs_background
                        }))
                        .text_color(c(if is_editor {
                            t.tab_active_foreground
                        } else {
                            t.tab_inactive_foreground
                        }))
                        .border_1()
                        .border_color(c(if is_editor {
                            t.focus_border
                        } else {
                            t.tabs_background
                        }))
                        .hover(|s| s.bg(c(t.list_hover_background)))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.reader_state_mut(buf_id).mode = TabViewMode::Editor;
                            this.workbench.layout.focus = FocusTarget::Editor;
                            window.focus(&this.focus_handle, cx);
                            cx.notify();
                        }))
                        .child("≡ Code"),
                );

            if show_split {
                actions_strip = actions_strip.child(
                    div()
                        .id("mode-btn-split")
                        .role(Role::Button)
                        .aria_label("Split Live Preview (Ctrl+Alt+V)")
                        .px_2()
                        .py(px(3.0))
                        .rounded(px(4.0))
                        .text_size(px(11.5))
                        .cursor_pointer()
                        .bg(c(if is_split {
                            t.tab_active_background
                        } else {
                            t.tabs_background
                        }))
                        .text_color(c(if is_split {
                            t.tab_active_foreground
                        } else {
                            t.tab_inactive_foreground
                        }))
                        .border_1()
                        .border_color(c(if is_split {
                            t.focus_border
                        } else {
                            t.tabs_background
                        }))
                        .hover(|s| s.bg(c(t.list_hover_background)))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.reader_state_mut(buf_id).mode = TabViewMode::SplitPreview;
                            this.workbench.layout.focus = FocusTarget::Editor;
                            window.focus(&this.focus_handle, cx);
                            cx.notify();
                        }))
                        .child("◫ Split"),
                );
            }

            actions_strip = actions_strip
                .child(
                    div()
                        .id("mode-btn-preview")
                        .role(Role::Button)
                        .aria_label("Toggle Native Reader Preview (Ctrl+Shift+V)")
                        .px_2()
                        .py(px(3.0))
                        .rounded(px(4.0))
                        .text_size(px(11.5))
                        .cursor_pointer()
                        .bg(c(if is_preview {
                            t.tab_active_background
                        } else {
                            t.tabs_background
                        }))
                        .text_color(c(if is_preview {
                            t.tab_active_foreground
                        } else {
                            t.tab_inactive_foreground
                        }))
                        .border_1()
                        .border_color(c(if is_preview {
                            t.focus_border
                        } else {
                            t.tabs_background
                        }))
                        .hover(|s| s.bg(c(t.list_hover_background)))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.reader_state_mut(buf_id).mode = TabViewMode::Preview;
                            window.focus(&this.focus_handle, cx);
                            cx.notify();
                        }))
                        .child(format!("◉ {preview_label}")),
                )
                .child({
                    let editor_split_on = self.split_editor_buffer.is_some();
                    div()
                        .id("split-editor-btn")
                        .group("split-editor-btn")
                        .role(Role::Button)
                        .aria_label("Split Editor Right (Ctrl+\\)")
                        .w(px(26.0))
                        .h(px(24.0))
                        .ml(px(2.0))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(4.0))
                        .cursor_pointer()
                        .bg(c(if editor_split_on {
                            t.list_active_selection_background
                        } else {
                            RgbaColor(0)
                        }))
                        .hover(|s| s.bg(c(t.list_hover_background)))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.toggle_split_editor();
                            window.focus(&this.focus_handle, cx);
                            cx.notify();
                        }))
                        .child(icon_svg_group_hover(
                            Icon::SplitHorizontal,
                            15.0,
                            if editor_split_on {
                                t.tab_active_foreground
                            } else {
                                t.tab_inactive_foreground
                            },
                            t.tab_active_foreground,
                            "split-editor-btn",
                        ))
                });

            bar = bar.child(actions_strip);
        }

        bar
    }

    fn render_breadcrumbs(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let t = self.workbench.theme;
        let entries = self.workbench.active_breadcrumb_entries();
        let mut row = div()
            .id("breadcrumbs")
            .h(px(metrics::BREADCRUMBS_HEIGHT))
            .w_full()
            .flex_none()
            .overflow_hidden()
            .px_3()
            .flex()
            .items_center()
            .gap(px(4.0))
            .bg(c(t.editor_background))
            .text_color(c(t.description_foreground))
            .text_size(px(12.0));

        for (i, (label, dir_opt)) in entries.into_iter().enumerate() {
            if i > 0 {
                row = row.child(
                    div()
                        .text_color(c(t.description_foreground))
                        .opacity(0.6)
                        .child("›"),
                );
            }
            if let Some(dir_path) = dir_opt {
                row = row.child(
                    div()
                        .id(("breadcrumb-dir", i))
                        .px(px(4.0))
                        .py(px(1.0))
                        .rounded(px(3.0))
                        .cursor_pointer()
                        .hover(|s| {
                            s.bg(c(t.list_hover_background))
                                .text_color(c(t.editor_foreground))
                        })
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.workbench.reveal_dir_in_explorer(&dir_path);
                            window.focus(&this.focus_handle, cx);
                            cx.notify();
                        }))
                        .child(label),
                );
            } else {
                row = row.child(
                    div()
                        .px(px(2.0))
                        .text_color(c(t.editor_foreground))
                        .truncate()
                        .child(label),
                );
            }
        }
        row
    }

    fn render_non_modal_banners(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let t = self.workbench.theme;
        let mut container = div().flex().flex_col().flex_none().w_full();
        let Some(info) = self.workbench.active_buffer_info() else {
            return container;
        };

        if let Some(pending_rec) = self
            .workbench
            .active_tab()
            .and_then(|tab| tab.pending_recovery.as_ref())
        {
            let is_partial = pending_rec.partial_recovery;
            let banner_msg = if is_partial {
                format!(
                    "⚠ Partial crash recovery available (journal truncated/corrupted — {} tail bytes discarded; verify before saving)",
                    pending_rec.discarded_tail_bytes
                )
            } else {
                "Crash recovery journal found (DRMJRN03) — unsaved edits from a previous session can be restored".to_owned()
            };
            container = container.child(
                div()
                    .id("crash-recovery-banner")
                    .w_full()
                    .px_3()
                    .py_1()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .bg(c(t.quick_input_background))
                    .border_b_1()
                    .border_color(c(t.border))
                    .text_size(px(12.0))
                    .text_color(c(if is_partial {
                        t.error_foreground
                    } else {
                        t.warning_foreground
                    }))
                    .child(banner_msg)
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .id("recover-journal-btn")
                                    .role(Role::Button)
                                    .aria_label("Recover Unsaved Edits")
                                    .px_2()
                                    .py(px(2.0))
                                    .rounded(px(4.0))
                                    .bg(c(t.button_background))
                                    .text_color(c(t.button_foreground))
                                    .hover(|s| s.bg(c(t.button_hover_background)))
                                    .cursor_pointer()
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        match this.workbench.restore_active_recovery() {
                                            Ok(_) => {
                                                this.shape_cache.clear();
                                                this.prune_reader_states();
                                                let msg = this.workbench.status_message.clone();
                                                this.show_toast(msg, is_partial);
                                            }
                                            Err(err) => {
                                                this.show_toast(
                                                    format!("Recovery failed: {err}"),
                                                    true,
                                                );
                                            }
                                        }
                                        window.focus(&this.focus_handle, cx);
                                        cx.notify();
                                    }))
                                    .child(if is_partial {
                                        "Recover Partial Edits"
                                    } else {
                                        "Recover Unsaved Edits"
                                    }),
                            )
                            .child(
                                div()
                                    .id("discard-journal-btn")
                                    .role(Role::Button)
                                    .aria_label("Discard Recovery Snapshot")
                                    .px_2()
                                    .py(px(2.0))
                                    .rounded(px(4.0))
                                    .bg(c(t.input_background))
                                    .text_color(c(t.description_foreground))
                                    .hover(|s| s.bg(c(t.list_hover_background)))
                                    .cursor_pointer()
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.workbench.discard_active_recovery();
                                        this.show_toast(
                                            "Discarded crash-recovery snapshot".to_owned(),
                                            false,
                                        );
                                        window.focus(&this.focus_handle, cx);
                                        cx.notify();
                                    }))
                                    .child("Discard"),
                            ),
                    ),
            );
        }

        if info.editability == Editability::LargeFileReadOnly {
            container = container.child(
                div()
                    .id("large-file-banner")
                    .w_full()
                    .px_3()
                    .py_1()
                    .flex()
                    .items_center()
                    .justify_between()
                    .bg(c(t.quick_input_background))
                    .border_b_1()
                    .border_color(c(t.border))
                    .text_size(px(12.0))
                    .text_color(c(t.warning_foreground))
                    .child("Large file (>64 MiB) opened read-only — press F5 to unlock editing (256 MiB dirty cap)")
                    .child(
                        div()
                            .id("unlock-large-btn")
                            .role(Role::Button)
                            .aria_label("Unlock Large File Editing (F5)")
                            .px_2()
                            .py(px(2.0))
                            .rounded(px(4.0))
                            .bg(c(t.button_background))
                            .text_color(c(t.button_foreground))
                            .hover(|s| s.bg(c(t.button_hover_background)))
                            .cursor_pointer()
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.workbench.allow_large_file_editing_active();
                                window.focus(&this.focus_handle, cx);
                                cx.notify();
                            }))
                            .child("Unlock Editing (F5)"),
                    ),
            );
        }

        if info.has_disk_conflict {
            container = container.child(
                div()
                    .id("disk-conflict-banner")
                    .w_full()
                    .px_3()
                    .py_1()
                    .flex()
                    .items_center()
                    .justify_between()
                    .bg(c(t.quick_input_background))
                    .border_b_1()
                    .border_color(c(t.error_foreground))
                    .text_size(px(12.0))
                    .text_color(c(t.error_foreground))
                    .child("File changed on disk externally — reload or keep your in-memory edits")
                    .child(
                        div()
                            .flex()
                            .gap_2()
                            .child(
                                div()
                                    .id("conflict-reload-btn")
                                    .role(Role::Button)
                                    .aria_label("Reload from Disk")
                                    .px_2()
                                    .py(px(2.0))
                                    .rounded(px(4.0))
                                    .bg(c(t.button_background))
                                    .text_color(c(t.button_foreground))
                                    .cursor_pointer()
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.workbench
                                            .resolve_active_conflict(ConflictResolution::ReloadFromDisk);
                                        window.focus(&this.focus_handle, cx);
                                        cx.notify();
                                    }))
                                    .child("Reload"),
                            )
                            .child(
                                div()
                                    .id("conflict-keep-btn")
                                    .role(Role::Button)
                                    .aria_label("Keep In-Memory Edits")
                                    .px_2()
                                    .py(px(2.0))
                                    .rounded(px(4.0))
                                    .bg(c(t.input_background))
                                    .text_color(c(t.editor_foreground))
                                    .cursor_pointer()
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.workbench
                                            .resolve_active_conflict(ConflictResolution::KeepInMemory);
                                        window.focus(&this.focus_handle, cx);
                                        cx.notify();
                                    }))
                                    .child("Keep Mine"),
                            ),
                    ),
            );
        }

        container
    }

    /// Floating VS Code Find & Replace widget anchored top-right inside the editor viewport.
    fn render_floating_find_widget(&self, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        if !self.workbench.find.visible {
            return None;
        }
        let t = self.workbench.theme;
        let q_disp = if self.workbench.find.query.is_empty() {
            "Find".to_owned()
        } else {
            self.workbench.find.query.clone()
        };
        let repl_disp = if self.workbench.find.replace_text.is_empty() {
            "Replace".to_owned()
        } else {
            self.workbench.find.replace_text.clone()
        };
        let status_txt = self.workbench.find.status.clone().unwrap_or_default();

        let mut card = div()
            .id("floating-find-widget")
            .absolute()
            .top(px(6.0))
            .right(px(22.0))
            .w(px(408.0))
            .max_w(px((self.workbench.layout.window_width - 80.0).max(240.0)))
            .p(px(6.0))
            .rounded(px(6.0))
            .bg(c(t.quick_input_background))
            .border_1()
            .border_color(c(t.border))
            .shadow(floating_shadow())
            .flex()
            .flex_col()
            .gap(px(5.0))
            .text_size(px(12.0))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());

        // Row 1: Toggle Replace + Find Input + Match Status + Next + Close
        card = card.child(
            div()
                .flex()
                .items_center()
                .gap(px(5.0))
                .child(
                    div()
                        .id("find-toggle-replace")
                        .role(Role::Button)
                        .aria_label("Toggle Replace")
                        .w(px(20.0))
                        .h(px(24.0))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(4.0))
                        .hover(|s| s.bg(c(t.list_hover_background)))
                        .cursor_pointer()
                        .text_color(c(t.description_foreground))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.workbench.find.replace_visible =
                                !this.workbench.find.replace_visible;
                            window.focus(&this.focus_handle, cx);
                            cx.notify();
                        }))
                        .child(if self.workbench.find.replace_visible {
                            "▾"
                        } else {
                            "▸"
                        }),
                )
                .child(
                    div()
                        .id("find-input-box")
                        .flex_1()
                        .px_2()
                        .py(px(3.0))
                        .rounded(px(4.0))
                        .bg(c(t.input_background))
                        .border_1()
                        .border_color(c(if self.workbench.layout.focus == FocusTarget::FindInput {
                            t.focus_border
                        } else {
                            t.input_border
                        }))
                        .text_color(c(if self.workbench.find.query.is_empty() {
                            t.input_placeholder_foreground
                        } else {
                            t.quick_input_foreground
                        }))
                        .cursor_text()
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.workbench.layout.focus = FocusTarget::FindInput;
                            window.focus(&this.focus_handle, cx);
                            cx.notify();
                        }))
                        .child(q_disp),
                )
                .child(
                    div()
                        .id("find-case-btn")
                        .role(Role::Button)
                        .aria_label("Match Case (Aa)")
                        .px(px(5.0))
                        .h(px(22.0))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(4.0))
                        .border_1()
                        .border_color(c(if self.workbench.find.case_sensitive {
                            t.focus_border
                        } else {
                            t.border
                        }))
                        .bg(c(if self.workbench.find.case_sensitive {
                            t.list_active_selection_background
                        } else {
                            t.input_background
                        }))
                        .text_size(px(11.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(c(if self.workbench.find.case_sensitive {
                            t.list_active_selection_foreground
                        } else {
                            t.description_foreground
                        }))
                        .cursor_pointer()
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.workbench.find.case_sensitive =
                                !this.workbench.find.case_sensitive;
                            let q = this.workbench.find.query.clone();
                            if !q.is_empty() {
                                let start = this
                                    .workbench
                                    .active_tab()
                                    .map(|tab| tab.view.primary().focus)
                                    .unwrap_or(0);
                                this.workbench.start_find_async(q, start, true);
                            }
                            window.focus(&this.focus_handle, cx);
                            cx.notify();
                        }))
                        .child("Aa"),
                )
                .when(!status_txt.is_empty(), |d| {
                    d.child(
                        div()
                            .text_size(px(11.0))
                            .text_color(c(t.description_foreground))
                            .child(status_txt),
                    )
                })
                .child(
                    div()
                        .id("find-next-btn")
                        .role(Role::Button)
                        .aria_label("Next Match (Enter)")
                        .w(px(22.0))
                        .h(px(22.0))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(4.0))
                        .hover(|s| s.bg(c(t.list_hover_background)))
                        .cursor_pointer()
                        .on_click(cx.listener(|this, _, window, cx| {
                            let q = this.workbench.find.query.clone();
                            let start = this
                                .workbench
                                .find
                                .last_match_offset
                                .map(|o| o.saturating_add(1))
                                .unwrap_or(0);
                            this.workbench.start_find_async(q, start, true);
                            window.focus(&this.focus_handle, cx);
                            cx.notify();
                        }))
                        .child(icon_svg(Icon::ArrowDown, 13.0, t.description_foreground)),
                )
                .child(
                    div()
                        .id("find-close-btn")
                        .role(Role::Button)
                        .aria_label("Close Find (Esc)")
                        .w(px(22.0))
                        .h(px(22.0))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(4.0))
                        .hover(|s| s.bg(c(t.list_hover_background)))
                        .cursor_pointer()
                        .text_color(c(t.description_foreground))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.workbench.find.visible = false;
                            this.workbench.layout.focus = FocusTarget::Editor;
                            window.focus(&this.focus_handle, cx);
                            cx.notify();
                        }))
                        .child(icon_svg(Icon::Close, 13.0, t.description_foreground)),
                ),
        );

        // Row 2: Replace input + Replace / Replace All buttons
        if self.workbench.find.replace_visible {
            card = card.child(
                div()
                    .pl(px(25.0))
                    .flex()
                    .items_center()
                    .gap(px(5.0))
                    .child(
                        div()
                            .id("replace-input-box")
                            .flex_1()
                            .px_2()
                            .py(px(3.0))
                            .rounded(px(4.0))
                            .bg(c(t.input_background))
                            .border_1()
                            .border_color(c(
                                if self.workbench.layout.focus == FocusTarget::ReplaceInput {
                                    t.focus_border
                                } else {
                                    t.input_border
                                },
                            ))
                            .text_color(c(if self.workbench.find.replace_text.is_empty() {
                                t.input_placeholder_foreground
                            } else {
                                t.quick_input_foreground
                            }))
                            .cursor_text()
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.workbench.layout.focus = FocusTarget::ReplaceInput;
                                window.focus(&this.focus_handle, cx);
                                cx.notify();
                            }))
                            .child(repl_disp),
                    )
                    .child(
                        div()
                            .id("replace-one-btn")
                            .role(Role::Button)
                            .aria_label("Replace Match")
                            .px_2()
                            .py(px(3.0))
                            .rounded(px(4.0))
                            .bg(c(t.input_background))
                            .hover(|s| s.bg(c(t.list_hover_background)))
                            .cursor_pointer()
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.workbench.replace_current_match();
                                window.focus(&this.focus_handle, cx);
                                cx.notify();
                            }))
                            .child("Rep"),
                    )
                    .child(
                        div()
                            .id("replace-all-btn")
                            .role(Role::Button)
                            .aria_label("Replace All Matches")
                            .px_2()
                            .py(px(3.0))
                            .rounded(px(4.0))
                            .bg(c(t.button_background))
                            .text_color(c(t.button_foreground))
                            .hover(|s| s.bg(c(t.button_hover_background)))
                            .cursor_pointer()
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.workbench.replace_all_matches();
                                window.focus(&this.focus_handle, cx);
                                cx.notify();
                            }))
                            .child("All"),
                    ),
            );
        }

        Some(card.into_any_element())
    }

    /// VS Code-style Welcome & Recent Files view when all tabs are closed.
    fn render_empty_watermark(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let t = self.workbench.theme;
        let mod_k = if cfg!(target_os = "macos") {
            "Cmd"
        } else {
            "Ctrl"
        };
        let entries: [(&str, &str, String); 6] = [
            ("Show All Commands", "view.palette", format!("{mod_k}+Shift+P")),
            ("Go to File...", "file.quickOpen", format!("{mod_k}+P")),
            ("Open File...", "file.open", format!("{mod_k}+O")),
            ("Open Folder...", "file.openFolder", format!("{mod_k}+Shift+O")),
            ("New Untitled File", "file.new", format!("{mod_k}+N")),
            ("Toggle Terminal", "view.terminal", format!("{mod_k}+`")),
        ];

        let mut list = div().w(px(330.0)).flex().flex_col().gap(px(4.0)).child(
            div()
                .px_3()
                .pb_1()
                .text_size(px(11.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(c(t.description_foreground))
                .child("START"),
        );
        for (i, (label, cmd, shortcut)) in entries.into_iter().enumerate() {
            list = list.child(
                div()
                    .id(("watermark-row", i))
                    .role(Role::Button)
                    .aria_label(label)
                    .h(px(30.0))
                    .px_3()
                    .rounded(px(5.0))
                    .flex()
                    .items_center()
                    .justify_between()
                    .hover(|s| s.bg(c(t.list_hover_background)))
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _, window, cx| {
                        if cmd == "view.palette" {
                            this.workbench.open_command_palette();
                        } else if cmd == "view.terminal" {
                            this.toggle_terminal_panel(window, cx);
                        } else {
                            this.workbench.execute_command(cmd);
                            this.process_effects(cx);
                        }
                        window.focus(&this.focus_handle, cx);
                        cx.notify();
                    }))
                    .child(
                        div()
                            .text_size(px(13.0))
                            .text_color(c(t.editor_foreground))
                            .child(label),
                    )
                    .child(render_keycaps(&shortcut, t)),
            );
        }

        let mut columns = div()
            .flex()
            .flex_wrap()
            .items_start()
            .justify_center()
            .gap_8()
            .child(list);

        if !self.workbench.recent_files.is_empty() {
            let mut recent_col = div().w(px(330.0)).flex().flex_col().gap(px(4.0)).child(
                div()
                    .px_3()
                    .pb_1()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_size(px(11.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(c(t.description_foreground))
                            .child("RECENT"),
                    )
                    .child(
                        div()
                            .id("welcome-clear-recent")
                            .role(Role::Button)
                            .aria_label("Clear Recent Files")
                            .px(px(6.0))
                            .py(px(1.0))
                            .rounded(px(4.0))
                            .text_size(px(11.0))
                            .text_color(c(t.description_foreground))
                            .hover(|s| {
                                s.bg(c(t.list_hover_background))
                                    .text_color(c(t.editor_foreground))
                            })
                            .cursor_pointer()
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.workbench.clear_recent_files();
                                window.focus(&this.focus_handle, cx);
                                cx.notify();
                            }))
                            .child("Clear"),
                    ),
            );
            for (i, path) in self.workbench.recent_files.iter().take(8).cloned().enumerate() {
                let name = path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| path.display().to_string());
                let parent_hint = path
                    .parent()
                    .and_then(|p| p.strip_prefix(&self.workbench.workspace_root).ok().or(Some(p)))
                    .map(|p| p.display().to_string())
                    .unwrap_or_default();
                recent_col = recent_col.child(
                    div()
                        .id(("welcome-recent", i))
                        .role(Role::Button)
                        .aria_label(format!("Open recent file {name}"))
                        .h(px(28.0))
                        .px_3()
                        .rounded(px(5.0))
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .hover(|s| s.bg(c(t.list_hover_background)))
                        .cursor_pointer()
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.workbench.open_file_async(path.clone());
                            window.focus(&this.focus_handle, cx);
                            cx.notify();
                        }))
                        .child(
                            div()
                                .text_size(px(13.0))
                                .text_color(c(t.focus_border))
                                .truncate()
                                .child(name),
                        )
                        .child(
                            div()
                                .text_size(px(11.0))
                                .text_color(c(t.description_foreground))
                                .truncate()
                                .child(parent_hint),
                        ),
                );
            }
            columns = columns.child(recent_col);
        }

        div()
            .id("empty-editor-watermark")
            .flex_1()
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap_6()
            .bg(c(t.editor_background))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap_1()
                    .child(
                        div()
                            .text_size(px(32.0))
                            .font_weight(FontWeight::BOLD)
                            .text_color(c(t.border))
                            .child("DREAM"),
                    )
                    .child(
                        div()
                            .text_size(px(12.0))
                            .text_color(c(t.description_foreground))
                            .child(format!(
                                "v{} · Pure-Rust Editor Microkernel · Drop files or folders anywhere",
                                crate::DREAM_VERSION
                            )),
                    ),
            )
            .child(columns)
    }

    fn render_bottom_panel(&self, height_px: f32, cx: &mut Context<Self>) -> impl IntoElement {
        let t = self.workbench.theme;
        let active_tab = self.workbench.layout.panel_tab;
        let any_alive = self.terminal.any_alive();
        let tab_btn = |id: &'static str, title: &'static str, tab: PanelTab, cx: &mut Context<Self>| {
            let is_active = active_tab == tab;
            let mut el = div()
                .id(id)
                .role(Role::Tab)
                .aria_label(title)
                .px_2()
                .py_1()
                .text_size(px(11.0))
                .font_weight(FontWeight::MEDIUM)
                .cursor_pointer()
                .text_color(c(if is_active {
                    t.panel_title_active_foreground
                } else {
                    t.panel_title_inactive_foreground
                }))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.workbench.layout.panel_tab = tab;
                    if tab == PanelTab::Terminal {
                        this.terminal.ensure_active_spawned();
                        this.workbench.layout.focus = FocusTarget::TerminalInput;
                    } else if this.workbench.layout.focus == FocusTarget::TerminalInput {
                        this.workbench.layout.focus = FocusTarget::Panel;
                    }
                    window.focus(&this.focus_handle, cx);
                    cx.notify();
                }));
            if is_active {
                el = el
                    .border_b(px(2.0))
                    .border_color(c(t.panel_title_active_border));
            }
            el.child(title)
        };

        let terminal_label = if any_alive { "TERMINAL ●" } else { "TERMINAL" };

        let mut header_right = div().flex().items_center().gap(px(2.0));
        if active_tab == PanelTab::Terminal {
            let active_group = self.terminal.active_group();
            let active_sess = active_group.active();
            let scrollback = active_sess.scrollback_offset();
            let split_count = active_group.panes.len();
            let total_panes = self.terminal.total_panes();

            if scrollback > 0 {
                header_right = header_right.child(
                    div()
                        .id("term-bottom-btn")
                        .role(Role::Button)
                        .aria_label("Jump to live terminal bottom")
                        .px(px(6.0))
                        .py(px(2.0))
                        .rounded(px(3.0))
                        .text_size(px(10.5))
                        .cursor_pointer()
                        .bg(c(t.input_background))
                        .text_color(c(t.focus_border))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.terminal.active_mut().set_scrollback(0);
                            window.focus(&this.focus_handle, cx);
                            cx.notify();
                        }))
                        .child(format!("↓ +{scrollback}")),
                );
            }

            if !active_sess.is_alive() {
                header_right = header_right.child(
                    div()
                        .id("term-restart-btn")
                        .role(Role::Button)
                        .aria_label("Restart Shell")
                        .px(px(6.0))
                        .py(px(2.0))
                        .rounded(px(3.0))
                        .text_size(px(10.5))
                        .cursor_pointer()
                        .bg(c(t.input_background))
                        .text_color(c(t.editor_foreground))
                        .hover(|s| s.bg(c(t.list_hover_background)))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.terminal.active_mut().restart();
                            this.workbench.layout.focus = FocusTarget::TerminalInput;
                            window.focus(&this.focus_handle, cx);
                            cx.notify();
                        }))
                        .child("Restart"),
                );
            }

            // Active shell label pill (shows count if multiple)
            let shell_summary = if total_panes > 1 {
                format!("{} ({})", active_sess.title, total_panes)
            } else {
                active_sess.title.clone()
            };
            header_right = header_right
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(4.0))
                        .px(px(6.0))
                        .py(px(2.0))
                        .rounded(px(3.0))
                        .text_size(px(11.0))
                        .text_color(c(t.panel_title_active_foreground))
                        .child(icon_svg(Icon::Terminal, 13.0, t.description_foreground))
                        .child(shell_summary),
                )
                .child(
                    div()
                        .id("term-new-btn")
                        .group("term-new-btn")
                        .role(Role::Button)
                        .aria_label("New Terminal (Ctrl+Shift+`)")
                        .w(px(24.0))
                        .h(px(22.0))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(4.0))
                        .cursor_pointer()
                        .hover(|s| s.bg(c(t.list_hover_background)))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.open_new_terminal(window, cx);
                        }))
                        .child(icon_svg_group_hover(
                            Icon::Plus,
                            14.0,
                            t.description_foreground,
                            t.panel_title_active_foreground,
                            "term-new-btn",
                        )),
                )
                .child(
                    div()
                        .id("term-split-btn")
                        .group("term-split-btn")
                        .role(Role::Button)
                        .aria_label("Split Terminal (Ctrl+Shift+5)")
                        .w(px(24.0))
                        .h(px(22.0))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(4.0))
                        .cursor_pointer()
                        .bg(c(if split_count > 1 {
                            t.list_active_selection_background
                        } else {
                            RgbaColor(0)
                        }))
                        .hover(|s| s.bg(c(t.list_hover_background)))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.split_active_terminal(window, cx);
                        }))
                        .child(icon_svg_group_hover(
                            Icon::SplitHorizontal,
                            14.0,
                            if split_count > 1 {
                                t.panel_title_active_foreground
                            } else {
                                t.description_foreground
                            },
                            t.panel_title_active_foreground,
                            "term-split-btn",
                        )),
                )
                .child(
                    div()
                        .id("term-clear-btn")
                        .group("term-clear-btn")
                        .role(Role::Button)
                        .aria_label("Clear Terminal (Ctrl+L)")
                        .w(px(24.0))
                        .h(px(22.0))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(4.0))
                        .cursor_pointer()
                        .hover(|s| s.bg(c(t.list_hover_background)))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.terminal.active_mut().clear_screen();
                            this.workbench.layout.focus = FocusTarget::TerminalInput;
                            window.focus(&this.focus_handle, cx);
                            cx.notify();
                        }))
                        .child(icon_svg_group_hover(
                            Icon::ClearAll,
                            14.0,
                            t.description_foreground,
                            t.panel_title_active_foreground,
                            "term-clear-btn",
                        )),
                )
                .child(
                    div()
                        .id("term-copy-btn")
                        .group("term-copy-btn")
                        .role(Role::Button)
                        .aria_label("Copy Visible Terminal")
                        .w(px(24.0))
                        .h(px(22.0))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(4.0))
                        .cursor_pointer()
                        .hover(|s| s.bg(c(t.list_hover_background)))
                        .on_click(cx.listener(|this, _, window, cx| {
                            let text = this.terminal.active().screen_contents();
                            if !text.trim().is_empty() {
                                cx.write_to_clipboard(ClipboardItem::new_string(text));
                                this.show_toast("Copied terminal screen".to_owned(), false);
                            }
                            window.focus(&this.focus_handle, cx);
                            cx.notify();
                        }))
                        .child(icon_svg_group_hover(
                            Icon::Copy,
                            14.0,
                            t.description_foreground,
                            t.panel_title_active_foreground,
                            "term-copy-btn",
                        )),
                )
                .child(
                    div()
                        .id("term-kill-session-btn")
                        .group("term-kill-session-btn")
                        .role(Role::Button)
                        .aria_label("Kill Active Terminal")
                        .w(px(24.0))
                        .h(px(22.0))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(4.0))
                        .cursor_pointer()
                        .hover(|s| s.bg(c(t.list_hover_background)))
                        .on_click(cx.listener(|this, _, window, cx| {
                            let was_last = this.terminal.close_active();
                            if was_last {
                                this.workbench.layout.panel_visible = false;
                                this.workbench.layout.focus = FocusTarget::Editor;
                            } else {
                                this.workbench.layout.focus = FocusTarget::TerminalInput;
                            }
                            window.focus(&this.focus_handle, cx);
                            cx.notify();
                        }))
                        .child(icon_svg_group_hover(
                            Icon::Trash,
                            14.0,
                            t.description_foreground,
                            t.panel_title_active_foreground,
                            "term-kill-session-btn",
                        )),
                );
        }

        header_right = header_right
            .child(
                div()
                    .id("panel-max-btn")
                    .group("panel-max-btn")
                    .role(Role::Button)
                    .aria_label(if self.panel_maximized {
                        "Restore Panel Size"
                    } else {
                        "Maximize Panel Size"
                    })
                    .w(px(24.0))
                    .h(px(22.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(4.0))
                    .hover(|s| s.bg(c(t.list_hover_background)))
                    .cursor_pointer()
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.panel_maximized = !this.panel_maximized;
                        window.focus(&this.focus_handle, cx);
                        cx.notify();
                    }))
                    .child(icon_svg_group_hover(
                        if self.panel_maximized {
                            Icon::ChevronDown
                        } else {
                            Icon::ChevronUp
                        },
                        14.0,
                        t.description_foreground,
                        t.panel_title_active_foreground,
                        "panel-max-btn",
                    )),
            )
            .child(
                div()
                    .id("panel-close-btn")
                    .group("panel-close-btn")
                    .role(Role::Button)
                    .aria_label("Close Panel")
                    .w(px(24.0))
                    .h(px(22.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(4.0))
                    .hover(|s| s.bg(c(t.list_hover_background)))
                    .cursor_pointer()
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.workbench.layout.panel_visible = false;
                        this.panel_maximized = false;
                        this.workbench.layout.dismiss_overlay();
                        if this.workbench.layout.focus == FocusTarget::TerminalInput {
                            this.workbench.layout.focus = FocusTarget::Editor;
                        }
                        window.focus(&this.focus_handle, cx);
                        cx.notify();
                    }))
                    .child(icon_svg_group_hover(
                        Icon::Close,
                        14.0,
                        t.description_foreground,
                        t.panel_title_active_foreground,
                        "panel-close-btn",
                    )),
            );

        let body_el = if active_tab == PanelTab::Terminal {
            let term_focused = self.workbench.layout.focus == FocusTarget::TerminalInput;
            let font_size = (self.workbench.layout.editor_font_size - 1.0).clamp(10.0, 22.0);
            let active_group_idx = self.terminal.active_group;
            let group = self.terminal.active_group();
            let multi_pane = group.panes.len() > 1;
            let show_term_sidebar =
                self.terminal.groups.len() > 1 || multi_pane;

            // Side-by-side split PTY panes row
            let mut panes_row = div()
                .id("terminal-panes-row")
                .flex_1()
                .min_w_0()
                .min_h_0()
                .h_full()
                .flex()
                .overflow_hidden()
                .bg(c(t.editor_background));

            for (pane_idx, sess) in group.panes.iter().enumerate() {
                if pane_idx > 0 {
                    panes_row = panes_row.child(
                        div()
                            .w(px(1.0))
                            .h_full()
                            .flex_none()
                            .bg(c(t.border)),
                    );
                }
                let is_active_pane = pane_idx == group.active_pane;
                let snap = sess.snapshot_for_paint(t, term_focused && is_active_pane);
                let resize_cb = sess.resize_callback();
                let canvas = TerminalCanvasElement::new(snap, font_size, resize_cb);

                let mut pane_box = div()
                    .id(("terminal-pane", sess.id as usize))
                    .relative()
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .h_full()
                    .overflow_hidden()
                    .bg(c(t.editor_background))
                    .cursor_text()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, window, cx| {
                            this.terminal.select_pane(active_group_idx, pane_idx);
                            this.workbench.layout.focus = FocusTarget::TerminalInput;
                            window.focus(&this.focus_handle, cx);
                            cx.notify();
                        }),
                    )
                    .on_scroll(cx.listener(move |this, ev: &ScrollEvent, _, cx| {
                        let delta_lines = match ev.delta {
                            ScrollDelta::Lines(pt) => pt.y,
                            ScrollDelta::Pixels(pt) => f32::from(pt.y) / 18.0,
                        };
                        if let Some(g) = this.terminal.groups.get_mut(active_group_idx)
                            && let Some(p) = g.panes.get_mut(pane_idx)
                        {
                            p.scroll_wheel(delta_lines);
                        }
                        cx.notify();
                    }))
                    .child(canvas);

                if multi_pane && is_active_pane {
                    pane_box = pane_box.child(
                        div()
                            .absolute()
                            .top_0()
                            .left_0()
                            .right_0()
                            .h(px(2.0))
                            .bg(c(t.focus_border)),
                    );
                }
                panes_row = panes_row.child(pane_box);
            }

            let mut container = div()
                .id("terminal-container")
                .flex_1()
                .min_h_0()
                .w_full()
                .flex()
                .overflow_hidden()
                .child(panes_row);

            // VS Code right-side terminal sessions & split-pane tree sidebar
            if show_term_sidebar {
                let mut sidebar = div()
                    .id("terminal-tabs-sidebar")
                    .w(px(148.0))
                    .h_full()
                    .flex_none()
                    .flex()
                    .flex_col()
                    .py_1()
                    .bg(c(t.side_bar_background))
                    .border_l_1()
                    .border_color(c(t.border))
                    .overflow_hidden();

                for (g_idx, grp) in self.terminal.groups.iter().enumerate() {
                    let grp_is_split = grp.panes.len() > 1;
                    for (p_idx, sess) in grp.panes.iter().enumerate() {
                        let is_selected =
                            g_idx == self.terminal.active_group && p_idx == grp.active_pane;
                        let tree_prefix = if grp_is_split {
                            if p_idx == 0 {
                                "┌ "
                            } else if p_idx + 1 == grp.panes.len() {
                                "└ "
                            } else {
                                "├ "
                            }
                        } else {
                            ""
                        };
                        let label = if sess.is_alive() {
                            format!("{tree_prefix}{}", sess.title)
                        } else {
                            format!("{tree_prefix}{} (exited)", sess.title)
                        };
                        let row_id = (g_idx << 8) | p_idx;
                        sidebar = sidebar.child(
                            div()
                                .id(("term-list-row", row_id))
                                .h(px(24.0))
                                .w_full()
                                .px_2()
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap_1()
                                .cursor_pointer()
                                .text_size(px(11.5))
                                .bg(c(if is_selected {
                                    t.list_active_selection_background
                                } else {
                                    RgbaColor(0)
                                }))
                                .text_color(c(if is_selected {
                                    t.list_active_selection_foreground
                                } else {
                                    t.side_bar_foreground
                                }))
                                .hover(|s| {
                                    if is_selected {
                                        s
                                    } else {
                                        s.bg(c(t.list_hover_background))
                                    }
                                })
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.terminal.select_pane(g_idx, p_idx);
                                    this.workbench.layout.focus = FocusTarget::TerminalInput;
                                    window.focus(&this.focus_handle, cx);
                                    cx.notify();
                                }))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .flex()
                                        .items_center()
                                        .gap(px(5.0))
                                        .overflow_hidden()
                                        .child(icon_svg(
                                            Icon::Terminal,
                                            13.0,
                                            if sess.is_alive() {
                                                RgbaColor::rgb(0x23D18B)
                                            } else {
                                                t.description_foreground
                                            },
                                        ))
                                        .child(div().flex_1().min_w_0().truncate().child(label)),
                                )
                                .child(
                                    div()
                                        .id(("term-row-kill", row_id))
                                        .w(px(18.0))
                                        .h(px(18.0))
                                        .flex_none()
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .rounded(px(3.0))
                                        .hover(|s| s.bg(c(t.list_hover_background)))
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            cx.stop_propagation();
                                            let was_last = this.terminal.close_pane(g_idx, p_idx);
                                            if was_last {
                                                this.workbench.layout.panel_visible = false;
                                                this.workbench.layout.focus = FocusTarget::Editor;
                                            } else {
                                                this.workbench.layout.focus =
                                                    FocusTarget::TerminalInput;
                                            }
                                            window.focus(&this.focus_handle, cx);
                                            cx.notify();
                                        }))
                                        .child(icon_svg(
                                            Icon::Trash,
                                            12.0,
                                            t.description_foreground,
                                        )),
                                ),
                        );
                    }
                }
                container = container.child(sidebar);
            }

            container.into_any_element()
        } else if active_tab == PanelTab::Problems {
            let diags = self.workbench.all_diagnostics();
            let lsp_status_label = match self.workbench.lsp.status() {
                dream_workbench::lsp_host::LspStatus::Disabled => "LSP: Disabled".to_owned(),
                dream_workbench::lsp_host::LspStatus::Untrusted => {
                    "LSP: Workspace Untrusted".to_owned()
                }
                dream_workbench::lsp_host::LspStatus::Stopped => "LSP: Stopped".to_owned(),
                dream_workbench::lsp_host::LspStatus::Running { server } => {
                    format!("LSP: {server} (active)")
                }
                dream_workbench::lsp_host::LspStatus::Backoff { server, attempt } => {
                    format!("LSP: {server} restarting (attempt {attempt}/5)")
                }
                dream_workbench::lsp_host::LspStatus::Crashed { server, reason } => {
                    format!("LSP: {server} stopped ({reason})")
                }
            };
            let is_running = matches!(
                self.workbench.lsp.status(),
                dream_workbench::lsp_host::LspStatus::Running { .. }
            );
            let mut list = div()
                .flex_1()
                .min_h_0()
                .overflow_hidden()
                .flex()
                .flex_col()
                .p_2()
                .gap(px(4.0))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .pb_1()
                        .border_b_1()
                        .border_color(c(t.border))
                        .child(
                            div()
                                .text_size(px(11.5))
                                .text_color(c(t.description_foreground))
                                .child(lsp_status_label),
                        )
                        .child(
                            div()
                                .id("problems-lsp-toggle-btn")
                                .role(Role::Button)
                                .px_2()
                                .py(px(2.0))
                                .rounded(px(4.0))
                                .text_size(px(11.5))
                                .cursor_pointer()
                                .bg(c(if is_running {
                                    t.list_hover_background
                                } else {
                                    t.button_background
                                }))
                                .text_color(c(if is_running {
                                    t.editor_foreground
                                } else {
                                    t.button_foreground
                                }))
                                .hover(|s| s.opacity(0.9))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    if is_running {
                                        this.workbench.stop_lsp();
                                    } else {
                                        this.workbench.trust_and_start_lsp();
                                    }
                                    cx.notify();
                                }))
                                .child(if is_running {
                                    "Stop LSP"
                                } else {
                                    "Trust & Start LSP"
                                }),
                        ),
                );
            if diags.is_empty() {
                list = list.child(
                    div()
                        .pt_2()
                        .text_size(px(12.0))
                        .text_color(c(t.description_foreground))
                        .child("No problems have been detected in the workspace."),
                );
            } else {
                for (idx, diag) in diags.into_iter().take(64).enumerate() {
                    let (badge, badge_col) = match diag.severity {
                        dream_workbench::lsp_host::DiagnosticSeverity::Error => (
                            "⊗",
                            dream_workbench::theme::RgbaColor::rgb(0xF14C4C),
                        ),
                        dream_workbench::lsp_host::DiagnosticSeverity::Warning => (
                            "⚠",
                            dream_workbench::theme::RgbaColor::rgb(0xCCA700),
                        ),
                        dream_workbench::lsp_host::DiagnosticSeverity::Info => (
                            "ℹ",
                            dream_workbench::theme::RgbaColor::rgb(0x3794FF),
                        ),
                    };
                    let target_bid = diag.buffer_id;
                    let target_off = diag.byte_range.start;
                    let loc = format!(
                        "{}  [Ln {}, Col {}]",
                        diag.file_name,
                        diag.line_0based + 1,
                        diag.col_0based + 1
                    );
                    list = list.child(
                        div()
                            .id(("problem-row", idx))
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .px_2()
                            .py(px(3.0))
                            .rounded(px(4.0))
                            .text_size(px(12.0))
                            .cursor_pointer()
                            .hover(|s| s.bg(c(t.list_hover_background)))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                if let Some(tab_i) = this
                                    .workbench
                                    .tabs
                                    .iter()
                                    .position(|tab| tab.buffer_id == target_bid)
                                {
                                    this.workbench.active_tab = tab_i;
                                    this.workbench.tabs[tab_i].view.set_caret(target_off);
                                    this.workbench.ensure_caret_visible(24);
                                    this.workbench.layout.focus = FocusTarget::Editor;
                                    window.focus(&this.focus_handle, cx);
                                    cx.notify();
                                }
                            }))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.0))
                                    .overflow_hidden()
                                    .child(
                                        div()
                                            .flex_none()
                                            .text_color(c(badge_col))
                                            .font_weight(FontWeight::BOLD)
                                            .child(badge),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .truncate()
                                            .text_color(c(t.editor_foreground))
                                            .child(diag.message),
                                    ),
                            )
                            .child(
                                div()
                                    .flex_none()
                                    .text_size(px(11.0))
                                    .text_color(c(t.description_foreground))
                                    .child(loc),
                            ),
                    );
                }
            }
            list.into_any_element()
        } else {
            let body_text = match active_tab {
                PanelTab::Problems => String::new(),
                PanelTab::FindResults => self.workbench.find.status.clone().unwrap_or_else(|| {
                    "Press Ctrl+F / Ctrl+H to search or replace asynchronously".to_owned()
                }),
                PanelTab::Output => format!(
                    "Status: {} | Shape cache: {} entries ({} KiB / {} MiB) | Hits: {} Misses: {}",
                    self.workbench.status_message,
                    self.shape_cache.len(),
                    self.shape_cache.used_bytes() / 1024,
                    self.shape_cache.max_bytes() / (1024 * 1024),
                    self.shape_cache.hits(),
                    self.shape_cache.misses(),
                ),
                PanelTab::Terminal => String::new(),
            };
            div()
                .p_3()
                .text_size(px(12.0))
                .text_color(c(t.description_foreground))
                .child(body_text)
                .into_any_element()
        };

        div()
            .id("bottom-panel")
            .role(Role::Region)
            .aria_label("Bottom Panel")
            .h(px(height_px))
            .w_full()
            .flex_none()
            .flex()
            .flex_col()
            .bg(c(t.panel_background))
            .child(
                div()
                    .h(px(32.0))
                    .flex_none()
                    .px_3()
                    .flex()
                    .items_center()
                    .justify_between()
                    .border_b_1()
                    .border_color(c(t.border))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_3()
                            .child(tab_btn("panel-problems", "PROBLEMS", PanelTab::Problems, cx))
                            .child(tab_btn("panel-find", "SEARCH", PanelTab::FindResults, cx))
                            .child(tab_btn("panel-output", "OUTPUT", PanelTab::Output, cx))
                            .child(tab_btn(
                                "panel-terminal",
                                terminal_label,
                                PanelTab::Terminal,
                                cx,
                            )),
                    )
                    .child(header_right),
            )
            .child(body_el)
    }

    fn render_settings_overlay(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let t = self.workbench.theme;
        let s = &self.workbench.settings;
        let settings_path_disp = self.workbench.settings_path.display().to_string();

        type ToggleCb = Box<dyn Fn(&mut DreamApp, &mut Context<DreamApp>)>;
        let toggle_row = |id: &'static str,
                          label: &'static str,
                          desc: &'static str,
                          checked: bool,
                          on_toggle: ToggleCb| {
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap_3()
                .py(px(6.0))
                .border_b_1()
                .border_color(c(t.border))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(2.0))
                        .child(
                            div()
                                .text_size(px(12.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(c(t.editor_foreground))
                                .child(label),
                        )
                        .child(
                            div()
                                .text_size(px(11.0))
                                .text_color(c(t.description_foreground))
                                .child(desc),
                        ),
                )
                .child(
                    div()
                        .id(id)
                        .role(Role::Button)
                        .px_3()
                        .py(px(3.0))
                        .rounded(px(4.0))
                        .text_size(px(11.5))
                        .font_weight(FontWeight::MEDIUM)
                        .cursor_pointer()
                        .bg(c(if checked {
                            t.button_background
                        } else {
                            t.list_hover_background
                        }))
                        .text_color(c(if checked {
                            t.button_foreground
                        } else {
                            t.editor_foreground
                        }))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            on_toggle(this, cx);
                            this.workbench.save_settings();
                            cx.notify();
                        }))
                        .child(if checked { "ON" } else { "OFF" }),
                )
        };

        let mut card = div()
            .id("settings-card")
            .w(px(540.0))
            .max_w(px(640.0))
            .p_4()
            .rounded(px(8.0))
            .bg(c(t.quick_input_background))
            .border_1()
            .border_color(c(t.border))
            .flex()
            .flex_col()
            .gap(px(6.0))
            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                cx.stop_propagation();
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .pb_2()
                    .border_b_1()
                    .border_color(c(t.border))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .text_size(px(14.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(c(t.editor_foreground))
                                    .child("Settings"),
                            )
                            .child(
                                div()
                                    .text_size(px(10.5))
                                    .text_color(c(t.description_foreground))
                                    .child(settings_path_disp),
                            ),
                    )
                    .child(
                        div()
                            .id("settings-close-btn")
                            .role(Role::Button)
                            .px_2()
                            .py(px(3.0))
                            .rounded(px(4.0))
                            .text_size(px(12.0))
                            .cursor_pointer()
                            .hover(|st| st.bg(c(t.list_hover_background)))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.workbench.settings_open = false;
                                window.focus(&this.focus_handle, cx);
                                cx.notify();
                            }))
                            .child("Close (Esc)"),
                    ),
            )
            .child(toggle_row(
                "set-theme",
                "Dark Theme",
                "Switch between VS Code Dark Modern and Light Modern",
                self.workbench.theme.kind == dream_workbench::theme::ThemeKind::DarkModern,
                Box::new(|this, _| {
                    this.workbench.toggle_theme();
                    this.shape_cache.clear();
                }),
            ))
            .child(toggle_row(
                "set-word-wrap",
                "Word Wrap (Alt+Z)",
                "Soft-wrap long lines (auto-disabled for >64 MiB paged files)",
                s.word_wrap,
                Box::new(|this, _| {
                    this.workbench.settings.word_wrap = !this.workbench.settings.word_wrap;
                }),
            ))
            .child(toggle_row(
                "set-auto-close",
                "Auto-Close Pairs",
                "Automatically close (), [], {}, quotes (suppressed in strings/comments)",
                s.auto_close_pairs,
                Box::new(|this, _| {
                    this.workbench.settings.auto_close_pairs =
                        !this.workbench.settings.auto_close_pairs;
                }),
            ))
            .child(toggle_row(
                "set-overview-ruler",
                "Scrollbar Overview Ruler",
                "Show cached caret, Find match, and LSP diagnostic ticks in scrollbar",
                s.show_overview_ruler,
                Box::new(|this, _| {
                    this.workbench.settings.show_overview_ruler =
                        !this.workbench.settings.show_overview_ruler;
                }),
            ))
            .child(toggle_row(
                "set-lsp-enabled",
                "Language Server (LSP)",
                "Allow workspace-trusted LSP servers (rust-analyzer, pyright, tsserver)",
                s.lsp_enabled,
                Box::new(|this, _| {
                    this.workbench.settings.lsp_enabled = !this.workbench.settings.lsp_enabled;
                    if !this.workbench.settings.lsp_enabled {
                        this.workbench.stop_lsp();
                    }
                }),
            ))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .pt_2()
                    .child(
                        div()
                            .text_size(px(12.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(c(t.editor_foreground))
                            .child(format!(
                                "Editor Font Size: {:.0}px",
                                self.workbench.layout.editor_font_size
                            )),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .child(
                                div()
                                    .id("set-font-minus")
                                    .px_2()
                                    .py(px(2.0))
                                    .rounded(px(4.0))
                                    .cursor_pointer()
                                    .bg(c(t.list_hover_background))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.workbench.layout.zoom_out();
                                        this.workbench.save_settings();
                                        this.shape_cache.clear();
                                        cx.notify();
                                    }))
                                    .child("−"),
                            )
                            .child(
                                div()
                                    .id("set-font-plus")
                                    .px_2()
                                    .py(px(2.0))
                                    .rounded(px(4.0))
                                    .cursor_pointer()
                                    .bg(c(t.list_hover_background))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.workbench.layout.zoom_in();
                                        this.workbench.save_settings();
                                        this.shape_cache.clear();
                                        cx.notify();
                                    }))
                                    .child("+"),
                            ),
                    ),
            );

        if !self.workbench.settings_warnings.is_empty() {
            card = card.child(
                div()
                    .pt_2()
                    .text_size(px(11.0))
                    .text_color(c(dream_workbench::theme::RgbaColor::rgb(0xCCA700)))
                    .child(format!(
                        "Note: {}",
                        self.workbench.settings_warnings.join(" · ")
                    )),
            );
        }

        div()
            .id("settings-scrim")
            .absolute()
            .inset_0()
            .flex()
            .justify_center()
            .items_start()
            .pt(px(56.0))
            .bg(c(t.overlay_scrim))
            .on_click(cx.listener(|this, _, window, cx| {
                this.workbench.settings_open = false;
                window.focus(&this.focus_handle, cx);
                cx.notify();
            }))
            .child(card)
            .into_any_element()
    }

    fn render_status_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let t = self.workbench.theme;
        let items = self.workbench.visible_status_items();
        let left_items: Vec<_> = items.iter().filter(|i| !i.align_right).collect();
        let right_items: Vec<_> = items.iter().filter(|i| i.align_right).collect();

        let mut left = div()
            .flex_1()
            .min_w_0()
            .overflow_hidden()
            .flex()
            .items_center()
            .gap_2();
        if let Some(ref branch) = self.workbench.git_branch {
            left = left.child(
                div()
                    .id("status-git-branch")
                    .flex_none()
                    .whitespace_nowrap()
                    .px(px(7.0))
                    .h_full()
                    .flex()
                    .items_center()
                    .gap(px(4.0))
                    .font_weight(FontWeight::MEDIUM)
                    .hover(|s| s.bg(c(t.list_hover_background)))
                    .child(format!("⎇ {branch}")),
            );
        }
        let diag_counts = self.workbench.workspace_diagnostic_counts();
        let diag_color = if diag_counts.errors > 0 {
            dream_workbench::theme::RgbaColor::rgb(0xF14C4C)
        } else if diag_counts.warnings > 0 {
            dream_workbench::theme::RgbaColor::rgb(0xCCA700)
        } else {
            t.status_bar_foreground
        };
        left = left.child(
            div()
                .id("status-problems-btn")
                .role(Role::Button)
                .aria_label("Toggle Problems Panel (Ctrl+Shift+M)")
                .flex_none()
                .whitespace_nowrap()
                .px(px(6.0))
                .h_full()
                .flex()
                .items_center()
                .cursor_pointer()
                .text_color(c(diag_color))
                .hover(|s| s.bg(c(t.list_hover_background)))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.workbench.show_panel_tab(PanelTab::Problems);
                    cx.notify();
                }))
                .child(format!("⊗ {}  ⚠ {}", diag_counts.errors, diag_counts.warnings)),
        );
        for item in left_items {
            left = left.child(
                div()
                    .flex_none()
                    .whitespace_nowrap()
                    .px(px(6.0))
                    .h_full()
                    .flex()
                    .items_center()
                    .hover(|s| s.bg(c(t.list_hover_background)))
                    .child(item.label.clone()),
            );
        }
        if !self.workbench.status_message.is_empty()
            && self.workbench.layout.breakpoint != Breakpoint::Compact
        {
            left = left.child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .px(px(6.0))
                    .text_color(c(t.description_foreground))
                    .child(self.workbench.status_message.clone()),
            );
        }

        let mut right = div().flex_none().flex().items_center().gap_1();
        let term_open = (self.workbench.layout.is_panel_docked()
            || self.workbench.layout.overlay == OverlayKind::PanelDrawer)
            && self.workbench.layout.panel_tab == PanelTab::Terminal;
        let term_btn_label = if self.terminal.any_alive() {
            "Terminal ●"
        } else {
            "Terminal"
        };
        right = right.child(
            div()
                .id("status-font-size-btn")
                .role(Role::Button)
                .aria_label("Editor Font Size (Click to Reset Zoom)")
                .flex_none()
                .whitespace_nowrap()
                .px(px(6.0))
                .h_full()
                .flex()
                .items_center()
                .cursor_pointer()
                .hover(|s| s.bg(c(t.list_hover_background)))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.workbench.layout.zoom_reset();
                    this.shape_cache.clear();
                    this.workbench.status_message = format!(
                        "Font size: {:.0}px (reset)",
                        this.workbench.layout.editor_font_size
                    );
                    if let Some(ref path) = this.session_path {
                        this.workbench.save_session(path);
                    }
                    cx.notify();
                }))
                .child(format!("{:.0}px", self.workbench.layout.editor_font_size)),
        );
        right = right.child(
            div()
                .id("status-terminal-btn")
                .role(Role::Button)
                .aria_label("Toggle Terminal (Ctrl+`)")
                .flex_none()
                .whitespace_nowrap()
                .px(px(6.0))
                .h_full()
                .flex()
                .items_center()
                .gap(px(4.0))
                .cursor_pointer()
                .bg(c(if term_open {
                    t.list_active_selection_background
                } else {
                    RgbaColor(0)
                }))
                .hover(|s| s.bg(c(t.list_hover_background)))
                .on_click(cx.listener(|this, _, window, cx| {
                    this.toggle_terminal_panel(window, cx);
                }))
                .child(icon_svg(Icon::Terminal, 13.0, t.status_bar_foreground))
                .child(term_btn_label),
        );
        for (idx, item) in right_items.into_iter().enumerate() {
            let item_id = item.id;
            right = right.child(
                div()
                    .id(("status-item", idx))
                    .flex_none()
                    .whitespace_nowrap()
                    .px(px(6.0))
                    .h_full()
                    .flex()
                    .items_center()
                    .cursor_pointer()
                    .hover(|s| s.bg(c(t.list_hover_background)))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        match item_id {
                            "cursor" => this.workbench.open_go_to_line(),
                            "editability" => this.workbench.allow_large_file_editing_active(),
                            "telemetry" => {
                                this.workbench.layout.show_frame_telemetry =
                                    !this.workbench.layout.show_frame_telemetry;
                            }
                            _ => {}
                        }
                        window.focus(&this.focus_handle, cx);
                        cx.notify();
                    }))
                    .child(item.label.clone()),
            );
        }

        div()
            .id("status-bar")
            .role(Role::Status)
            .aria_label("Status Bar")
            .h(px(metrics::STATUSBAR_HEIGHT))
            .w_full()
            .flex_none()
            .px_2()
            .flex()
            .items_center()
            .justify_between()
            .bg(c(t.status_bar_background))
            .text_color(c(t.status_bar_foreground))
            .border_t_1()
            .border_color(c(t.border))
            .text_size(px(metrics::STATUSBAR_FONT_SIZE))
            .child(left)
            .child(right)
    }

    fn render_context_menu(&self, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        let menu = self.context_menu.as_ref()?;
        let t = self.workbench.theme;
        let menu_w = 210.0_f32;
        let est_h = 200.0_f32;
        let left = menu
            .x
            .min((self.workbench.layout.window_width - menu_w - 8.0).max(8.0));
        let top = menu
            .y
            .min((self.workbench.layout.window_height - est_h - 8.0).max(8.0));

        let mut panel = div()
            .id("context-menu-panel")
            .role(Role::Menu)
            .aria_label("Context Menu")
            .absolute()
            .left(px(left))
            .top(px(top))
            .w(px(menu_w))
            .py_1()
            .rounded(px(6.0))
            .bg(c(t.quick_input_background))
            .border_1()
            .border_color(c(t.border))
            .shadow(floating_shadow())
            .flex()
            .flex_col()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());

        let sep = || div().h(px(1.0)).my(px(4.0)).mx_2().bg(c(t.border));

        match &menu.target {
            ContextMenuTarget::Tab(tab_idx) => {
                let idx = *tab_idx;
                let path_opt = self
                    .workbench
                    .tabs
                    .get(idx)
                    .and_then(|tab| self.workbench.kernel.buffer_info(tab.buffer_id).ok())
                    .and_then(|i| i.path);
                let full_path = path_opt.as_ref().map(|p| p.display().to_string());
                let rel_path = path_opt.as_ref().map(|p| {
                    p.strip_prefix(&self.workbench.workspace_root)
                        .unwrap_or(p)
                        .display()
                        .to_string()
                });

                let row_style = |id: &'static str, label: &'static str, shortcut: &'static str| {
                    div()
                        .id(id)
                        .role(Role::MenuItem)
                        .aria_label(label)
                        .h(px(26.0))
                        .mx_1()
                        .px_3()
                        .rounded(px(4.0))
                        .flex()
                        .items_center()
                        .justify_between()
                        .text_size(px(12.5))
                        .text_color(c(t.quick_input_foreground))
                        .cursor_pointer()
                        .hover(|s| {
                            s.bg(c(t.list_active_selection_background))
                                .text_color(c(t.list_active_selection_foreground))
                        })
                        .child(label)
                        .when(!shortcut.is_empty(), |d| {
                            d.child(
                                div()
                                    .text_size(px(11.0))
                                    .text_color(c(t.description_foreground))
                                    .child(shortcut),
                            )
                        })
                };

                panel = panel
                    .child(row_style("ctx-tab-close", "Close", "Ctrl+W").on_click(cx.listener(
                        move |this, _, window, cx| {
                            this.context_menu = None;
                            this.workbench.request_close_tab(idx);
                            this.prune_reader_states();
                            window.focus(&this.focus_handle, cx);
                            cx.notify();
                        },
                    )))
                    .child(row_style("ctx-tab-close-others", "Close Others", "").on_click(
                        cx.listener(move |this, _, window, cx| {
                            this.context_menu = None;
                            this.workbench.close_other_tabs(idx);
                            this.prune_reader_states();
                            window.focus(&this.focus_handle, cx);
                            cx.notify();
                        }),
                    ))
                    .child(row_style("ctx-tab-close-all", "Close All", "").on_click(cx.listener(
                        |this, _, window, cx| {
                            this.context_menu = None;
                            this.workbench.close_all_tabs();
                            this.prune_reader_states();
                            window.focus(&this.focus_handle, cx);
                            cx.notify();
                        },
                    )))
                    .child(sep());

                if let Some(fp) = full_path {
                    panel = panel.child(row_style("ctx-tab-copy-path", "Copy Path", "").on_click(
                        cx.listener(move |this, _, window, cx| {
                            this.context_menu = None;
                            cx.write_to_clipboard(ClipboardItem::new_string(fp.clone()));
                            this.show_toast("Copied file path".to_owned(), false);
                            window.focus(&this.focus_handle, cx);
                            cx.notify();
                        }),
                    ));
                }
                if let Some(rp) = rel_path {
                    panel = panel.child(
                        row_style("ctx-tab-copy-rel", "Copy Relative Path", "").on_click(
                            cx.listener(move |this, _, window, cx| {
                                this.context_menu = None;
                                cx.write_to_clipboard(ClipboardItem::new_string(rp.clone()));
                                this.show_toast("Copied relative path".to_owned(), false);
                                window.focus(&this.focus_handle, cx);
                                cx.notify();
                            }),
                        ),
                    );
                }
                panel = panel.child(sep()).child(
                    row_style("ctx-tab-preview", "Toggle Reader Preview", "Ctrl+Shift+V").on_click(
                        cx.listener(move |this, _, window, cx| {
                            this.context_menu = None;
                            if idx < this.workbench.tabs.len() {
                                this.workbench.active_tab = idx;
                                this.toggle_active_preview_mode();
                            }
                            window.focus(&this.focus_handle, cx);
                            cx.notify();
                        }),
                    ),
                );
            }
            ContextMenuTarget::Explorer { path, is_dir } => {
                let p_open = path.clone();
                let is_dir_val = *is_dir;
                let parent_for_new = if is_dir_val {
                    path.clone()
                } else {
                    path.parent()
                        .map(Path::to_path_buf)
                        .unwrap_or_else(|| self.workbench.workspace_root.clone())
                };
                let p_new_file = parent_for_new.clone();
                let p_new_dir = parent_for_new;
                let p_rename = path.clone();
                let cur_name = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("")
                    .to_owned();
                let p_delete = path.clone();
                let fp = path.display().to_string();
                let rp = path
                    .strip_prefix(&self.workbench.workspace_root)
                    .unwrap_or(path)
                    .display()
                    .to_string();

                let row_style = |id: &'static str, label: &'static str| {
                    div()
                        .id(id)
                        .role(Role::MenuItem)
                        .aria_label(label)
                        .h(px(26.0))
                        .mx_1()
                        .px_3()
                        .rounded(px(4.0))
                        .flex()
                        .items_center()
                        .text_size(px(12.5))
                        .text_color(c(t.quick_input_foreground))
                        .cursor_pointer()
                        .hover(|s| {
                            s.bg(c(t.list_active_selection_background))
                                .text_color(c(t.list_active_selection_foreground))
                        })
                        .child(label)
                };

                panel = panel
                    .child(
                        row_style(
                            "ctx-exp-open",
                            if is_dir_val {
                                "Expand / Collapse Folder"
                            } else {
                                "Open File"
                            },
                        )
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.context_menu = None;
                            if is_dir_val {
                                this.workbench.toggle_explorer_dir(p_open.clone());
                            } else {
                                this.workbench.open_file_async(p_open.clone());
                                this.workbench.layout.focus = FocusTarget::Editor;
                            }
                            window.focus(&this.focus_handle, cx);
                            cx.notify();
                        })),
                    )
                    .child(sep())
                    .child(row_style("ctx-exp-new-file", "New File...").on_click(cx.listener(
                        move |this, _, window, cx| {
                            this.context_menu = None;
                            this.explorer_prompt = Some(ExplorerPromptState {
                                kind: ExplorerPromptKind::NewFile(p_new_file.clone()),
                                input: String::new(),
                            });
                            this.workbench.layout.focus = FocusTarget::Sidebar;
                            window.focus(&this.focus_handle, cx);
                            cx.notify();
                        },
                    )))
                    .child(row_style("ctx-exp-new-folder", "New Folder...").on_click(cx.listener(
                        move |this, _, window, cx| {
                            this.context_menu = None;
                            this.explorer_prompt = Some(ExplorerPromptState {
                                kind: ExplorerPromptKind::NewFolder(p_new_dir.clone()),
                                input: String::new(),
                            });
                            this.workbench.layout.focus = FocusTarget::Sidebar;
                            window.focus(&this.focus_handle, cx);
                            cx.notify();
                        },
                    )))
                    .child(row_style("ctx-exp-rename", "Rename...").on_click(cx.listener(
                        move |this, _, window, cx| {
                            this.context_menu = None;
                            this.explorer_prompt = Some(ExplorerPromptState {
                                kind: ExplorerPromptKind::Rename(p_rename.clone()),
                                input: cur_name.clone(),
                            });
                            this.workbench.layout.focus = FocusTarget::Sidebar;
                            window.focus(&this.focus_handle, cx);
                            cx.notify();
                        },
                    )))
                    .child(row_style("ctx-exp-delete", "Delete...").on_click(cx.listener(
                        move |this, _, window, cx| {
                            this.context_menu = None;
                            this.explorer_prompt = Some(ExplorerPromptState {
                                kind: ExplorerPromptKind::DeleteConfirm(p_delete.clone()),
                                input: String::new(),
                            });
                            this.workbench.layout.focus = FocusTarget::Sidebar;
                            window.focus(&this.focus_handle, cx);
                            cx.notify();
                        },
                    )))
                    .child(sep())
                    .child(row_style("ctx-exp-copy-path", "Copy Path").on_click(cx.listener(
                        move |this, _, window, cx| {
                            this.context_menu = None;
                            cx.write_to_clipboard(ClipboardItem::new_string(fp.clone()));
                            this.show_toast("Copied path".to_owned(), false);
                            window.focus(&this.focus_handle, cx);
                            cx.notify();
                        },
                    )))
                    .child(
                        row_style("ctx-exp-copy-rel", "Copy Relative Path").on_click(cx.listener(
                            move |this, _, window, cx| {
                                this.context_menu = None;
                                cx.write_to_clipboard(ClipboardItem::new_string(rp.clone()));
                                this.show_toast("Copied relative path".to_owned(), false);
                                window.focus(&this.focus_handle, cx);
                                cx.notify();
                            },
                        )),
                    )
                    .child(sep())
                    .child(
                        row_style("ctx-exp-refresh", "Refresh Explorer").on_click(cx.listener(
                            |this, _, window, cx| {
                                this.context_menu = None;
                                let root = this.workbench.workspace_root.clone();
                                this.workbench.request_dir_scan(root);
                                window.focus(&this.focus_handle, cx);
                                cx.notify();
                            },
                        )),
                    );
            }
        }

        Some(
            div()
                .id("context-menu-scrim")
                .absolute()
                .inset_0()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, window, cx| {
                        this.context_menu = None;
                        window.focus(&this.focus_handle, cx);
                        cx.notify();
                    }),
                )
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(|this, _, window, cx| {
                        this.context_menu = None;
                        window.focus(&this.focus_handle, cx);
                        cx.notify();
                    }),
                )
                .child(panel)
                .into_any_element(),
        )
    }

    fn render_toast(&self, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        let (msg, is_err) = self.toast.as_ref()?;
        let t = self.workbench.theme;
        let accent = if *is_err {
            t.error_foreground
        } else {
            t.focus_border
        };
        Some(
            div()
                .id("toast-notification")
                .absolute()
                .right(px(16.0))
                .bottom(px(metrics::STATUSBAR_HEIGHT + 12.0))
                .max_w(px(380.0))
                .px_3()
                .py_2()
                .rounded(px(6.0))
                .bg(c(t.quick_input_background))
                .border_1()
                .border_color(c(accent))
                .shadow(floating_shadow())
                .flex()
                .items_center()
                .justify_between()
                .gap_3()
                .text_size(px(12.0))
                .text_color(c(t.quick_input_foreground))
                .child(msg.clone())
                .child(
                    div()
                        .id("toast-dismiss")
                        .role(Role::Button)
                        .aria_label("Dismiss Notification")
                        .px_1()
                        .rounded(px(3.0))
                        .hover(|s| s.bg(c(t.list_hover_background)))
                        .cursor_pointer()
                        .text_color(c(t.description_foreground))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.toast = None;
                            cx.notify();
                        }))
                        .child("×"),
                )
                .into_any_element(),
        )
    }

    fn render_overlay(&self, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        let t = self.workbench.theme;
        match self.workbench.layout.overlay {
            OverlayKind::None => None,
            OverlayKind::ExplorerDrawer => Some(
                div()
                    .id("explorer-overlay-scrim")
                    .absolute()
                    .inset_0()
                    .flex()
                    .bg(c(t.overlay_scrim))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, window, cx| {
                            this.workbench.layout.dismiss_overlay();
                            window.focus(&this.focus_handle, cx);
                            cx.notify();
                        }),
                    )
                    .child(
                        div()
                            .id("explorer-overlay-drawer")
                            .h_full()
                            .shadow(floating_shadow())
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .child(self.render_sidebar_contents(260.0, cx)),
                    )
                    .into_any_element(),
            ),
            OverlayKind::PanelDrawer => Some(
                div()
                    .id("panel-overlay-scrim")
                    .absolute()
                    .inset_0()
                    .flex()
                    .flex_col()
                    .justify_end()
                    .bg(c(t.overlay_scrim))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, window, cx| {
                            this.workbench.layout.dismiss_overlay();
                            window.focus(&this.focus_handle, cx);
                            cx.notify();
                        }),
                    )
                    .child(
                        div()
                            .id("panel-overlay-drawer")
                            .w_full()
                            .shadow(floating_shadow())
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .child(self.render_bottom_panel(220.0, cx)),
                    )
                    .into_any_element(),
            ),
            OverlayKind::TabOverflowMenu => {
                let total_tabs = self.workbench.tabs.len();
                let active_idx = self.workbench.active_tab;
                let menu_w = (self.workbench.layout.window_width - 24.0).clamp(260.0, 360.0);
                let list_max_h = (self.workbench.layout.window_height - 170.0).clamp(160.0, 420.0);

                let mut list = div()
                    .id("tab-overflow-scroll-list")
                    .w_full()
                    .max_h(px(list_max_h))
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .py(px(4.0));

                for (i, tab) in self.workbench.tabs.iter().enumerate() {
                    let (name, path_hint, is_dirty) = self
                        .workbench
                        .kernel
                        .buffer_info(tab.buffer_id)
                        .map(|b| {
                            let hint = b
                                .path
                                .as_deref()
                                .and_then(|p| p.parent())
                                .map(|parent| {
                                    parent
                                        .strip_prefix(&self.workbench.workspace_root)
                                        .unwrap_or(parent)
                                        .display()
                                        .to_string()
                                })
                                .unwrap_or_default();
                            (b.name, hint, b.is_dirty)
                        })
                        .unwrap_or_else(|_| ("untitled".to_owned(), String::new(), false));
                    let (_, badge_col) = file_badge(&name);
                    let file_icon = match Path::new(&name)
                        .extension()
                        .and_then(|e| e.to_str())
                        .unwrap_or("")
                        .to_ascii_lowercase()
                        .as_str()
                    {
                        "rs" | "ts" | "tsx" | "js" | "jsx" | "mjs" | "cjs" | "py" | "c" | "h"
                        | "cpp" | "hpp" | "go" | "sh" | "html" | "astro" | "css" => Icon::FileCode,
                        "json" | "jsonc" | "toml" | "yaml" | "yml" => Icon::FileJson,
                        "md" | "mdx" | "markdown" => Icon::FileMarkdown,
                        "wasm" | "pdf" | "png" | "jpg" | "exe" | "so" | "dll" | "bin" => {
                            Icon::FileBinary
                        }
                        _ => Icon::File,
                    };
                    let is_active = i == active_idx;
                    list = list.child(
                        div()
                            .id(("overflow-tab-item", i))
                            .role(Role::MenuItem)
                            .w_full()
                            .px_2()
                            .py(px(6.0))
                            .rounded(px(5.0))
                            .border_l_2()
                            .border_color(c(if is_active {
                                t.focus_border
                            } else {
                                t.quick_input_background
                            }))
                            .bg(c(if is_active {
                                t.list_hover_background
                            } else {
                                t.quick_input_background
                            }))
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .hover(|s| s.bg(c(t.list_hover_background)))
                            .cursor_pointer()
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.workbench.active_tab = i;
                                this.workbench.layout.dismiss_overlay();
                                window.focus(&this.focus_handle, cx);
                                cx.notify();
                            }))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .child(icon_svg(file_icon, 14.0, badge_col))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .flex()
                                            .items_baseline()
                                            .gap(px(6.0))
                                            .child(
                                                div()
                                                    .text_size(px(12.5))
                                                    .font_weight(if is_active {
                                                        FontWeight::SEMIBOLD
                                                    } else {
                                                        FontWeight::NORMAL
                                                    })
                                                    .text_color(c(if is_active {
                                                        t.tab_active_foreground
                                                    } else {
                                                        t.quick_input_foreground
                                                    }))
                                                    .truncate()
                                                    .child(name),
                                            )
                                            .when(!path_hint.is_empty(), |d| {
                                                d.child(
                                                    div()
                                                        .flex_1()
                                                        .min_w_0()
                                                        .text_size(px(11.0))
                                                        .text_color(c(t.description_foreground))
                                                        .truncate()
                                                        .child(path_hint),
                                                )
                                            }),
                                    ),
                            )
                            .child(
                                div()
                                    .flex_none()
                                    .flex()
                                    .items_center()
                                    .gap(px(4.0))
                                    .when(is_dirty, |d| {
                                        d.child(icon_svg(Icon::DirtyDot, 11.0, t.focus_border))
                                    })
                                    .child(
                                        div()
                                            .id(("overflow-tab-close", i))
                                            .role(Role::Button)
                                            .aria_label("Close Tab")
                                            .w(px(22.0))
                                            .h(px(22.0))
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .rounded(px(4.0))
                                            .hover(|s| s.bg(c(t.input_background)))
                                            .cursor_pointer()
                                            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                                cx.stop_propagation();
                                            })
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                cx.stop_propagation();
                                                this.workbench.request_close_tab(i);
                                                this.prune_reader_states();
                                                if this.workbench.tabs.is_empty() {
                                                    this.workbench.layout.dismiss_overlay();
                                                }
                                                window.focus(&this.focus_handle, cx);
                                                cx.notify();
                                            }))
                                            .child(icon_svg(
                                                Icon::Close,
                                                12.0,
                                                t.description_foreground,
                                            )),
                                    ),
                            ),
                    );
                }

                let menu = div()
                    .id("tab-overflow-menu")
                    .role(Role::Menu)
                    .aria_label("Open Tabs Menu")
                    .w(px(menu_w))
                    .p(px(8.0))
                    .rounded(px(10.0))
                    .bg(c(t.quick_input_background))
                    .border_1()
                    .border_color(c(t.border))
                    .shadow(floating_shadow())
                    .flex()
                    .flex_col()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(
                        div()
                            .pb(px(6.0))
                            .px(px(4.0))
                            .flex()
                            .items_center()
                            .justify_between()
                            .border_b_1()
                            .border_color(c(t.border))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.0))
                                    .child(
                                        div()
                                            .text_size(px(11.0))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(c(t.description_foreground))
                                            .child("OPEN EDITORS"),
                                    )
                                    .child(
                                        div()
                                            .px(px(6.0))
                                            .py(px(1.0))
                                            .rounded(px(999.0))
                                            .bg(c(t.input_background))
                                            .text_size(px(10.5))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(c(t.tab_active_foreground))
                                            .child(format!("{total_tabs}")),
                                    ),
                            )
                            .child(
                                div()
                                    .id("overflow-close-all-top")
                                    .role(Role::Button)
                                    .aria_label("Close All Tabs")
                                    .px(px(8.0))
                                    .py(px(3.0))
                                    .rounded(px(5.0))
                                    .bg(c(t.input_background))
                                    .text_size(px(11.0))
                                    .text_color(c(t.error_foreground))
                                    .hover(|s| s.bg(c(t.list_hover_background)))
                                    .cursor_pointer()
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.workbench.close_all_tabs();
                                        this.prune_reader_states();
                                        this.workbench.layout.dismiss_overlay();
                                        window.focus(&this.focus_handle, cx);
                                        cx.notify();
                                    }))
                                    .child("Close All"),
                            ),
                    )
                    .child(list)
                    .child(
                        div()
                            .pt(px(6.0))
                            .px(px(2.0))
                            .border_t_1()
                            .border_color(c(t.border))
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .child(
                                div()
                                    .id("overflow-new-tab-btn")
                                    .role(Role::Button)
                                    .aria_label("New Untitled File")
                                    .px(px(8.0))
                                    .py(px(4.0))
                                    .rounded(px(5.0))
                                    .flex()
                                    .items_center()
                                    .gap(px(5.0))
                                    .text_size(px(11.5))
                                    .text_color(c(t.quick_input_foreground))
                                    .hover(|s| s.bg(c(t.list_hover_background)))
                                    .cursor_pointer()
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.workbench.new_untitled_tab();
                                        this.workbench.layout.dismiss_overlay();
                                        window.focus(&this.focus_handle, cx);
                                        cx.notify();
                                    }))
                                    .child(icon_svg(Icon::Plus, 12.0, t.description_foreground))
                                    .child("New File"),
                            )
                            .child(
                                div()
                                    .id("overflow-close-all-btn")
                                    .role(Role::Button)
                                    .aria_label("Close All Open Tabs")
                                    .px(px(8.0))
                                    .py(px(4.0))
                                    .rounded(px(5.0))
                                    .flex()
                                    .items_center()
                                    .gap(px(5.0))
                                    .text_size(px(11.5))
                                    .text_color(c(t.error_foreground))
                                    .hover(|s| s.bg(c(t.list_hover_background)))
                                    .cursor_pointer()
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.workbench.close_all_tabs();
                                        this.prune_reader_states();
                                        this.workbench.layout.dismiss_overlay();
                                        window.focus(&this.focus_handle, cx);
                                        cx.notify();
                                    }))
                                    .child(icon_svg(Icon::Close, 12.0, t.error_foreground))
                                    .child(format!("Close All ({total_tabs})")),
                            ),
                    );

                Some(
                    div()
                        .id("tab-overflow-scrim")
                        .absolute()
                        .inset_0()
                        .flex()
                        .justify_end()
                        .pt(px(72.0))
                        .pr_3()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, window, cx| {
                                this.workbench.layout.dismiss_overlay();
                                window.focus(&this.focus_handle, cx);
                                cx.notify();
                            }),
                        )
                        .child(menu)
                        .into_any_element(),
                )
            }
            OverlayKind::GoToLine => {
                let total = self
                    .workbench
                    .active_buffer_info()
                    .map(|i| i.line_count)
                    .unwrap_or(1);
                let q = if self.workbench.go_to_line_query.is_empty() {
                    format!(": Type a line number between 1 and {total} (or line:col)...")
                } else {
                    format!(":{}", self.workbench.go_to_line_query)
                };
                Some(
                    div()
                        .id("goto-line-scrim")
                        .absolute()
                        .inset_0()
                        .flex()
                        .justify_center()
                        .items_start()
                        .pt(px(40.0))
                        .bg(c(t.overlay_scrim))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, window, cx| {
                                this.workbench.layout.dismiss_overlay();
                                window.focus(&this.focus_handle, cx);
                                cx.notify();
                            }),
                        )
                        .child(
                            div()
                                .id("goto-line-dialog")
                                .role(Role::Dialog)
                                .aria_label("Go to Line")
                                .w(px(520.0))
                                .max_w(px((self.workbench.layout.window_width - 32.0).max(260.0)))
                                .p_2()
                                .rounded(px(8.0))
                                .bg(c(t.quick_input_background))
                                .border_1()
                                .border_color(c(t.border))
                                .shadow(floating_shadow())
                                .flex()
                                .flex_col()
                                .gap_2()
                                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                .child(
                                    div()
                                        .px_3()
                                        .py(px(6.0))
                                        .rounded(px(4.0))
                                        .bg(c(t.input_background))
                                        .border_1()
                                        .border_color(c(t.focus_border))
                                        .text_size(px(13.0))
                                        .text_color(c(t.quick_input_foreground))
                                        .child(q),
                                )
                                .child(
                                    div()
                                        .px_2()
                                        .text_size(px(11.0))
                                        .text_color(c(t.description_foreground))
                                        .child("Press Enter to jump · Backspace for Quick Open · Esc to cancel"),
                                ),
                        )
                        .into_any_element(),
                )
            }
            OverlayKind::QuickOpen => {
                let files = self.workbench.filtered_quick_open_files();
                let selected = self.workbench.quick_open_selected;
                let mut rows = div().flex().flex_col().gap(px(2.0)).mt_2();
                if files.is_empty() {
                    rows = rows.child(
                        div()
                            .px_3()
                            .py_2()
                            .text_size(px(12.0))
                            .text_color(c(t.description_foreground))
                            .child("No matching files in workspace"),
                    );
                } else {
                    for (idx, (path, rel)) in files.into_iter().take(12).enumerate() {
                        let is_sel = idx == selected;
                        let fname = path
                            .file_name()
                            .and_then(|n| n.to_str())
                            .unwrap_or(&rel)
                            .to_owned();
                        let dir_hint = Path::new(&rel)
                            .parent()
                            .map(|p| p.to_string_lossy().into_owned())
                            .unwrap_or_default();
                        let (badge, badge_col) = file_badge(&fname);

                        rows = rows.child(
                            div()
                                .id(("quick-open-item", idx))
                                .role(Role::MenuItem)
                                .aria_label(SharedString::from(rel.clone()))
                                .px_3()
                                .py(px(5.0))
                                .rounded(px(4.0))
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap_2()
                                .text_size(px(13.0))
                                .cursor_pointer()
                                .bg(c(if is_sel {
                                    t.list_active_selection_background
                                } else {
                                    t.quick_input_background
                                }))
                                .text_color(c(if is_sel {
                                    t.list_active_selection_foreground
                                } else {
                                    t.quick_input_foreground
                                }))
                                .hover(|s| {
                                    if is_sel {
                                        s
                                    } else {
                                        s.bg(c(t.list_hover_background))
                                    }
                                })
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.workbench.layout.dismiss_overlay();
                                    this.workbench.open_file_async(path.clone());
                                    window.focus(&this.focus_handle, cx);
                                    cx.notify();
                                }))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .flex()
                                        .items_center()
                                        .gap_2()
                                        .overflow_hidden()
                                        .child(
                                            div()
                                                .w(px(20.0))
                                                .flex_none()
                                                .text_size(px(9.0))
                                                .font_weight(FontWeight::BOLD)
                                                .text_color(c(badge_col))
                                                .child(badge),
                                        )
                                        .child(div().flex_1().min_w_0().truncate().child(fname)),
                                )
                                .child(
                                    div()
                                        .max_w(px(220.0))
                                        .flex_shrink(1.0)
                                        .truncate()
                                        .text_size(px(11.0))
                                        .text_color(c(t.description_foreground))
                                        .child(dir_hint),
                                ),
                        );
                    }
                }
                let q = if self.workbench.quick_open_query.is_empty() {
                    "Search files by name  ('>' commands, ':' go to line)".to_owned()
                } else {
                    self.workbench.quick_open_query.clone()
                };
                Some(
                    div()
                        .id("quick-open-scrim")
                        .absolute()
                        .inset_0()
                        .flex()
                        .justify_center()
                        .items_start()
                        .pt(px(40.0))
                        .bg(c(t.overlay_scrim))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, window, cx| {
                                this.workbench.layout.dismiss_overlay();
                                window.focus(&this.focus_handle, cx);
                                cx.notify();
                            }),
                        )
                        .child(
                            div()
                                .id("quick-open-dialog")
                                .role(Role::Dialog)
                                .aria_label("Go to File")
                                .w(px(580.0))
                                .max_w(px((self.workbench.layout.window_width - 32.0).max(260.0)))
                                .p_2()
                                .rounded(px(8.0))
                                .bg(c(t.quick_input_background))
                                .border_1()
                                .border_color(c(t.border))
                                .shadow(floating_shadow())
                                .flex()
                                .flex_col()
                                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                .child(
                                    div()
                                        .px_3()
                                        .py(px(6.0))
                                        .rounded(px(4.0))
                                        .bg(c(t.input_background))
                                        .border_1()
                                        .border_color(c(t.focus_border))
                                        .text_size(px(13.0))
                                        .text_color(c(t.quick_input_foreground))
                                        .child(q),
                                )
                                .child(rows),
                        )
                        .into_any_element(),
                )
            }
            OverlayKind::CommandPalette => {
                let cmds = self.workbench.filtered_palette_commands();
                let selected = self.workbench.palette_selected;
                let mut rows = div().flex().flex_col().gap(px(2.0)).mt_2();
                for (idx, cmd) in cmds.iter().take(12).enumerate() {
                    let is_sel = idx == selected;
                    let cmd_id = cmd.id;
                    rows = rows.child(
                        div()
                            .id(("palette-cmd", idx))
                            .role(Role::MenuItem)
                            .aria_label(cmd.title)
                            .px_3()
                            .py(px(6.0))
                            .rounded(px(4.0))
                            .flex()
                            .items_center()
                            .justify_between()
                            .text_size(px(13.0))
                            .cursor_pointer()
                            .bg(c(if is_sel {
                                t.list_active_selection_background
                            } else {
                                t.quick_input_background
                            }))
                            .text_color(c(if is_sel {
                                t.list_active_selection_foreground
                            } else {
                                t.quick_input_foreground
                            }))
                            .hover(|s| {
                                if is_sel {
                                    s
                                } else {
                                    s.bg(c(t.list_hover_background))
                                }
                            })
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.workbench.execute_command(cmd_id);
                                this.process_effects(cx);
                                window.focus(&this.focus_handle, cx);
                                cx.notify();
                            }))
                            .child(cmd.title)
                            .child(render_keycaps(cmd.shortcut, t)),
                    );
                }
                let q = if self.workbench.palette_query.is_empty() {
                    "> Type a command...  (Backspace for Go to File, Esc to close)".to_owned()
                } else {
                    format!("> {}", self.workbench.palette_query)
                };
                Some(
                    div()
                        .id("palette-scrim")
                        .absolute()
                        .inset_0()
                        .flex()
                        .justify_center()
                        .items_start()
                        .pt(px(40.0))
                        .bg(c(t.overlay_scrim))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, window, cx| {
                                this.workbench.layout.dismiss_overlay();
                                window.focus(&this.focus_handle, cx);
                                cx.notify();
                            }),
                        )
                        .child(
                            div()
                                .id("command-palette-dialog")
                                .role(Role::Dialog)
                                .aria_label("Command Palette")
                                .w(px(580.0))
                                .max_w(px((self.workbench.layout.window_width - 32.0).max(260.0)))
                                .p_2()
                                .rounded(px(8.0))
                                .bg(c(t.quick_input_background))
                                .border_1()
                                .border_color(c(t.border))
                                .shadow(floating_shadow())
                                .flex()
                                .flex_col()
                                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                .child(
                                    div()
                                        .px_3()
                                        .py(px(6.0))
                                        .rounded(px(4.0))
                                        .bg(c(t.input_background))
                                        .border_1()
                                        .border_color(c(t.focus_border))
                                        .text_size(px(13.0))
                                        .text_color(c(t.quick_input_foreground))
                                        .child(q),
                                )
                                .child(rows),
                        )
                        .into_any_element(),
                )
            }
        }
    }
}

impl Render for DreamApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let vp = window.viewport_size();
        self.workbench
            .layout
            .resize(f32::from(vp.width), f32::from(vp.height));

        let t = self.workbench.theme;
        let show_docked_sidebar = self.workbench.layout.is_sidebar_docked();
        let sidebar_w = self.workbench.layout.sidebar_width;
        let show_docked_panel = self.workbench.layout.is_panel_docked();
        let panel_h = if self.panel_maximized {
            (self.workbench.layout.window_height * 0.72).clamp(240.0, 900.0)
        } else {
            self.workbench.layout.panel_height_px()
        };
        if self.workbench.layout.panel_tab == PanelTab::Terminal
            && (show_docked_panel || self.workbench.layout.overlay == OverlayKind::PanelDrawer)
        {
            self.terminal.ensure_active_spawned();
        }
        let dragging_sidebar = self.drag_target == Some(DragTarget::SidebarSash);
        let dragging_panel = self.drag_target == Some(DragTarget::PanelSash);
        let dragging_split = self.drag_target == Some(DragTarget::SplitDivider);

        let mut editor_col = div()
            .id("editor-group")
            .role(Role::Main)
            .aria_label("Editor Group")
            .flex_1()
            .min_w_0()
            .min_h_0()
            .h_full()
            .flex()
            .flex_col()
            .bg(c(t.editor_background))
            .overflow_hidden();

        if self.workbench.tabs.is_empty() {
            editor_col = editor_col.child(self.render_empty_watermark(cx));
        } else {
            let (active_buf_id, reader_kind, view_mode) = self.active_view_mode();

            let build_canvas_host = |this: &Self, cx: &mut Context<Self>| {
                let mut canvas_host = div()
                    .id("editor-canvas-host")
                    .role(Role::TextInput)
                    .aria_label("Text Editor")
                    .relative()
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .w_full()
                    .h_full()
                    .overflow_hidden()
                    .cursor(CursorStyle::IBeam)
                    .on_mouse_down(MouseButton::Left, cx.listener(Self::on_editor_mouse_down))
                    .on_mouse_move(cx.listener(Self::on_editor_mouse_move))
                    .on_mouse_up(MouseButton::Left, cx.listener(Self::on_editor_mouse_up))
                    .on_scroll(cx.listener(Self::on_editor_scroll))
                    .child(EditorCanvasElement {
                        app: cx.entity(),
                        secondary: None,
                    });
                if let Some(find_widget) = this.render_floating_find_widget(cx) {
                    canvas_host = canvas_host.child(find_widget);
                }
                canvas_host
            };

            let workspace_body = if let Some(sec_buf) = self.split_editor_buffer {
                let act_w = if self.workbench.layout.breakpoint == Breakpoint::Compact {
                    metrics::ACTIVITYBAR_COMPACT_WIDTH
                } else {
                    metrics::ACTIVITYBAR_WIDTH
                };
                let sidebar_used = if show_docked_sidebar {
                    sidebar_w + 4.0
                } else {
                    0.0
                };
                let editor_w =
                    (self.workbench.layout.window_width - act_w - sidebar_used).max(320.0);
                let left_w = ((editor_w - 4.0) * self.split_ratio).clamp(160.0, editor_w - 160.0);
                let sec_scroll = self.split_editor_scroll;

                // Secondary pane header bar: click any open tab pill to switch the secondary file,
                // or click × to close the split.
                let mut sec_header = div()
                    .h(px(26.0))
                    .w_full()
                    .flex_none()
                    .px_2()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_1()
                    .bg(c(t.tabs_background))
                    .border_b_1()
                    .border_color(c(t.border));

                let mut sec_pills = div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .gap(px(2.0))
                    .overflow_hidden();

                for (tab_idx, tab) in self.workbench.tabs.iter().enumerate() {
                    let tid = tab.buffer_id;
                    let is_sec = tid == sec_buf;
                    let label = self
                        .workbench
                        .kernel
                        .buffer_info(tid)
                        .ok()
                        .and_then(|i| i.path)
                        .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
                        .unwrap_or_else(|| format!("Untitled-{}", tab_idx + 1));
                    sec_pills = sec_pills.child(
                        div()
                            .id(("sec-tab-pill", tab_idx))
                            .px(px(7.0))
                            .py(px(2.0))
                            .rounded(px(3.0))
                            .text_size(px(11.0))
                            .cursor_pointer()
                            .bg(c(if is_sec {
                                t.tab_active_background
                            } else {
                                RgbaColor(0)
                            }))
                            .text_color(c(if is_sec {
                                t.tab_active_foreground
                            } else {
                                t.tab_inactive_foreground
                            }))
                            .hover(|s| s.bg(c(t.list_hover_background)))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.split_editor_buffer = Some(tid);
                                this.split_editor_scroll = 0;
                                window.focus(&this.focus_handle, cx);
                                cx.notify();
                            }))
                            .child(label),
                    );
                }

                sec_header = sec_header.child(sec_pills).child(
                    div()
                        .id("close-split-editor-btn")
                        .role(Role::Button)
                        .aria_label("Close Split Editor (Ctrl+\\)")
                        .w(px(20.0))
                        .h(px(20.0))
                        .flex_none()
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(3.0))
                        .cursor_pointer()
                        .hover(|s| s.bg(c(t.list_hover_background)))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.toggle_split_editor();
                            window.focus(&this.focus_handle, cx);
                            cx.notify();
                        }))
                        .child(icon_svg(Icon::Close, 12.0, t.description_foreground)),
                );

                let secondary_pane = div()
                    .id("secondary-editor-pane")
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .h_full()
                    .flex()
                    .flex_col()
                    .overflow_hidden()
                    .bg(c(t.editor_background))
                    .child(sec_header)
                    .child(
                        div()
                            .id("secondary-editor-canvas-host")
                            .flex_1()
                            .min_w_0()
                            .min_h_0()
                            .w_full()
                            .overflow_hidden()
                            .cursor(CursorStyle::IBeam)
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, window, cx| {
                                    this.focus_secondary_editor_pane();
                                    window.focus(&this.focus_handle, cx);
                                    cx.notify();
                                }),
                            )
                            .on_scroll(cx.listener(|this, ev: &ScrollEvent, _, cx| {
                                let delta_lines = match ev.delta {
                                    ScrollDelta::Lines(pt) => -pt.y * 3.0,
                                    ScrollDelta::Pixels(pt) => -f32::from(pt.y) / 18.0,
                                };
                                this.split_editor_scroll_accum += delta_lines;
                                let steps = this.split_editor_scroll_accum.trunc() as isize;
                                if steps != 0 {
                                    this.split_editor_scroll_accum -= steps as f32;
                                    if steps > 0 {
                                        this.split_editor_scroll =
                                            this.split_editor_scroll.saturating_add(steps as usize);
                                    } else {
                                        this.split_editor_scroll = this
                                            .split_editor_scroll
                                            .saturating_sub(steps.unsigned_abs());
                                    }
                                    cx.notify();
                                }
                            }))
                            .child(EditorCanvasElement {
                                app: cx.entity(),
                                secondary: Some((sec_buf, sec_scroll)),
                            }),
                    );

                let active_pane = div()
                    .id("active-split-editor-pane")
                    .relative()
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .h_full()
                    .flex()
                    .flex_col()
                    .overflow_hidden()
                    .child(
                        div()
                            .h(px(2.0))
                            .w_full()
                            .flex_none()
                            .bg(c(t.focus_border)),
                    )
                    .child(build_canvas_host(self, cx));

                let (left_pane, right_pane) = if self.split_editor_active_right {
                    (secondary_pane.into_any_element(), active_pane.into_any_element())
                } else {
                    (active_pane.into_any_element(), secondary_pane.into_any_element())
                };

                div()
                    .id("split-editor-panes")
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .flex()
                    .overflow_hidden()
                    .child(
                        div()
                            .w(px(left_w))
                            .h_full()
                            .flex_none()
                            .flex()
                            .overflow_hidden()
                            .child(left_pane),
                    )
                    .child(
                        div()
                            .id("split-editor-sash")
                            .w(px(4.0))
                            .h_full()
                            .flex_none()
                            .cursor(CursorStyle::ResizeLeftRight)
                            .bg(c(if dragging_split {
                                t.focus_border
                            } else {
                                t.border
                            }))
                            .hover(|s| s.bg(c(t.focus_border)))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    this.drag_target = Some(DragTarget::SplitDivider);
                                    cx.notify();
                                }),
                            ),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .flex()
                            .overflow_hidden()
                            .child(right_pane),
                    )
                    .into_any_element()
            } else {
                match (active_buf_id, view_mode) {
                    (Some(buf_id), TabViewMode::Preview) => {
                        let kind = reader_kind.unwrap_or(ReaderKind::Hex);
                        render_reader_pane(self, buf_id, kind, cx)
                    }
                    (Some(buf_id), TabViewMode::SplitPreview) => {
                        let kind = reader_kind.unwrap_or(ReaderKind::Hex);
                        let act_w = if self.workbench.layout.breakpoint == Breakpoint::Compact {
                            metrics::ACTIVITYBAR_COMPACT_WIDTH
                        } else {
                            metrics::ACTIVITYBAR_WIDTH
                        };
                        let sidebar_used = if show_docked_sidebar {
                            sidebar_w + 4.0
                        } else {
                            0.0
                        };
                        let editor_w =
                            (self.workbench.layout.window_width - act_w - sidebar_used).max(320.0);
                        let left_w =
                            ((editor_w - 4.0) * self.split_ratio).clamp(160.0, editor_w - 160.0);
                        let canvas_host = build_canvas_host(self, cx);
                        let preview_pane = render_reader_pane(self, buf_id, kind, cx);
                        div()
                            .id("split-editor-preview")
                            .flex_1()
                            .min_h_0()
                            .w_full()
                            .flex()
                            .overflow_hidden()
                            .child(
                                div()
                                    .w(px(left_w))
                                    .h_full()
                                    .flex_none()
                                    .flex()
                                    .overflow_hidden()
                                    .child(canvas_host),
                            )
                            .child(
                                div()
                                    .id("split-preview-sash")
                                    .w(px(4.0))
                                    .h_full()
                                    .flex_none()
                                    .cursor(CursorStyle::ResizeLeftRight)
                                    .bg(c(if dragging_split {
                                        t.focus_border
                                    } else {
                                        t.border
                                    }))
                                    .hover(|s| s.bg(c(t.focus_border)))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| {
                                            this.drag_target = Some(DragTarget::SplitDivider);
                                            cx.notify();
                                        }),
                                    ),
                            )
                            .child(preview_pane)
                            .into_any_element()
                    }
                    _ => build_canvas_host(self, cx).into_any_element(),
                }
            };

            editor_col = editor_col
                .child(self.render_tabs_bar(active_buf_id, reader_kind, view_mode, cx))
                .child(self.render_breadcrumbs(cx))
                .child(self.render_non_modal_banners(cx))
                .child(workspace_body);
        }

        if show_docked_panel {
            editor_col = editor_col
                .child(
                    div()
                        .id("panel-resize-sash")
                        .h(px(4.0))
                        .w_full()
                        .flex_none()
                        .cursor(CursorStyle::ResizeUpDown)
                        .bg(c(if dragging_panel {
                            t.focus_border
                        } else {
                            t.border
                        }))
                        .hover(|s| s.bg(c(t.focus_border)))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                this.drag_target = Some(DragTarget::PanelSash);
                                cx.notify();
                            }),
                        ),
                )
                .child(self.render_bottom_panel(panel_h, cx));
        }

        let mut body = div()
            .flex_1()
            .min_h_0()
            .w_full()
            .flex()
            .overflow_hidden()
            .child(self.render_activity_bar(cx));

        if show_docked_sidebar {
            body = body
                .child(self.render_sidebar_contents(sidebar_w, cx))
                .child(
                    div()
                        .id("sidebar-resize-sash")
                        .w(px(4.0))
                        .h_full()
                        .flex_none()
                        .cursor(CursorStyle::ResizeLeftRight)
                        .bg(c(if dragging_sidebar {
                            t.focus_border
                        } else {
                            t.border
                        }))
                        .hover(|s| s.bg(c(t.focus_border)))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                this.drag_target = Some(DragTarget::SidebarSash);
                                cx.notify();
                            }),
                        ),
                );
        }
        body = body.child(editor_col);

        let mut root = div()
            .id("dream-workbench-root")
            .role(Role::Application)
            .aria_label("Dream IDE")
            .key_context("DreamWorkbench")
            .track_focus(&self.focus_handle)
            .on_drop(cx.listener(Self::on_external_drop))
            .on_mouse_move(cx.listener(Self::on_root_mouse_move))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_root_mouse_up))
            .on_action(cx.listener(Self::on_save))
            .on_action(cx.listener(Self::on_save_as))
            .on_action(cx.listener(Self::on_open_file))
            .on_action(cx.listener(Self::on_open_folder))
            .on_action(cx.listener(Self::on_quick_open))
            .on_action(cx.listener(Self::on_go_to_line))
            .on_action(cx.listener(Self::on_new_tab))
            .on_action(cx.listener(Self::on_close_tab))
            .on_action(cx.listener(Self::on_next_tab))
            .on_action(cx.listener(Self::on_prev_tab))
            .on_action(cx.listener(Self::on_quit))
            .on_action(cx.listener(Self::on_undo))
            .on_action(cx.listener(Self::on_redo))
            .on_action(cx.listener(Self::on_copy))
            .on_action(cx.listener(Self::on_cut))
            .on_action(cx.listener(Self::on_paste))
            .on_action(cx.listener(Self::on_select_all))
            .on_action(cx.listener(Self::on_find))
            .on_action(cx.listener(Self::on_find_in_files))
            .on_action(cx.listener(Self::on_replace))
            .on_action(cx.listener(Self::on_select_next_occurrence))
            .on_action(cx.listener(Self::on_select_line))
            .on_action(cx.listener(Self::on_delete_line))
            .on_action(cx.listener(Self::on_duplicate_line))
            .on_action(cx.listener(Self::on_duplicate_line_up))
            .on_action(cx.listener(Self::on_move_line_up))
            .on_action(cx.listener(Self::on_move_line_down))
            .on_action(cx.listener(Self::on_jump_to_matching_bracket))
            .on_action(cx.listener(Self::on_toggle_comment))
            .on_action(cx.listener(Self::on_outdent))
            .on_action(cx.listener(Self::on_toggle_sidebar))
            .on_action(cx.listener(Self::on_toggle_panel))
            .on_action(cx.listener(Self::on_toggle_terminal))
            .on_action(cx.listener(Self::on_new_terminal))
            .on_action(cx.listener(Self::on_split_terminal))
            .on_action(cx.listener(Self::on_split_editor))
            .on_action(cx.listener(Self::on_toggle_preview))
            .on_action(cx.listener(Self::on_toggle_split_preview))
            .on_action(cx.listener(Self::on_command_palette))
            .on_action(cx.listener(Self::on_open_settings))
            .on_action(cx.listener(Self::on_toggle_word_wrap))
            .on_action(cx.listener(Self::on_show_problems))
            .on_action(cx.listener(Self::on_toggle_theme))
            .on_action(cx.listener(Self::on_zoom_in))
            .on_action(cx.listener(Self::on_zoom_out))
            .on_action(cx.listener(Self::on_zoom_reset))
            .on_action(cx.listener(Self::on_allow_large_edit))
            .on_action(cx.listener(Self::on_toggle_telemetry))
            .on_action(cx.listener(Self::on_escape))
            .on_action(cx.listener(Self::on_backspace))
            .on_action(cx.listener(Self::on_word_backspace))
            .on_action(cx.listener(Self::on_delete))
            .on_action(cx.listener(Self::on_word_delete))
            .on_action(cx.listener(Self::on_enter))
            .on_action(cx.listener(Self::on_tab_key))
            .on_action(cx.listener(Self::on_left))
            .on_action(cx.listener(Self::on_right))
            .on_action(cx.listener(Self::on_word_left))
            .on_action(cx.listener(Self::on_word_right))
            .on_action(cx.listener(Self::on_select_word_left))
            .on_action(cx.listener(Self::on_select_word_right))
            .on_action(cx.listener(Self::on_up))
            .on_action(cx.listener(Self::on_down))
            .on_action(cx.listener(Self::on_select_left))
            .on_action(cx.listener(Self::on_select_right))
            .on_action(cx.listener(Self::on_select_up))
            .on_action(cx.listener(Self::on_select_down))
            .on_action(cx.listener(Self::on_home))
            .on_action(cx.listener(Self::on_end))
            .on_action(cx.listener(Self::on_select_home))
            .on_action(cx.listener(Self::on_select_end))
            .on_action(cx.listener(Self::on_doc_start))
            .on_action(cx.listener(Self::on_doc_end))
            .on_action(cx.listener(Self::on_page_up))
            .on_action(cx.listener(Self::on_page_down))
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .bg(c(t.editor_background))
            .text_color(c(t.editor_foreground))
            .child(self.render_titlebar(cx))
            .child(body)
            .child(self.render_status_bar(cx));

        if let Some(toast) = self.render_toast(cx) {
            root = root.child(toast);
        }
        if let Some(menu_dropdown) = render_menubar_dropdown(self, cx) {
            root = root.child(menu_dropdown);
        }
        if let Some(ctx_menu) = self.render_context_menu(cx) {
            root = root.child(ctx_menu);
        }
        if let Some(overlay) = self.render_overlay(cx) {
            root = root.child(overlay);
        }
        if self.workbench.settings_open {
            root = root.child(self.render_settings_overlay(cx));
        }
        root
    }
}
