//! VS Code Modern geometry constants and semantic color tokens (`Dark Modern` & `Light Modern`).
//!
//! Field names map 1:1 to VS Code theme JSON keys so `v0.6.0+` `.vsix` color themes can
//! populate [`DreamTheme`] directly without remapping.

use serde::{Deserialize, Serialize};

/// Exact VS Code workbench chrome dimensions (in logical pixels).
pub mod metrics {
    pub const TITLEBAR_HEIGHT: f32 = 35.0;
    pub const TITLEBAR_COMPACT_HEIGHT: f32 = 30.0;
    pub const ACTIVITYBAR_WIDTH: f32 = 48.0;
    pub const ACTIVITYBAR_COMPACT_WIDTH: f32 = 36.0;
    pub const ACTIVITYBAR_ITEM_SIZE: f32 = 48.0;
    pub const ACTIVITYBAR_ICON_SIZE: f32 = 24.0;
    pub const ACTIVITYBAR_ACTIVE_BORDER: f32 = 2.0;

    pub const SIDEBAR_MIN_WIDTH: f32 = 170.0;
    pub const SIDEBAR_DEFAULT_WIDTH: f32 = 250.0;
    pub const SIDEBAR_HEADER_HEIGHT: f32 = 35.0;
    pub const TREE_ROW_HEIGHT: f32 = 22.0;
    pub const TREE_INDENT_PX: f32 = 16.0;

    pub const TABS_HEIGHT: f32 = 35.0;
    pub const TAB_MIN_WIDTH: f32 = 120.0;
    pub const TAB_MAX_WIDTH: f32 = 240.0;
    pub const TAB_ACTIVE_TOP_BORDER: f32 = 2.0;
    pub const BREADCRUMBS_HEIGHT: f32 = 22.0;

    pub const PANEL_MIN_HEIGHT: f32 = 77.0;
    pub const PANEL_DEFAULT_RATIO: f32 = 0.30;
    pub const STATUSBAR_HEIGHT: f32 = 22.0;
    pub const STATUSBAR_FONT_SIZE: f32 = 12.0;

    pub const DEFAULT_EDITOR_FONT_SIZE: f32 = 14.0;
    pub const MIN_EDITOR_FONT_SIZE: f32 = 8.0;
    pub const MAX_EDITOR_FONT_SIZE: f32 = 48.0;
    pub const GOLDEN_LINE_HEIGHT_RATIO: f32 = 1.35;
    pub const CARET_WIDTH: f32 = 2.0;
    pub const HAIRLINE_BORDER: f32 = 1.0;

    /// Hard per-line byte window cap for shaping/highlighting minified files (120 Hz safety).
    pub const MAX_SHAPE_LINE_BYTES: usize = 8 * 1024;
    /// Default byte budget for the content-hashed line-shaping LRU cache (16 MiB).
    pub const DEFAULT_SHAPE_CACHE_MAX_BYTES: usize = 16 * 1024 * 1024;
    /// Hard upper ceiling for the line-shaping LRU cache (32 MiB).
    pub const MAX_SHAPE_CACHE_BYTES: usize = 32 * 1024 * 1024;
    /// 120 Hz frame budget in microseconds (8.333 ms).
    pub const TARGET_FRAME_BUDGET_US: u64 = 8_333;
}

/// Packed `0xRRGGBBAA` sRGB color value (GUI-framework-independent).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct RgbaColor(pub u32);

impl RgbaColor {
    /// Creates an opaque color from `0xRRGGBB`.
    #[must_use]
    pub const fn rgb(hex: u32) -> Self {
        Self((hex << 8) | 0xFF)
    }

    /// Creates a color from `0xRRGGBBAA`.
    #[must_use]
    pub const fn rgba(hex: u32) -> Self {
        Self(hex)
    }

    /// Returns `(r, g, b, a)` normalized in `0.0..=1.0`.
    #[must_use]
    pub fn to_f32_rgba(self) -> [f32; 4] {
        let r = ((self.0 >> 24) & 0xFF) as f32 / 255.0;
        let g = ((self.0 >> 16) & 0xFF) as f32 / 255.0;
        let b = ((self.0 >> 8) & 0xFF) as f32 / 255.0;
        let a = (self.0 & 0xFF) as f32 / 255.0;
        [r, g, b, a]
    }
}

/// Built-in theme variant.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ThemeKind {
    DarkModern,
    LightModern,
}

/// Semantic workbench color palette following VS Code's 2-surface Modern design system.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct DreamTheme {
    pub kind: ThemeKind,
    // Core chrome vs editor surfaces
    pub editor_background: RgbaColor,
    pub editor_foreground: RgbaColor,
    pub editor_line_highlight: RgbaColor,
    pub editor_selection_background: RgbaColor,
    pub editor_find_match_background: RgbaColor,
    pub editor_line_number_foreground: RgbaColor,
    pub editor_line_number_active_foreground: RgbaColor,
    pub editor_caret_foreground: RgbaColor,

    // Chrome surfaces
    pub title_bar_background: RgbaColor,
    pub title_bar_foreground: RgbaColor,
    pub activity_bar_background: RgbaColor,
    pub activity_bar_foreground: RgbaColor,
    pub activity_bar_inactive_foreground: RgbaColor,
    pub activity_bar_active_border: RgbaColor,
    pub side_bar_background: RgbaColor,
    pub side_bar_foreground: RgbaColor,
    pub side_bar_title_foreground: RgbaColor,
    pub panel_background: RgbaColor,
    pub panel_title_active_foreground: RgbaColor,
    pub panel_title_inactive_foreground: RgbaColor,
    pub panel_title_active_border: RgbaColor,
    pub status_bar_background: RgbaColor,
    pub status_bar_foreground: RgbaColor,

    // Tabs
    pub tabs_background: RgbaColor,
    pub tab_active_background: RgbaColor,
    pub tab_active_foreground: RgbaColor,
    pub tab_active_border_top: RgbaColor,
    pub tab_inactive_background: RgbaColor,
    pub tab_inactive_foreground: RgbaColor,
    pub tab_hover_background: RgbaColor,

    // Elevated controls & inputs
    pub quick_input_background: RgbaColor,
    pub quick_input_foreground: RgbaColor,
    pub input_background: RgbaColor,
    pub input_border: RgbaColor,
    pub input_placeholder_foreground: RgbaColor,
    pub list_hover_background: RgbaColor,
    pub list_active_selection_background: RgbaColor,
    pub list_active_selection_foreground: RgbaColor,

    // Borders & semantic accents
    pub border: RgbaColor,
    pub focus_border: RgbaColor,
    pub button_background: RgbaColor,
    pub button_hover_background: RgbaColor,
    pub button_foreground: RgbaColor,
    pub error_foreground: RgbaColor,
    pub warning_foreground: RgbaColor,
    pub added_foreground: RgbaColor,
    pub description_foreground: RgbaColor,
    pub overlay_scrim: RgbaColor,

    // Syntax highlighting token colors (VS Code Dark+ / Light+ semantic palette)
    pub syntax_keyword: RgbaColor,
    pub syntax_control: RgbaColor,
    pub syntax_type: RgbaColor,
    pub syntax_string: RgbaColor,
    pub syntax_comment: RgbaColor,
    pub syntax_number: RgbaColor,
    pub syntax_function: RgbaColor,
    pub syntax_macro: RgbaColor,
    pub syntax_attribute: RgbaColor,
}

impl DreamTheme {
    /// Exact VS Code Dark Modern palette (`#181818` chrome / `#1F1F1F` editor / `#0078D4` accent).
    #[must_use]
    pub const fn dark_modern() -> Self {
        Self {
            kind: ThemeKind::DarkModern,
            editor_background: RgbaColor::rgb(0x1F1F1F),
            editor_foreground: RgbaColor::rgb(0xCCCCCC),
            editor_line_highlight: RgbaColor::rgba(0xFFFFFF14),
            editor_selection_background: RgbaColor::rgba(0x264F78AA),
            editor_find_match_background: RgbaColor::rgba(0x9E6A03AA),
            editor_line_number_foreground: RgbaColor::rgb(0x6E7681),
            editor_line_number_active_foreground: RgbaColor::rgb(0xCCCCCC),
            editor_caret_foreground: RgbaColor::rgb(0xAEAFAD),

            title_bar_background: RgbaColor::rgb(0x181818),
            title_bar_foreground: RgbaColor::rgb(0xCCCCCC),
            activity_bar_background: RgbaColor::rgb(0x181818),
            activity_bar_foreground: RgbaColor::rgb(0xD7D7D7),
            activity_bar_inactive_foreground: RgbaColor::rgb(0x868686),
            activity_bar_active_border: RgbaColor::rgb(0x0078D4),
            side_bar_background: RgbaColor::rgb(0x181818),
            side_bar_foreground: RgbaColor::rgb(0xCCCCCC),
            side_bar_title_foreground: RgbaColor::rgb(0xCCCCCC),
            panel_background: RgbaColor::rgb(0x181818),
            panel_title_active_foreground: RgbaColor::rgb(0xCCCCCC),
            panel_title_inactive_foreground: RgbaColor::rgb(0x9D9D9D),
            panel_title_active_border: RgbaColor::rgb(0x0078D4),
            status_bar_background: RgbaColor::rgb(0x181818),
            status_bar_foreground: RgbaColor::rgb(0xCCCCCC),

            tabs_background: RgbaColor::rgb(0x181818),
            tab_active_background: RgbaColor::rgb(0x1F1F1F),
            tab_active_foreground: RgbaColor::rgb(0xFFFFFF),
            tab_active_border_top: RgbaColor::rgb(0x0078D4),
            tab_inactive_background: RgbaColor::rgb(0x181818),
            tab_inactive_foreground: RgbaColor::rgb(0x9D9D9D),
            tab_hover_background: RgbaColor::rgb(0x1F1F1F),

            quick_input_background: RgbaColor::rgb(0x222222),
            quick_input_foreground: RgbaColor::rgb(0xCCCCCC),
            input_background: RgbaColor::rgb(0x313131),
            input_border: RgbaColor::rgb(0x3C3C3C),
            input_placeholder_foreground: RgbaColor::rgb(0x989898),
            list_hover_background: RgbaColor::rgb(0x2A2D2E),
            list_active_selection_background: RgbaColor::rgb(0x04395E),
            list_active_selection_foreground: RgbaColor::rgb(0xFFFFFF),

            border: RgbaColor::rgb(0x2B2B2B),
            focus_border: RgbaColor::rgb(0x0078D4),
            button_background: RgbaColor::rgb(0x0078D4),
            button_hover_background: RgbaColor::rgb(0x026EC1),
            button_foreground: RgbaColor::rgb(0xFFFFFF),
            error_foreground: RgbaColor::rgb(0xF85149),
            warning_foreground: RgbaColor::rgb(0xCCA700),
            added_foreground: RgbaColor::rgb(0x2EA043),
            description_foreground: RgbaColor::rgb(0x9D9D9D),
            overlay_scrim: RgbaColor::rgba(0x00000066),

            syntax_keyword: RgbaColor::rgb(0x569CD6),
            syntax_control: RgbaColor::rgb(0xC586C0),
            syntax_type: RgbaColor::rgb(0x4EC9B0),
            syntax_string: RgbaColor::rgb(0xCE9178),
            syntax_comment: RgbaColor::rgb(0x6A9955),
            syntax_number: RgbaColor::rgb(0xB5CEA8),
            syntax_function: RgbaColor::rgb(0xDCDCAA),
            syntax_macro: RgbaColor::rgb(0xC586C0),
            syntax_attribute: RgbaColor::rgb(0x9CDCFE),
        }
    }

    /// Exact VS Code Light Modern palette (`#F8F8F8` chrome / `#FFFFFF` editor / `#005FB8` accent).
    #[must_use]
    pub const fn light_modern() -> Self {
        Self {
            kind: ThemeKind::LightModern,
            editor_background: RgbaColor::rgb(0xFFFFFF),
            editor_foreground: RgbaColor::rgb(0x3B3B3B),
            editor_line_highlight: RgbaColor::rgba(0x0000000C),
            editor_selection_background: RgbaColor::rgba(0xADD6FF99),
            editor_find_match_background: RgbaColor::rgba(0xBB800966),
            editor_line_number_foreground: RgbaColor::rgb(0x6E7681),
            editor_line_number_active_foreground: RgbaColor::rgb(0x171184),
            editor_caret_foreground: RgbaColor::rgb(0x000000),

            title_bar_background: RgbaColor::rgb(0xF8F8F8),
            title_bar_foreground: RgbaColor::rgb(0x1E1E1E),
            activity_bar_background: RgbaColor::rgb(0xF8F8F8),
            activity_bar_foreground: RgbaColor::rgb(0x1F1F1F),
            activity_bar_inactive_foreground: RgbaColor::rgb(0x616161),
            activity_bar_active_border: RgbaColor::rgb(0x005FB8),
            side_bar_background: RgbaColor::rgb(0xF8F8F8),
            side_bar_foreground: RgbaColor::rgb(0x3B3B3B),
            side_bar_title_foreground: RgbaColor::rgb(0x3B3B3B),
            panel_background: RgbaColor::rgb(0xF8F8F8),
            panel_title_active_foreground: RgbaColor::rgb(0x3B3B3B),
            panel_title_inactive_foreground: RgbaColor::rgb(0x616161),
            panel_title_active_border: RgbaColor::rgb(0x005FB8),
            status_bar_background: RgbaColor::rgb(0xF8F8F8),
            status_bar_foreground: RgbaColor::rgb(0x3B3B3B),

            tabs_background: RgbaColor::rgb(0xF8F8F8),
            tab_active_background: RgbaColor::rgb(0xFFFFFF),
            tab_active_foreground: RgbaColor::rgb(0x3B3B3B),
            tab_active_border_top: RgbaColor::rgb(0x005FB8),
            tab_inactive_background: RgbaColor::rgb(0xF8F8F8),
            tab_inactive_foreground: RgbaColor::rgb(0x616161),
            tab_hover_background: RgbaColor::rgb(0xFFFFFF),

            quick_input_background: RgbaColor::rgb(0xF8F8F8),
            quick_input_foreground: RgbaColor::rgb(0x3B3B3B),
            input_background: RgbaColor::rgb(0xFFFFFF),
            input_border: RgbaColor::rgb(0xCECECE),
            input_placeholder_foreground: RgbaColor::rgb(0x767676),
            list_hover_background: RgbaColor::rgb(0xF2F2F2),
            list_active_selection_background: RgbaColor::rgb(0xE8E8E8),
            list_active_selection_foreground: RgbaColor::rgb(0x000000),

            border: RgbaColor::rgb(0xE5E5E5),
            focus_border: RgbaColor::rgb(0x005FB8),
            button_background: RgbaColor::rgb(0x005FB8),
            button_hover_background: RgbaColor::rgb(0x0258A8),
            button_foreground: RgbaColor::rgb(0xFFFFFF),
            error_foreground: RgbaColor::rgb(0xF85149),
            warning_foreground: RgbaColor::rgb(0x9A6700),
            added_foreground: RgbaColor::rgb(0x2EA043),
            description_foreground: RgbaColor::rgb(0x616161),
            overlay_scrim: RgbaColor::rgba(0x00000033),

            syntax_keyword: RgbaColor::rgb(0x0000FF),
            syntax_control: RgbaColor::rgb(0xAF00DB),
            syntax_type: RgbaColor::rgb(0x267F99),
            syntax_string: RgbaColor::rgb(0xA31515),
            syntax_comment: RgbaColor::rgb(0x008000),
            syntax_number: RgbaColor::rgb(0x098658),
            syntax_function: RgbaColor::rgb(0x795E26),
            syntax_macro: RgbaColor::rgb(0xAF00DB),
            syntax_attribute: RgbaColor::rgb(0x001080),
        }
    }

    #[must_use]
    pub const fn for_kind(kind: ThemeKind) -> Self {
        match kind {
            ThemeKind::DarkModern => Self::dark_modern(),
            ThemeKind::LightModern => Self::light_modern(),
        }
    }
}

impl Default for DreamTheme {
    fn default() -> Self {
        Self::dark_modern()
    }
}
