//! Responsive layout state machine with breakpoint hysteresis, overlay drawers,
//! snap-to-collapse sidebar, priority-ranked status bar overflow, and tab overflow.

use crate::theme::metrics;
use serde::{Deserialize, Serialize};

/// Responsive width tier with 40 px hysteresis deadbands so dragging across boundaries
/// never flickers docked vs overlay chrome.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Breakpoint {
    /// `< 720 px` (exits back to `Medium` only at `> 760 px`): Explorer & panel become
    /// keyboard-trapped overlay drawers with `Esc` and click-outside dismissal.
    Compact,
    /// `720..=1200 px`: docked Explorer sidebar + optional bottom panel.
    Medium,
    /// `> 1240 px` (exits back to `Medium` only at `< 1200 px`): docked Explorer +
    /// multi-pane splits + full status bar.
    Wide,
}

impl Breakpoint {
    /// Updates `self` for `window_width_px` using 40 px hysteresis deadbands.
    #[must_use]
    pub fn update(self, window_width_px: f32) -> Self {
        match self {
            Self::Compact => {
                if window_width_px > 1240.0 {
                    Self::Wide
                } else if window_width_px > 760.0 {
                    Self::Medium
                } else {
                    Self::Compact
                }
            }
            Self::Medium => {
                if window_width_px < 720.0 {
                    Self::Compact
                } else if window_width_px > 1240.0 {
                    Self::Wide
                } else {
                    Self::Medium
                }
            }
            Self::Wide => {
                if window_width_px < 720.0 {
                    Self::Compact
                } else if window_width_px < 1200.0 {
                    Self::Medium
                } else {
                    Self::Wide
                }
            }
        }
    }
}

/// Active sidebar section in the Activity Bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ActivityView {
    Explorer,
    Search,
    Problems,
}

/// Active tab inside the bottom Panel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum PanelTab {
    Problems,
    FindResults,
    Output,
    Terminal,
}

/// Modal / focus-trapped overlay drawer in `Compact` mode (or Command Palette).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum OverlayKind {
    None,
    ExplorerDrawer,
    PanelDrawer,
    CommandPalette,
    QuickOpen,
    GoToLine,
    TabOverflowMenu,
}

/// Keyboard focus region inside the workbench.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum FocusTarget {
    Editor,
    Sidebar,
    Panel,
    TerminalInput,
    FindInput,
    ReplaceInput,
    WorkspaceSearchInput,
    CommandPalette,
    QuickOpen,
    GoToLine,
}

/// Priority order for status bar items (lowest numeric rank = highest priority, kept longest).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum StatusItemPriority {
    FilenameDirty = 0,
    CursorPos = 1,
    TrustConflict = 2,
    LspStatus = 3,
    LineCount = 4,
    Editability = 5,
    EncodingEol = 6,
    FrameTelemetry = 7,
}

/// A single measurable item in the status bar.
#[derive(Debug, Clone, PartialEq)]
pub struct StatusItem {
    pub id: &'static str,
    pub label: String,
    pub priority: StatusItemPriority,
    pub estimated_width_px: f32,
    pub align_right: bool,
}

/// Result of computing which tabs fit directly in the tab bar vs the `▾ N` overflow menu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TabOverflowLayout {
    /// Indices of tabs rendered inline in the tab strip (always includes `active_index` if non-empty).
    pub visible_indices: Vec<usize>,
    /// Indices of tabs hidden into the `▾ N` overflow dropdown.
    pub overflow_indices: Vec<usize>,
}

/// Full responsive workbench layout state.
#[derive(Debug, Clone, PartialEq)]
pub struct WorkbenchLayout {
    pub window_width: f32,
    pub window_height: f32,
    pub breakpoint: Breakpoint,
    pub active_activity: ActivityView,
    pub sidebar_visible: bool,
    pub sidebar_width: f32,
    pub panel_visible: bool,
    pub panel_tab: PanelTab,
    /// Bottom panel height as a clamped ratio of window height (`0.15..=0.70`).
    pub panel_height_ratio: f32,
    /// Editor split ratio (`0.15..=0.85`) when two editor panes are open.
    pub split_ratio: f32,
    pub overlay: OverlayKind,
    pub focus: FocusTarget,
    pub show_breadcrumbs: bool,
    pub editor_font_size: f32,
    pub show_frame_telemetry: bool,
}

impl Default for WorkbenchLayout {
    fn default() -> Self {
        Self::new(1280.0, 800.0)
    }
}

impl WorkbenchLayout {
    #[must_use]
    pub fn new(window_width: f32, window_height: f32) -> Self {
        let initial_bp = if window_width < 720.0 {
            Breakpoint::Compact
        } else if window_width > 1240.0 {
            Breakpoint::Wide
        } else {
            Breakpoint::Medium
        };
        Self {
            window_width,
            window_height,
            breakpoint: initial_bp,
            active_activity: ActivityView::Explorer,
            sidebar_visible: initial_bp != Breakpoint::Compact,
            sidebar_width: metrics::SIDEBAR_DEFAULT_WIDTH,
            panel_visible: false,
            panel_tab: PanelTab::Problems,
            panel_height_ratio: metrics::PANEL_DEFAULT_RATIO,
            split_ratio: 0.5,
            overlay: OverlayKind::None,
            focus: FocusTarget::Editor,
            show_breadcrumbs: true,
            editor_font_size: metrics::DEFAULT_EDITOR_FONT_SIZE,
            show_frame_telemetry: false,
        }
    }

    /// Updates viewport dimensions and transitions breakpoint cleanly with 40 px hysteresis.
    pub fn resize(&mut self, width: f32, height: f32) {
        self.window_width = width.max(200.0);
        self.window_height = height.max(200.0);
        let prev = self.breakpoint;
        self.breakpoint = prev.update(self.window_width);
        // Leaving Compact closes any Compact overlay drawers cleanly
        if prev == Breakpoint::Compact
            && self.breakpoint != Breakpoint::Compact
            && matches!(
                self.overlay,
                OverlayKind::ExplorerDrawer | OverlayKind::PanelDrawer
            )
        {
            self.overlay = OverlayKind::None;
            self.focus = FocusTarget::Editor;
        }
    }

    /// Returns `true` if the Explorer sidebar is rendered docked beside the editor.
    #[must_use]
    pub fn is_sidebar_docked(&self) -> bool {
        self.breakpoint != Breakpoint::Compact && self.sidebar_visible
    }

    /// Returns `true` if the Explorer sidebar is currently open as a Compact overlay drawer.
    #[must_use]
    pub fn is_sidebar_overlay(&self) -> bool {
        self.breakpoint == Breakpoint::Compact && self.overlay == OverlayKind::ExplorerDrawer
    }

    /// Returns `true` if the bottom Panel is rendered docked below the editor.
    #[must_use]
    pub fn is_panel_docked(&self) -> bool {
        self.breakpoint != Breakpoint::Compact && self.panel_visible
    }

    /// Toggles the sidebar (docked in Medium/Wide, focus-trapped overlay drawer in Compact).
    pub fn toggle_sidebar(&mut self) {
        if self.breakpoint == Breakpoint::Compact {
            if self.overlay == OverlayKind::ExplorerDrawer {
                self.dismiss_overlay();
            } else {
                self.overlay = OverlayKind::ExplorerDrawer;
                self.focus = FocusTarget::Sidebar;
            }
        } else {
            self.sidebar_visible = !self.sidebar_visible;
            if self.sidebar_visible {
                self.focus = FocusTarget::Sidebar;
            } else if self.focus == FocusTarget::Sidebar {
                self.focus = FocusTarget::Editor;
            }
        }
    }

    /// Clicks an Activity Bar item (VS Code rule: clicking the already-active item toggles
    /// sidebar visibility; clicking another switches view and ensures sidebar is open).
    pub fn select_activity(&mut self, view: ActivityView) {
        let already_open = self.is_sidebar_docked() || self.is_sidebar_overlay();
        if self.active_activity == view && already_open {
            self.toggle_sidebar();
            return;
        }
        self.active_activity = view;
        if self.breakpoint == Breakpoint::Compact {
            self.overlay = OverlayKind::ExplorerDrawer;
            self.focus = FocusTarget::Sidebar;
        } else {
            self.sidebar_visible = true;
            self.focus = FocusTarget::Sidebar;
        }
    }

    /// Toggles the bottom Panel (docked in Medium/Wide, overlay drawer in Compact).
    pub fn toggle_panel(&mut self) {
        if self.breakpoint == Breakpoint::Compact {
            if self.overlay == OverlayKind::PanelDrawer {
                self.dismiss_overlay();
            } else {
                self.overlay = OverlayKind::PanelDrawer;
                self.focus = FocusTarget::Panel;
            }
        } else {
            self.panel_visible = !self.panel_visible;
            if !self.panel_visible && self.focus == FocusTarget::Panel {
                self.focus = FocusTarget::Editor;
            }
        }
    }

    /// Dismisses any active overlay drawer / palette (`Esc` or click-outside) and restores
    /// keyboard focus cleanly to the Editor.
    pub fn dismiss_overlay(&mut self) -> bool {
        if self.overlay == OverlayKind::None {
            return false;
        }
        self.overlay = OverlayKind::None;
        self.focus = FocusTarget::Editor;
        true
    }

    /// Resizes sidebar via drag sash; snaps closed if dragged below `SIDEBAR_MIN_WIDTH` (170 px)
    /// per VS Code's `SidebarPart.snap`.
    pub fn drag_sidebar_width(&mut self, proposed_px: f32) {
        if proposed_px < metrics::SIDEBAR_MIN_WIDTH * 0.75 {
            self.sidebar_visible = false;
            if self.focus == FocusTarget::Sidebar {
                self.focus = FocusTarget::Editor;
            }
        } else {
            let max_w = (self.window_width * 0.5).max(metrics::SIDEBAR_MIN_WIDTH);
            self.sidebar_visible = true;
            self.sidebar_width = proposed_px.clamp(metrics::SIDEBAR_MIN_WIDTH, max_w);
        }
    }

    /// Resizes the bottom panel proportionally, clamped to `[0.15, 0.70]`.
    pub fn set_panel_height_px(&mut self, height_px: f32) {
        if height_px < metrics::PANEL_MIN_HEIGHT * 0.75 {
            self.panel_visible = false;
            return;
        }
        let ratio = (height_px / self.window_height.max(1.0)).clamp(0.15, 0.70);
        self.panel_visible = true;
        self.panel_height_ratio = ratio;
    }

    /// Computed docked bottom panel height in logical pixels.
    #[must_use]
    pub fn panel_height_px(&self) -> f32 {
        (self.window_height * self.panel_height_ratio)
            .max(metrics::PANEL_MIN_HEIGHT)
            .min(self.window_height * 0.70)
    }

    /// Clamps proportional split ratio to `[0.15, 0.85]`.
    pub fn set_split_ratio(&mut self, ratio: f32) {
        self.split_ratio = ratio.clamp(0.15, 0.85);
    }

    /// Adjusts editor zoom (`±10%` step like VS Code `EditorZoom`, clamped `8..=48 px`).
    pub fn zoom_in(&mut self) {
        self.editor_font_size =
            (self.editor_font_size * 1.1).min(metrics::MAX_EDITOR_FONT_SIZE);
    }

    pub fn zoom_out(&mut self) {
        self.editor_font_size =
            (self.editor_font_size / 1.1).max(metrics::MIN_EDITOR_FONT_SIZE);
    }

    pub fn zoom_reset(&mut self) {
        self.editor_font_size = metrics::DEFAULT_EDITOR_FONT_SIZE;
    }

    /// Computed integer line height (`round(font_size * 1.35)`, min `8 px`).
    #[must_use]
    pub fn line_height_px(&self) -> f32 {
        (self.editor_font_size * metrics::GOLDEN_LINE_HEIGHT_RATIO)
            .round()
            .max(8.0)
    }

    /// Priority-ranked status bar filtering: drops lowest-priority items first so the bar
    /// never clips high-priority info (dirty/filename, Ln/Col, trust/conflict) at any width.
    #[must_use]
    pub fn filter_status_items(&self, items: &[StatusItem]) -> Vec<StatusItem> {
        let budget = (self.window_width - 16.0).max(80.0);
        let mut ranked: Vec<(usize, &StatusItem)> = items.iter().enumerate().collect();
        ranked.sort_by_key(|(_, item)| item.priority);

        let mut used = 0.0f32;
        let mut keep = vec![false; items.len()];
        for (idx, item) in ranked {
            if used + item.estimated_width_px <= budget || item.priority == StatusItemPriority::FilenameDirty {
                keep[idx] = true;
                used += item.estimated_width_px;
            }
        }
        items
            .iter()
            .enumerate()
            .filter(|&(i, _)| keep[i])
            .map(|(_, item)| item.clone())
            .collect()
    }

    /// Computes inline visible tabs vs `▾ N` overflow dropdown tabs for `available_width_px`.
    ///
    /// Guarantees `active_index` is ALWAYS visible inline whenever `tab_widths` is non-empty.
    #[must_use]
    pub fn compute_tab_overflow(
        &self,
        tab_widths: &[f32],
        active_index: usize,
        available_width_px: f32,
    ) -> TabOverflowLayout {
        if tab_widths.is_empty() {
            return TabOverflowLayout {
                visible_indices: Vec::new(),
                overflow_indices: Vec::new(),
            };
        }
        let total: f32 = tab_widths.iter().sum();
        if total <= available_width_px {
            return TabOverflowLayout {
                visible_indices: (0..tab_widths.len()).collect(),
                overflow_indices: Vec::new(),
            };
        }
        // Reserve 44 px for the `▾ N` overflow dropdown button
        let budget = (available_width_px - 44.0).max(metrics::TAB_MIN_WIDTH);
        let active = active_index.min(tab_widths.len() - 1);
        let mut visible = vec![false; tab_widths.len()];
        visible[active] = true;
        let mut used = tab_widths[active];

        // Fill greedily from left-to-right (preserving tab order) around the active tab
        for (i, &w) in tab_widths.iter().enumerate() {
            if i == active {
                continue;
            }
            if used + w <= budget {
                visible[i] = true;
                used += w;
            }
        }

        let mut visible_indices = Vec::new();
        let mut overflow_indices = Vec::new();
        for (i, is_vis) in visible.into_iter().enumerate() {
            if is_vis {
                visible_indices.push(i);
            } else {
                overflow_indices.push(i);
            }
        }
        TabOverflowLayout {
            visible_indices,
            overflow_indices,
        }
    }
}
