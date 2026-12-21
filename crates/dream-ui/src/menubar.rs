//! VS Code-faithful Custom Menubar (`File`, `Edit`, `Selection`, `View`, `Go`, `Help`)
//! for Dream IDE (`dream-ui`), modeled after VS Code's `menubarControl.ts` and `titlebarPart.ts`.
//!
//! Features:
//! - Authentic top-level menus (`File`, `Edit`, `Selection`, `View`, `Go`, `Help`) with
//!   hover-to-switch when a menu is open, separators, right-aligned shortcuts, checked
//!   toggles, dynamic enablement (`Save`, `Save All`, `Revert File`, `Close Editor`), and
//!   a live `File > Open Recent ▸` submenu.
//! - Keyboard navigation while open (`Left`/`Right` switch menus, `Up`/`Down` move highlight,
//!   `Enter` invokes, `Esc` dismisses).
//! - Responsive Compact Menu (`☰`) collapse when the window is narrow (`< 920 px`) so the
//!   titlebar never crowds the centered VS Code Command Center pill.

use crate::app::{DreamApp, floating_shadow};
use crate::readers::{ReaderKind, TabViewMode};
use crate::theme_bridge::c;
use dream_workbench::layout::{ActivityView, Breakpoint, FocusTarget};
use dream_workbench::theme::{RgbaColor, ThemeKind, metrics};
use gpui::{
    AnyElement, Context, FontWeight, MouseButton, Role, SharedString, Window, div, prelude::*, px,
};
use std::path::PathBuf;

/// Top-level VS Code menus rendered in the custom titlebar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TopMenu {
    File,
    Edit,
    Selection,
    View,
    Go,
    Terminal,
    Help,
}

impl TopMenu {
    pub const ALL: [Self; 7] = [
        Self::File,
        Self::Edit,
        Self::Selection,
        Self::View,
        Self::Go,
        Self::Terminal,
        Self::Help,
    ];

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::File => "File",
            Self::Edit => "Edit",
            Self::Selection => "Selection",
            Self::View => "View",
            Self::Go => "Go",
            Self::Terminal => "Terminal",
            Self::Help => "Help",
        }
    }

    #[must_use]
    pub const fn id(self) -> &'static str {
        match self {
            Self::File => "menubar-file",
            Self::Edit => "menubar-edit",
            Self::Selection => "menubar-selection",
            Self::View => "menubar-view",
            Self::Go => "menubar-go",
            Self::Terminal => "menubar-terminal",
            Self::Help => "menubar-help",
        }
    }

    #[must_use]
    pub const fn index(self) -> usize {
        match self {
            Self::File => 0,
            Self::Edit => 1,
            Self::Selection => 2,
            Self::View => 3,
            Self::Go => 4,
            Self::Terminal => 5,
            Self::Help => 6,
        }
    }

    /// Approximate x-anchor (in px from window left) for the dropdown directly beneath each menu.
    #[must_use]
    pub const fn dropdown_left_px(self) -> f32 {
        match self {
            Self::File => 34.0,
            Self::Edit => 74.0,
            Self::Selection => 114.0,
            Self::View => 184.0,
            Self::Go => 228.0,
            Self::Terminal => 262.0,
            Self::Help => 328.0,
        }
    }

    #[must_use]
    pub const fn prev(self) -> Self {
        let idx = (self.index() + Self::ALL.len() - 1) % Self::ALL.len();
        Self::ALL[idx]
    }

    #[must_use]
    pub const fn next(self) -> Self {
        let idx = (self.index() + 1) % Self::ALL.len();
        Self::ALL[idx]
    }
}

/// Interactive state for the custom menubar held by [`DreamApp`].
#[derive(Debug, Default)]
pub struct MenubarState {
    pub open_menu: Option<TopMenu>,
    pub compact_picker_open: bool,
    pub recent_submenu_open: bool,
    pub selected_index: Option<usize>,
}

impl MenubarState {
    #[must_use]
    pub const fn is_open(&self) -> bool {
        self.open_menu.is_some() || self.compact_picker_open
    }

    pub fn close(&mut self) {
        self.open_menu = None;
        self.compact_picker_open = false;
        self.recent_submenu_open = false;
        self.selected_index = None;
    }

    pub fn open(&mut self, menu: TopMenu) {
        self.open_menu = Some(menu);
        self.compact_picker_open = false;
        self.recent_submenu_open = false;
        self.selected_index = None;
    }
}

/// Concrete executable action for a menu entry.
#[derive(Debug, Clone)]
pub enum MenuAction {
    WorkbenchCmd(&'static str),
    OpenRecentFile(PathBuf),
    OpenRecentFolder(PathBuf),
    Cut,
    Copy,
    Paste,
    SelectAll,
    FindInFiles,
    CommandPalette,
    QuickOpen,
    GoToLine,
    NextTab,
    PrevTab,
    ShowActivity(ActivityView),
    TogglePreview,
    ToggleSplitPreview,
    SplitEditor,
    NewTerminal,
    SplitTerminal,
    ClearTerminal,
    KillTerminal,
    Quit,
    AboutDream,
}

/// Single row inside a dropdown menu.
#[derive(Debug, Clone)]
pub enum MenuEntry {
    Separator,
    Item {
        label: String,
        shortcut: &'static str,
        enabled: bool,
        checked: Option<bool>,
        action: MenuAction,
    },
    RecentSubmenu {
        label: &'static str,
    },
}

/// Builds the context-aware menu entries for `menu` reflecting current editor/workbench state
/// (dynamic enablement & checkmarks matching VS Code's `IMenubarData`).
pub fn build_menu_entries(app: &DreamApp, menu: TopMenu) -> Vec<MenuEntry> {
    let has_tab = !app.workbench.tabs.is_empty();
    let active_info = app.workbench.active_buffer_info();
    let has_path = active_info.as_ref().is_some_and(|i| i.path.is_some());
    let has_dirty = app.workbench.has_dirty_tabs();
    let has_selection = app
        .workbench
        .active_tab()
        .is_some_and(|t| t.view.selections.iter().any(|s| !s.is_empty()));
    let sidebar_visible = app.workbench.layout.is_sidebar_docked()
        || app.workbench.layout.is_sidebar_overlay();
    let panel_visible = app.workbench.layout.is_panel_docked();
    let reader_kind = app.active_reader_kind();
    let active_mode = app
        .workbench
        .active_tab()
        .and_then(|t| app.reader_state(t.buffer_id))
        .map(|s| s.mode)
        .unwrap_or(TabViewMode::Editor);
    let can_split = reader_kind.is_some_and(ReaderKind::supports_split);
    let preview_name = reader_kind.map(ReaderKind::button_label).unwrap_or("Hex");

    match menu {
        TopMenu::File => vec![
            MenuEntry::Item {
                label: "New Text File".into(),
                shortcut: "Ctrl+N",
                enabled: true,
                checked: None,
                action: MenuAction::WorkbenchCmd("file.new"),
            },
            MenuEntry::Separator,
            MenuEntry::Item {
                label: "Open File…".into(),
                shortcut: "Ctrl+O",
                enabled: true,
                checked: None,
                action: MenuAction::WorkbenchCmd("file.open"),
            },
            MenuEntry::Item {
                label: "Open Folder…".into(),
                shortcut: "Ctrl+Shift+O",
                enabled: true,
                checked: None,
                action: MenuAction::WorkbenchCmd("file.openFolder"),
            },
            MenuEntry::RecentSubmenu {
                label: "Open Recent",
            },
            MenuEntry::Separator,
            MenuEntry::Item {
                label: "Save".into(),
                shortcut: "Ctrl+S",
                enabled: has_tab,
                checked: None,
                action: MenuAction::WorkbenchCmd("file.save"),
            },
            MenuEntry::Item {
                label: "Save As…".into(),
                shortcut: "Ctrl+Shift+S",
                enabled: has_tab,
                checked: None,
                action: MenuAction::WorkbenchCmd("file.saveAs"),
            },
            MenuEntry::Item {
                label: "Save All".into(),
                shortcut: "",
                enabled: has_dirty,
                checked: None,
                action: MenuAction::WorkbenchCmd("file.saveAll"),
            },
            MenuEntry::Separator,
            MenuEntry::Item {
                label: "Revert File".into(),
                shortcut: "",
                enabled: has_path,
                checked: None,
                action: MenuAction::WorkbenchCmd("file.revert"),
            },
            MenuEntry::Item {
                label: "Close Editor".into(),
                shortcut: "Ctrl+W",
                enabled: has_tab,
                checked: None,
                action: MenuAction::WorkbenchCmd("file.closeTab"),
            },
            MenuEntry::Separator,
            MenuEntry::Item {
                label: "Exit".into(),
                shortcut: "Ctrl+Q",
                enabled: true,
                checked: None,
                action: MenuAction::Quit,
            },
        ],
        TopMenu::Edit => vec![
            MenuEntry::Item {
                label: "Undo".into(),
                shortcut: "Ctrl+Z",
                enabled: has_tab,
                checked: None,
                action: MenuAction::WorkbenchCmd("edit.undo"),
            },
            MenuEntry::Item {
                label: "Redo".into(),
                shortcut: "Ctrl+Y",
                enabled: has_tab,
                checked: None,
                action: MenuAction::WorkbenchCmd("edit.redo"),
            },
            MenuEntry::Separator,
            MenuEntry::Item {
                label: "Cut".into(),
                shortcut: "Ctrl+X",
                enabled: has_selection,
                checked: None,
                action: MenuAction::Cut,
            },
            MenuEntry::Item {
                label: "Copy".into(),
                shortcut: "Ctrl+C",
                enabled: has_selection,
                checked: None,
                action: MenuAction::Copy,
            },
            MenuEntry::Item {
                label: "Paste".into(),
                shortcut: "Ctrl+V",
                enabled: has_tab,
                checked: None,
                action: MenuAction::Paste,
            },
            MenuEntry::Separator,
            MenuEntry::Item {
                label: "Find".into(),
                shortcut: "Ctrl+F",
                enabled: has_tab,
                checked: None,
                action: MenuAction::WorkbenchCmd("edit.find"),
            },
            MenuEntry::Item {
                label: "Replace".into(),
                shortcut: "Ctrl+H",
                enabled: has_tab,
                checked: None,
                action: MenuAction::WorkbenchCmd("edit.replace"),
            },
            MenuEntry::Separator,
            MenuEntry::Item {
                label: "Find in Files".into(),
                shortcut: "Ctrl+Shift+F",
                enabled: true,
                checked: None,
                action: MenuAction::FindInFiles,
            },
            MenuEntry::Separator,
            MenuEntry::Item {
                label: "Delete Line".into(),
                shortcut: "Ctrl+Shift+K",
                enabled: has_tab,
                checked: None,
                action: MenuAction::WorkbenchCmd("edit.deleteLine"),
            },
        ],
        TopMenu::Selection => vec![
            MenuEntry::Item {
                label: "Select All".into(),
                shortcut: "Ctrl+A",
                enabled: has_tab,
                checked: None,
                action: MenuAction::SelectAll,
            },
            MenuEntry::Item {
                label: "Expand Line Selection".into(),
                shortcut: "Ctrl+L",
                enabled: has_tab,
                checked: None,
                action: MenuAction::WorkbenchCmd("edit.selectLine"),
            },
            MenuEntry::Separator,
            MenuEntry::Item {
                label: "Copy Line Down".into(),
                shortcut: "Shift+Alt+Down",
                enabled: has_tab,
                checked: None,
                action: MenuAction::WorkbenchCmd("edit.duplicateLine"),
            },
            MenuEntry::Item {
                label: "Move Line Up".into(),
                shortcut: "Alt+Up",
                enabled: has_tab,
                checked: None,
                action: MenuAction::WorkbenchCmd("edit.moveLineUp"),
            },
            MenuEntry::Item {
                label: "Move Line Down".into(),
                shortcut: "Alt+Down",
                enabled: has_tab,
                checked: None,
                action: MenuAction::WorkbenchCmd("edit.moveLineDown"),
            },
            MenuEntry::Separator,
            MenuEntry::Item {
                label: "Add Next Occurrence".into(),
                shortcut: "Ctrl+D",
                enabled: has_tab,
                checked: None,
                action: MenuAction::WorkbenchCmd("edit.selectNextOccurrence"),
            },
            MenuEntry::Separator,
            MenuEntry::Item {
                label: "Toggle Line Comment".into(),
                shortcut: "Ctrl+/",
                enabled: has_tab,
                checked: None,
                action: MenuAction::WorkbenchCmd("edit.toggleComment"),
            },
            MenuEntry::Item {
                label: "Indent Line".into(),
                shortcut: "Tab",
                enabled: has_tab,
                checked: None,
                action: MenuAction::WorkbenchCmd("edit.indent"),
            },
            MenuEntry::Item {
                label: "Outdent Line".into(),
                shortcut: "Shift+Tab",
                enabled: has_tab,
                checked: None,
                action: MenuAction::WorkbenchCmd("edit.outdent"),
            },
            MenuEntry::Separator,
            MenuEntry::Item {
                label: "Join Lines".into(),
                shortcut: "",
                enabled: has_tab,
                checked: None,
                action: MenuAction::WorkbenchCmd("edit.joinLines"),
            },
            MenuEntry::Item {
                label: "Sort Lines Ascending".into(),
                shortcut: "",
                enabled: has_tab,
                checked: None,
                action: MenuAction::WorkbenchCmd("edit.sortLinesAsc"),
            },
            MenuEntry::Item {
                label: "Trim Trailing Whitespace".into(),
                shortcut: "",
                enabled: has_tab,
                checked: None,
                action: MenuAction::WorkbenchCmd("edit.trimTrailingWhitespace"),
            },
        ],
        TopMenu::View => vec![
            MenuEntry::Item {
                label: "Command Palette…".into(),
                shortcut: "Ctrl+Shift+P",
                enabled: true,
                checked: None,
                action: MenuAction::CommandPalette,
            },
            MenuEntry::Separator,
            MenuEntry::Item {
                label: "Explorer".into(),
                shortcut: "",
                enabled: true,
                checked: Some(
                    sidebar_visible
                        && app.workbench.layout.active_activity == ActivityView::Explorer,
                ),
                action: MenuAction::ShowActivity(ActivityView::Explorer),
            },
            MenuEntry::Item {
                label: "Search".into(),
                shortcut: "",
                enabled: true,
                checked: Some(
                    sidebar_visible && app.workbench.layout.active_activity == ActivityView::Search,
                ),
                action: MenuAction::ShowActivity(ActivityView::Search),
            },
            MenuEntry::Item {
                label: "Problems".into(),
                shortcut: "",
                enabled: true,
                checked: Some(
                    sidebar_visible
                        && app.workbench.layout.active_activity == ActivityView::Problems,
                ),
                action: MenuAction::ShowActivity(ActivityView::Problems),
            },
            MenuEntry::Separator,
            MenuEntry::Item {
                label: "Primary Side Bar".into(),
                shortcut: "Ctrl+B",
                enabled: true,
                checked: Some(sidebar_visible),
                action: MenuAction::WorkbenchCmd("view.toggleSidebar"),
            },
            MenuEntry::Item {
                label: "Panel".into(),
                shortcut: "Ctrl+J",
                enabled: true,
                checked: Some(panel_visible),
                action: MenuAction::WorkbenchCmd("view.togglePanel"),
            },
            MenuEntry::Item {
                label: "Terminal".into(),
                shortcut: "Ctrl+`",
                enabled: true,
                checked: Some(
                    panel_visible
                        && app.workbench.layout.panel_tab == dream_workbench::layout::PanelTab::Terminal,
                ),
                action: MenuAction::WorkbenchCmd("view.toggleTerminal"),
            },
            MenuEntry::Item {
                label: "Split Editor Right".into(),
                shortcut: "Ctrl+\\",
                enabled: has_tab,
                checked: Some(app.split_editor_buffer.is_some()),
                action: MenuAction::SplitEditor,
            },
            MenuEntry::Separator,
            MenuEntry::Item {
                label: format!("Toggle {preview_name} View"),
                shortcut: "Ctrl+Shift+V",
                enabled: has_tab,
                checked: Some(active_mode == TabViewMode::Preview),
                action: MenuAction::TogglePreview,
            },
            MenuEntry::Item {
                label: "Split Live Preview".into(),
                shortcut: "Ctrl+Alt+V",
                enabled: has_tab && can_split,
                checked: Some(active_mode == TabViewMode::SplitPreview),
                action: MenuAction::ToggleSplitPreview,
            },
            MenuEntry::Separator,
            MenuEntry::Item {
                label: match app.workbench.theme.kind {
                    ThemeKind::DarkModern => "Switch to Light Modern Theme".into(),
                    ThemeKind::LightModern => "Switch to Dark Modern Theme".into(),
                },
                shortcut: "Ctrl+Alt+T",
                enabled: true,
                checked: None,
                action: MenuAction::WorkbenchCmd("view.toggleTheme"),
            },
            MenuEntry::Item {
                label: "Zoom In".into(),
                shortcut: "Ctrl+=",
                enabled: true,
                checked: None,
                action: MenuAction::WorkbenchCmd("view.zoomIn"),
            },
            MenuEntry::Item {
                label: "Zoom Out".into(),
                shortcut: "Ctrl+-",
                enabled: true,
                checked: None,
                action: MenuAction::WorkbenchCmd("view.zoomOut"),
            },
            MenuEntry::Item {
                label: "Reset Zoom".into(),
                shortcut: "Ctrl+0",
                enabled: true,
                checked: None,
                action: MenuAction::WorkbenchCmd("view.zoomReset"),
            },
            MenuEntry::Item {
                label: "Frame Telemetry (120 Hz)".into(),
                shortcut: "F12",
                enabled: true,
                checked: Some(app.workbench.layout.show_frame_telemetry),
                action: MenuAction::WorkbenchCmd("view.toggleTelemetry"),
            },
        ],
        TopMenu::Go => vec![
            MenuEntry::Item {
                label: "Go to File…".into(),
                shortcut: "Ctrl+P",
                enabled: true,
                checked: None,
                action: MenuAction::QuickOpen,
            },
            MenuEntry::Item {
                label: "Go to Line/Column…".into(),
                shortcut: "Ctrl+G",
                enabled: has_tab,
                checked: None,
                action: MenuAction::GoToLine,
            },
            MenuEntry::Separator,
            MenuEntry::Item {
                label: "Next Editor".into(),
                shortcut: "Ctrl+Tab",
                enabled: app.workbench.tabs.len() > 1,
                checked: None,
                action: MenuAction::NextTab,
            },
            MenuEntry::Item {
                label: "Previous Editor".into(),
                shortcut: "Ctrl+Shift+Tab",
                enabled: app.workbench.tabs.len() > 1,
                checked: None,
                action: MenuAction::PrevTab,
            },
        ],
        TopMenu::Terminal => vec![
            MenuEntry::Item {
                label: "New Terminal".into(),
                shortcut: "Ctrl+Shift+`",
                enabled: true,
                checked: None,
                action: MenuAction::NewTerminal,
            },
            MenuEntry::Item {
                label: "Split Terminal".into(),
                shortcut: "Ctrl+Shift+5",
                enabled: true,
                checked: None,
                action: MenuAction::SplitTerminal,
            },
            MenuEntry::Separator,
            MenuEntry::Item {
                label: "Toggle Terminal Panel".into(),
                shortcut: "Ctrl+`",
                enabled: true,
                checked: Some(
                    panel_visible
                        && app.workbench.layout.panel_tab
                            == dream_workbench::layout::PanelTab::Terminal,
                ),
                action: MenuAction::WorkbenchCmd("view.toggleTerminal"),
            },
            MenuEntry::Item {
                label: "Clear Terminal".into(),
                shortcut: "Ctrl+L",
                enabled: true,
                checked: None,
                action: MenuAction::ClearTerminal,
            },
            MenuEntry::Item {
                label: "Kill Active Terminal".into(),
                shortcut: "",
                enabled: true,
                checked: None,
                action: MenuAction::KillTerminal,
            },
        ],
        TopMenu::Help => vec![
            MenuEntry::Item {
                label: "Show All Commands".into(),
                shortcut: "Ctrl+Shift+P",
                enabled: true,
                checked: None,
                action: MenuAction::CommandPalette,
            },
            MenuEntry::Item {
                label: "Unlock Large File Editing (>64 MiB)".into(),
                shortcut: "F5",
                enabled: has_tab,
                checked: None,
                action: MenuAction::WorkbenchCmd("buffer.allowLargeEdit"),
            },
            MenuEntry::Separator,
            MenuEntry::Item {
                label: "About Dream IDE".into(),
                shortcut: "",
                enabled: true,
                checked: None,
                action: MenuAction::AboutDream,
            },
        ],
    }
}

/// Executes a chosen [`MenuAction`], closes the menubar, and restores focus cleanly.
pub fn execute_menu_action(
    app: &mut DreamApp,
    action: MenuAction,
    window: &mut Window,
    cx: &mut Context<DreamApp>,
) {
    app.menubar.close();
    match action {
        MenuAction::WorkbenchCmd(cmd) => {
            app.workbench.execute_command(cmd);
            if cmd == "file.closeTab" {
                app.prune_reader_states_pub();
            }
            app.process_effects(cx);
        }
        MenuAction::OpenRecentFile(path) => {
            app.workbench.open_file_async(path);
            app.workbench.layout.focus = FocusTarget::Editor;
        }
        MenuAction::OpenRecentFolder(dir) => {
            app.workbench.set_workspace_root(dir);
        }
        MenuAction::Cut => {
            app.workbench.copy_selection();
            app.process_effects(cx);
            if app
                .workbench
                .active_tab()
                .is_some_and(|t| t.view.selections.iter().any(|s| !s.is_empty()))
            {
                app.workbench.backspace();
            }
        }
        MenuAction::Copy => {
            app.workbench.copy_selection();
            app.process_effects(cx);
        }
        MenuAction::Paste => {
            if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                app.workbench.insert_text(&text, false);
            }
        }
        MenuAction::SelectAll => {
            if let Some(info) = app.workbench.active_buffer_info()
                && let Some(tab) = app.workbench.active_tab_mut()
            {
                tab.view.selections = vec![dream_workbench::editor_state::Selection {
                    anchor: 0,
                    focus: info.byte_len,
                }];
            }
        }
        MenuAction::FindInFiles => {
            app.workbench.open_workspace_search();
        }
        MenuAction::CommandPalette => {
            app.workbench.open_command_palette();
        }
        MenuAction::QuickOpen => {
            app.workbench.open_quick_open();
        }
        MenuAction::GoToLine => {
            app.workbench.open_go_to_line();
        }
        MenuAction::NextTab => {
            app.workbench.cycle_tab(1);
        }
        MenuAction::PrevTab => {
            app.workbench.cycle_tab(-1);
        }
        MenuAction::ShowActivity(view) => {
            app.workbench.click_activity(view);
        }
        MenuAction::TogglePreview => {
            app.toggle_active_preview_mode();
        }
        MenuAction::ToggleSplitPreview => {
            app.toggle_active_split_preview_mode();
        }
        MenuAction::SplitEditor => {
            app.toggle_split_editor();
        }
        MenuAction::NewTerminal => {
            app.open_new_terminal(window, cx);
            return;
        }
        MenuAction::SplitTerminal => {
            app.split_active_terminal(window, cx);
            return;
        }
        MenuAction::ClearTerminal => {
            app.terminal.active_mut().clear_screen();
            app.workbench.layout.focus = FocusTarget::TerminalInput;
        }
        MenuAction::KillTerminal => {
            let was_last = app.terminal.close_active();
            if was_last {
                app.workbench.layout.panel_visible = false;
                app.workbench.layout.focus = FocusTarget::Editor;
            } else {
                app.workbench.layout.focus = FocusTarget::TerminalInput;
            }
        }
        MenuAction::Quit => {
            app.workbench.request_quit();
            app.process_effects(cx);
        }
        MenuAction::AboutDream => {
            app.show_toast(
                format!(
                    "Dream v{} · Desktop IDE + Embedded TUI (`dream -nw`) · MIT",
                    crate::DREAM_VERSION
                ),
                false,
            );
        }
    }
    window.focus(&app.focus_handle, cx);
    cx.notify();
}

/// Moves the keyboard highlight in the currently open dropdown menu (`delta = -1` or `+1`),
/// skipping separators and disabled items.
pub fn move_menu_selection(app: &mut DreamApp, delta: isize) {
    let Some(menu) = app.menubar.open_menu else {
        return;
    };
    let entries = build_menu_entries(app, menu);
    let selectable: Vec<usize> = entries
        .iter()
        .enumerate()
        .filter_map(|(i, e)| match e {
            MenuEntry::Item { enabled: true, .. } | MenuEntry::RecentSubmenu { .. } => Some(i),
            _ => None,
        })
        .collect();
    if selectable.is_empty() {
        return;
    }
    let next = match app.menubar.selected_index {
        None => {
            if delta >= 0 {
                selectable[0]
            } else {
                *selectable.last().unwrap()
            }
        }
        Some(cur) => {
            let pos = selectable.iter().position(|&i| i == cur).unwrap_or(0);
            let n = selectable.len() as isize;
            let next_pos = (pos as isize + delta).rem_euclid(n) as usize;
            selectable[next_pos]
        }
    };
    app.menubar.selected_index = Some(next);
}

/// Activates the currently keyboard-highlighted item in the open dropdown menu.
pub fn activate_selected_menu_item(
    app: &mut DreamApp,
    window: &mut Window,
    cx: &mut Context<DreamApp>,
) {
    let Some(menu) = app.menubar.open_menu else {
        return;
    };
    let Some(idx) = app.menubar.selected_index else {
        return;
    };
    let entries = build_menu_entries(app, menu);
    match entries.get(idx) {
        Some(MenuEntry::Item {
            enabled: true,
            action,
            ..
        }) => {
            execute_menu_action(app, action.clone(), window, cx);
        }
        Some(MenuEntry::RecentSubmenu { .. }) => {
            app.menubar.recent_submenu_open = !app.menubar.recent_submenu_open;
            cx.notify();
        }
        _ => {}
    }
}

/// Renders the left-side titlebar app badge + VS Code Custom Menubar (`File Edit Selection View Go Help`),
/// automatically collapsing to VS Code's Compact Menu (`☰`) on narrow windows (`< 920 px`).
pub fn render_menubar_buttons(app: &DreamApp, cx: &mut Context<DreamApp>) -> AnyElement {
    let t = app.workbench.theme;
    let use_compact_menu = app.workbench.layout.breakpoint == Breakpoint::Compact
        || app.workbench.layout.window_width < 920.0;

    let mut row = div().flex().items_center().gap(px(2.0)).child(
        div()
            .px(px(6.0))
            .py(px(2.0))
            .mr_1()
            .rounded(px(4.0))
            .bg(c(t.focus_border))
            .text_color(c(t.button_foreground))
            .font_weight(FontWeight::BOLD)
            .text_size(px(11.0))
            .child("D"),
    );

    if use_compact_menu {
        let is_open = app.menubar.is_open();
        row = row.child(
            div()
                .id("menubar-compact-btn")
                .role(Role::Menu)
                .aria_label("Application Menu")
                .px_2()
                .py(px(3.0))
                .rounded(px(4.0))
                .text_size(px(13.0))
                .cursor_pointer()
                .bg(c(if is_open {
                    t.list_hover_background
                } else {
                    t.title_bar_background
                }))
                .text_color(c(t.title_bar_foreground))
                .hover(|s| s.bg(c(t.list_hover_background)))
                .on_click(cx.listener(|this, _, _, cx| {
                    if this.menubar.is_open() {
                        this.menubar.close();
                    } else {
                        this.menubar.compact_picker_open = true;
                        this.menubar.open_menu = None;
                    }
                    cx.notify();
                }))
                .child("☰"),
        );
        return row.into_any_element();
    }

    for menu in TopMenu::ALL {
        let is_open = app.menubar.open_menu == Some(menu);
        row = row.child(
            div()
                .id(menu.id())
                .role(Role::MenuItem)
                .aria_label(menu.label())
                .px(px(7.0))
                .py(px(3.0))
                .rounded(px(4.0))
                .text_size(px(12.5))
                .cursor_pointer()
                .bg(c(if is_open {
                    t.list_hover_background
                } else {
                    t.title_bar_background
                }))
                .text_color(c(t.title_bar_foreground))
                .hover(|s| s.bg(c(t.list_hover_background)))
                .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                    if *hovered
                        && this.menubar.open_menu.is_some()
                        && this.menubar.open_menu != Some(menu)
                    {
                        this.menubar.open(menu);
                        cx.notify();
                    }
                }))
                .on_click(cx.listener(move |this, _, window, cx| {
                    if this.menubar.open_menu == Some(menu) {
                        this.menubar.close();
                        window.focus(&this.focus_handle, cx);
                    } else {
                        this.workbench.layout.dismiss_overlay();
                        this.menubar.open(menu);
                        window.focus(&this.focus_handle, cx);
                    }
                    cx.notify();
                }))
                .child(menu.label()),
        );
    }

    row.into_any_element()
}

/// Renders the floating VS Code dropdown menu overlay (and `Open Recent ▸` submenu or
/// Compact `☰` menu list) whenever a menubar menu is open.
pub fn render_menubar_dropdown(app: &DreamApp, cx: &mut Context<DreamApp>) -> Option<AnyElement> {
    if !app.menubar.is_open() {
        return None;
    }

    let t = app.workbench.theme;
    let compact = app.workbench.layout.breakpoint == Breakpoint::Compact;
    let top_y = if compact {
        metrics::TITLEBAR_COMPACT_HEIGHT
    } else {
        metrics::TITLEBAR_HEIGHT
    };

    let disabled_fg = match t.kind {
        ThemeKind::DarkModern => RgbaColor::rgb(0x6E7681),
        ThemeKind::LightModern => RgbaColor::rgb(0xA0A0A0),
    };

    // Transparent scrim under the titlebar so clicking anywhere outside closes the menu cleanly
    // while still allowing clicks/hovers on the top-level menubar buttons above `top_y`.
    let mut layer = div()
        .id("menubar-dropdown-layer")
        .absolute()
        .top(px(top_y))
        .left_0()
        .right_0()
        .bottom_0()
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|this, _, window, cx| {
                this.menubar.close();
                window.focus(&this.focus_handle, cx);
                cx.notify();
            }),
        );

    if app.menubar.compact_picker_open && app.menubar.open_menu.is_none() {
        let mut picker = div()
            .id("compact-menubar-popup")
            .role(Role::Menu)
            .aria_label("Application Menu")
            .absolute()
            .top(px(2.0))
            .left(px(8.0))
            .w(px(190.0))
            .py_1()
            .rounded(px(6.0))
            .bg(c(t.quick_input_background))
            .border_1()
            .border_color(c(t.border))
            .shadow(floating_shadow())
            .flex()
            .flex_col()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());

        for menu in TopMenu::ALL {
            picker = picker.child(
                div()
                    .id(("compact-menu-row", menu.index()))
                    .role(Role::MenuItem)
                    .aria_label(menu.label())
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
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.menubar.open(menu);
                        cx.notify();
                    }))
                    .child(menu.label())
                    .child(div().text_size(px(10.0)).child("▸")),
            );
        }

        layer = layer.child(picker);
        return Some(layer.into_any_element());
    }

    let menu = app.menubar.open_menu?;
    let entries = build_menu_entries(app, menu);
    let use_compact_menu = app.workbench.layout.breakpoint == Breakpoint::Compact
        || app.workbench.layout.window_width < 920.0;
    let dropdown_left = if use_compact_menu {
        8.0
    } else {
        menu.dropdown_left_px()
            .min((app.workbench.layout.window_width - 280.0).max(8.0))
    };

    let mut panel = div()
        .id("menubar-dropdown-panel")
        .role(Role::Menu)
        .aria_label(format!("{} Menu", menu.label()))
        .absolute()
        .top(px(2.0))
        .left(px(dropdown_left))
        .min_w(px(260.0))
        .py_1()
        .rounded(px(6.0))
        .bg(c(t.quick_input_background))
        .border_1()
        .border_color(c(t.border))
        .shadow(floating_shadow())
        .flex()
        .flex_col()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());

    let mut recent_row_top_px: f32 = 4.0;
    let mut y_cursor: f32 = 4.0;

    for (idx, entry) in entries.into_iter().enumerate() {
        let is_selected = app.menubar.selected_index == Some(idx);
        match entry {
            MenuEntry::Separator => {
                y_cursor += 9.0;
                panel = panel.child(
                    div()
                        .h(px(1.0))
                        .my(px(4.0))
                        .mx_2()
                        .bg(c(t.border)),
                );
            }
            MenuEntry::RecentSubmenu { label } => {
                recent_row_top_px = y_cursor;
                y_cursor += 26.0;
                let sub_open = app.menubar.recent_submenu_open || is_selected;
                panel = panel.child(
                    div()
                        .id(("menu-item", idx))
                        .role(Role::MenuItem)
                        .aria_label(label)
                        .h(px(26.0))
                        .mx_1()
                        .px_2()
                        .rounded(px(4.0))
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_4()
                        .text_size(px(12.5))
                        .cursor_pointer()
                        .bg(c(if sub_open {
                            t.list_active_selection_background
                        } else {
                            t.quick_input_background
                        }))
                        .text_color(c(if sub_open {
                            t.list_active_selection_foreground
                        } else {
                            t.quick_input_foreground
                        }))
                        .hover(|s| {
                            s.bg(c(t.list_active_selection_background))
                                .text_color(c(t.list_active_selection_foreground))
                        })
                        .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                            if *hovered && !this.menubar.recent_submenu_open {
                                this.menubar.recent_submenu_open = true;
                                cx.notify();
                            }
                        }))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.menubar.recent_submenu_open = !this.menubar.recent_submenu_open;
                            cx.notify();
                        }))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_1()
                                .child(div().w(px(16.0)))
                                .child(label),
                        )
                        .child(div().text_size(px(10.0)).child("▸")),
                );
            }
            MenuEntry::Item {
                label,
                shortcut,
                enabled,
                checked,
                action,
            } => {
                y_cursor += 26.0;
                let check_glyph = match checked {
                    Some(true) => "✓",
                    _ => "",
                };
                let mut item_el = div()
                    .id(("menu-item", idx))
                    .role(Role::MenuItem)
                    .aria_label(SharedString::from(label.clone()))
                    .h(px(26.0))
                    .mx_1()
                    .px_2()
                    .rounded(px(4.0))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_6()
                    .text_size(px(12.5));

                if enabled {
                    item_el = item_el
                        .cursor_pointer()
                        .bg(c(if is_selected {
                            t.list_active_selection_background
                        } else {
                            t.quick_input_background
                        }))
                        .text_color(c(if is_selected {
                            t.list_active_selection_foreground
                        } else {
                            t.quick_input_foreground
                        }))
                        .hover(|s| {
                            s.bg(c(t.list_active_selection_background))
                                .text_color(c(t.list_active_selection_foreground))
                        })
                        .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                            if *hovered && this.menubar.recent_submenu_open {
                                this.menubar.recent_submenu_open = false;
                                cx.notify();
                            }
                        }))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            execute_menu_action(this, action.clone(), window, cx);
                        }));
                } else {
                    item_el = item_el.text_color(c(disabled_fg));
                }

                item_el = item_el
                    .whitespace_nowrap()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .child(
                                div()
                                    .w(px(16.0))
                                    .flex_none()
                                    .text_size(px(11.0))
                                    .child(check_glyph),
                            )
                            .child(label),
                    )
                    .when(!shortcut.is_empty(), |d| {
                        d.child(
                            div()
                                .text_size(px(11.0))
                                .text_color(c(if is_selected && enabled {
                                    t.list_active_selection_foreground
                                } else {
                                    t.description_foreground
                                }))
                                .child(shortcut),
                        )
                    });

                panel = panel.child(item_el);
            }
        }
    }

    layer = layer.child(panel);

    // Floating `File > Open Recent ▸` submenu positioned directly to the right of `File` dropdown
    if menu == TopMenu::File && app.menubar.recent_submenu_open {
        let sub_left = (dropdown_left + 262.0)
            .min((app.workbench.layout.window_width - 320.0).max(8.0));
        let mut sub = div()
            .id("menubar-recent-submenu")
            .role(Role::Menu)
            .aria_label("Open Recent")
            .absolute()
            .top(px(recent_row_top_px))
            .left(px(sub_left))
            .min_w(px(280.0))
            .max_w(px(420.0))
            .py_1()
            .rounded(px(6.0))
            .bg(c(t.quick_input_background))
            .border_1()
            .border_color(c(t.border))
            .shadow(floating_shadow())
            .flex()
            .flex_col()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());

        if app.workbench.recent_folders.is_empty() && app.workbench.recent_files.is_empty() {
            sub = sub.child(
                div()
                    .px_3()
                    .py_1()
                    .text_size(px(12.0))
                    .text_color(c(disabled_fg))
                    .child("No recent files or folders"),
            );
        } else {
            let mut row_i = 0usize;
            for folder in &app.workbench.recent_folders {
                let p = folder.clone();
                let short = short_display_path(folder);
                sub = sub.child(
                    div()
                        .id(("recent-folder", row_i))
                        .role(Role::MenuItem)
                        .aria_label(SharedString::from(short.clone()))
                        .h(px(26.0))
                        .mx_1()
                        .px_2()
                        .rounded(px(4.0))
                        .overflow_hidden()
                        .flex()
                        .items_center()
                        .gap_2()
                        .text_size(px(12.0))
                        .text_color(c(t.quick_input_foreground))
                        .cursor_pointer()
                        .hover(|s| {
                            s.bg(c(t.list_active_selection_background))
                                .text_color(c(t.list_active_selection_foreground))
                        })
                        .on_click(cx.listener(move |this, _, window, cx| {
                            execute_menu_action(
                                this,
                                MenuAction::OpenRecentFolder(p.clone()),
                                window,
                                cx,
                            );
                        }))
                        .child(div().flex_none().text_size(px(10.0)).child("⊞"))
                        .child(div().flex_1().min_w_0().truncate().child(short)),
                );
                row_i += 1;
            }
            if !app.workbench.recent_folders.is_empty() && !app.workbench.recent_files.is_empty() {
                sub = sub.child(div().h(px(1.0)).my(px(4.0)).mx_2().bg(c(t.border)));
            }
            for file in &app.workbench.recent_files {
                let p = file.clone();
                let short = short_display_path(file);
                sub = sub.child(
                    div()
                        .id(("recent-file", row_i))
                        .role(Role::MenuItem)
                        .aria_label(SharedString::from(short.clone()))
                        .h(px(26.0))
                        .mx_1()
                        .px_2()
                        .rounded(px(4.0))
                        .overflow_hidden()
                        .flex()
                        .items_center()
                        .gap_2()
                        .text_size(px(12.0))
                        .text_color(c(t.quick_input_foreground))
                        .cursor_pointer()
                        .hover(|s| {
                            s.bg(c(t.list_active_selection_background))
                                .text_color(c(t.list_active_selection_foreground))
                        })
                        .on_click(cx.listener(move |this, _, window, cx| {
                            execute_menu_action(
                                this,
                                MenuAction::OpenRecentFile(p.clone()),
                                window,
                                cx,
                            );
                        }))
                        .child(div().flex_1().min_w_0().truncate().child(short)),
                );
                row_i += 1;
            }
        }

        layer = layer.child(sub);
    }

    Some(layer.into_any_element())
}

fn short_display_path(path: &std::path::Path) -> String {
    let s = path.display().to_string();
    if s.len() <= 54 {
        return s;
    }
    let tail = &s[s.len().saturating_sub(50)..];
    let safe_tail = tail
        .char_indices()
        .next()
        .map(|(i, _)| &tail[i..])
        .unwrap_or(tail);
    format!("…{safe_tail}")
}
