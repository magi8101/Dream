//! Crisp, resolution-independent vector SVG icons styled after VS Code Codicons.
//!
//! GPUI rasterizes raw SVG bytes via `resvg`/`usvg` at exact device-pixel density into a
//! monochrome GPU alpha-mask atlas and tints them via `.text_color(...)`. Every icon below
//! uses pure `#000` geometry on a pixel-aligned 24×24 (or 16×16) viewBox so strokes stay
//! razor-sharp at 1× and HiDPI scales in both Dark Modern and Light Modern themes.

use crate::theme_bridge::c;
use dream_workbench::theme::RgbaColor;
use gpui::{InteractiveElement, SharedString, Svg, Styled, px, svg};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Icon {
    /// Two overlapping document pages (VS Code Explorer / `files`).
    Explorer,
    /// Magnifying glass (VS Code Search / `search`).
    Search,
    /// Rounded warning triangle with exclamation (VS Code Problems / `warning`).
    Problems,
    /// Rounded terminal window with `>_` prompt (VS Code Terminal / `terminal`).
    Terminal,
    /// Activity waveform pulse (120 Hz Telemetry / `pulse`).
    Telemetry,
    /// 8-tooth precision gear cog (VS Code Manage / `settings-gear`).
    Settings,
    /// Titlebar sidebar toggle — outline (sidebar hidden).
    SidebarLeftOff,
    /// Titlebar sidebar toggle — filled left pane (sidebar visible).
    SidebarLeftOn,
    /// Titlebar bottom panel toggle — outline (panel hidden).
    PanelBottomOff,
    /// Titlebar bottom panel toggle — filled bottom pane (panel visible).
    PanelBottomOn,
    /// Crisp sun icon (switch to Light Modern).
    Sun,
    /// Crisp crescent moon icon (switch to Dark Modern).
    Moon,
    /// Explorer collapsed folder chevron.
    ChevronRight,
    /// Explorer expanded folder chevron.
    ChevronDown,
    /// Explorer folder closed.
    Folder,
    /// Explorer folder open.
    FolderOpen,
    /// Explorer generic file.
    File,
    /// Crisp plus (`+`) icon for New Terminal / New File.
    Plus,
    /// VS Code `split-horizontal` icon for Split Editor & Split Terminal.
    SplitHorizontal,
    /// VS Code `trash` icon for Kill Terminal.
    Trash,
    /// Clear output lines icon.
    ClearAll,
    /// Copy to clipboard icon.
    Copy,
    /// Maximize panel chevron up.
    ChevronUp,
    /// Crisp close (`×`) icon (VS Code Codicon `close`).
    Close,
    /// Unsaved dirty dot (VS Code Codicon `circle-filled`).
    DirtyDot,
    /// Explorer new file icon.
    NewFile,
    /// Explorer new folder icon.
    NewFolder,
    /// Explorer refresh circular arrow icon.
    Refresh,
    /// Explorer collapse all folders icon (VS Code `collapse-all`).
    CollapseAll,
    /// Code source file icon (`<>`).
    FileCode,
    /// Structured data file icon (`{}` — JSON/TOML/YAML).
    FileJson,
    /// Markdown document file icon.
    FileMarkdown,
    /// Binary / hex file icon.
    FileBinary,
    /// Down arrow (Find next).
    ArrowDown,
}

impl Icon {
    pub const fn bytes(self) -> &'static [u8] {
        match self {
            // VS Code Codicon `files` silhouette (front sheet + peeking back sheet)
            Self::Explorer => br##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="#000" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"><path d="M16 4.5H9.5A1.5 1.5 0 0 0 8 6v12a1.5 1.5 0 0 0 1.5 1.5h9A1.5 1.5 0 0 0 20 18V8.5L16 4.5Z"/><path d="M15.5 4.5V9H20"/><path d="M8 7.5H5.5A1.5 1.5 0 0 0 4 9v10.5A1.5 1.5 0 0 0 5.5 21h9a1.5 1.5 0 0 0 1.5-1.5"/></svg>"##,

            // VS Code Codicon `search` magnifying glass
            Self::Search => br##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="#000" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round"><circle cx="10.5" cy="10.5" r="6.25"/><path d="m15.2 15.2 4.8 4.8"/></svg>"##,

            // VS Code Codicon `warning` triangle
            Self::Problems => br##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="#000" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"><path d="M10.7 4.4a1.5 1.5 0 0 1 2.6 0l7.5 13.1A1.5 1.5 0 0 1 19.5 19.8h-15a1.5 1.5 0 0 1-1.3-2.3l7.5-13.1Z"/><path d="M12 9.5v4.3"/><circle cx="12" cy="16.6" r="0.85" fill="#000" stroke="none"/></svg>"##,

            // VS Code Codicon `terminal` box + `>_` prompt
            Self::Terminal => br##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="#000" stroke-width="1.55" stroke-linecap="round" stroke-linejoin="round"><rect x="3" y="4.5" width="18" height="15" rx="2"/><path d="m7.25 9.5 3 2.5-3 2.5"/><path d="M12.5 14.5h4.25"/></svg>"##,

            // Crisp pulse waveform (120 Hz telemetry)
            Self::Telemetry => br##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="#000" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round"><path d="M3 12h3.5l2.3-6.2 3.4 12.4 2.5-6.2H21"/></svg>"##,

            // VS Code Codicon `settings-gear` precision cog
            Self::Settings => br##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="#000" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"><circle cx="12" cy="12" r="3.1"/><path d="M19.4 15a1.65 1.65 0 0 0 .33 1.82l.06.06a1.9 1.9 0 1 1-2.69 2.69l-.06-.06a1.65 1.65 0 0 0-1.82-.33 1.65 1.65 0 0 0-1 1.51V21a1.9 1.9 0 1 1-3.8 0v-.09a1.65 1.65 0 0 0-1-1.51 1.65 1.65 0 0 0-1.82.33l-.06.06a1.9 1.9 0 1 1-2.69-2.69l.06-.06a1.65 1.65 0 0 0 .33-1.82 1.65 1.65 0 0 0-1.51-1H3a1.9 1.9 0 1 1 0-3.8h.09a1.65 1.65 0 0 0 1.51-1 1.65 1.65 0 0 0-.33-1.82l-.06-.06a1.9 1.9 0 1 1 2.69-2.69l.06.06a1.65 1.65 0 0 0 1.82.33h.08a1.65 1.65 0 0 0 1-1.51V3a1.9 1.9 0 1 1 3.8 0v.09a1.65 1.65 0 0 0 1 1.51 1.65 1.65 0 0 0 1.82-.33l.06-.06a1.9 1.9 0 1 1 2.69 2.69l-.06.06a1.65 1.65 0 0 0-.33 1.82v.08a1.65 1.65 0 0 0 1.51 1H21a1.9 1.9 0 1 1 0 3.8h-.09a1.65 1.65 0 0 0-1.51 1Z"/></svg>"##,

            // VS Code `layout-sidebar-left-off`
            Self::SidebarLeftOff => br##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="#000" stroke-width="1.25" stroke-linejoin="round"><rect x="1.75" y="2.25" width="12.5" height="11.5" rx="1.25"/><path d="M5.75 2.5v11"/></svg>"##,

            // VS Code `layout-sidebar-left` (filled left pane)
            Self::SidebarLeftOn => br##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="#000" stroke-width="1.25" stroke-linejoin="round"><rect x="1.75" y="2.25" width="12.5" height="11.5" rx="1.25"/><rect x="2" y="2.5" width="3.75" height="11" fill="#000" stroke="none"/></svg>"##,

            // VS Code `layout-panel-off`
            Self::PanelBottomOff => br##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="#000" stroke-width="1.25" stroke-linejoin="round"><rect x="1.75" y="2.25" width="12.5" height="11.5" rx="1.25"/><path d="M2 10.25h12"/></svg>"##,

            // VS Code `layout-panel` (filled bottom pane)
            Self::PanelBottomOn => br##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="#000" stroke-width="1.25" stroke-linejoin="round"><rect x="1.75" y="2.25" width="12.5" height="11.5" rx="1.25"/><rect x="2" y="10.25" width="12" height="3.25" fill="#000" stroke="none"/></svg>"##,

            // Crisp Sun
            Self::Sun => br##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="#000" stroke-width="1.3" stroke-linecap="round"><circle cx="8" cy="8" r="2.8"/><path d="M8 1.8v1.4M8 12.8v1.4M1.8 8h1.4M12.8 8h1.4M3.6 3.6l1 1M11.4 11.4l1 1M12.4 3.6l-1 1M4.6 11.4l-1 1"/></svg>"##,

            // Crisp Crescent Moon
            Self::Moon => br##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="#000" stroke-width="1.3" stroke-linecap="round" stroke-linejoin="round"><path d="M13.2 9.8A5.4 5.4 0 0 1 6.2 2.8a5.6 5.6 0 1 0 7 7Z"/></svg>"##,

            // Crisp Chevron Right
            Self::ChevronRight => br##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="#000" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"><path d="m6 4 4 4-4 4"/></svg>"##,

            // Crisp Chevron Down
            Self::ChevronDown => br##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="#000" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"><path d="m4 6 4 4 4-4"/></svg>"##,

            // Explorer Folder Closed
            Self::Folder => br##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="#000" stroke-width="1.25" stroke-linecap="round" stroke-linejoin="round"><path d="M2 4.25A1.25 1.25 0 0 1 3.25 3h3l1.4 1.5h5.1A1.25 1.25 0 0 1 14 5.75v6A1.25 1.25 0 0 1 12.75 13h-9.5A1.25 1.25 0 0 1 2 11.75v-7.5Z"/></svg>"##,

            // Explorer Folder Open
            Self::FolderOpen => br##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="#000" stroke-width="1.25" stroke-linecap="round" stroke-linejoin="round"><path d="M2 12V4.25A1.25 1.25 0 0 1 3.25 3h3l1.4 1.5h4.85a1 1 0 0 1 1 1V6.5"/><path d="M2 12l1.6-5.25h10.8L12.8 12.2A1 1 0 0 1 11.85 13H2.8A.8.8 0 0 1 2 12Z"/></svg>"##,

            // Explorer File
            Self::File => br##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="#000" stroke-width="1.25" stroke-linecap="round" stroke-linejoin="round"><path d="M9.5 2.25H4.25A1.25 1.25 0 0 0 3 3.5v9a1.25 1.25 0 0 0 1.25 1.25h7.5A1.25 1.25 0 0 0 13 12.5V5.75L9.5 2.25Z"/><path d="M9.25 2.25V6H13"/></svg>"##,

            // Plus (`+`)
            Self::Plus => br##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="#000" stroke-width="1.5" stroke-linecap="round"><path d="M8 3v10M3 8h10"/></svg>"##,

            // VS Code `split-horizontal` (two side-by-side panes)
            Self::SplitHorizontal => br##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="#000" stroke-width="1.25" stroke-linejoin="round"><rect x="1.75" y="2.25" width="12.5" height="11.5" rx="1.25"/><path d="M8 2.5v11"/></svg>"##,

            // VS Code `trash` bin
            Self::Trash => br##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="#000" stroke-width="1.25" stroke-linecap="round" stroke-linejoin="round"><path d="M2.75 4.25h10.5M6 4.25V3a1 1 0 0 1 1-1h2a1 1 0 0 1 1 1v1.25M4.25 4.25l.6 8.5a1.25 1.25 0 0 0 1.25 1.15h3.8a1.25 1.25 0 0 0 1.25-1.15l.6-8.5M6.75 7v4.25M9.25 7v4.25"/></svg>"##,

            // Clear output lines
            Self::ClearAll => br##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="#000" stroke-width="1.3" stroke-linecap="round"><path d="M2.5 4h11M4.5 8h9M6.5 12h7"/></svg>"##,

            // Copy sheets
            Self::Copy => br##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="#000" stroke-width="1.25" stroke-linejoin="round"><rect x="5.25" y="5.25" width="8.25" height="8.5" rx="1.1"/><path d="M3.75 10.75H3.5a1 1 0 0 1-1-1V3.25a1 1 0 0 1 1-1h6.25a1 1 0 0 1 1 1v.5"/></svg>"##,

            // Chevron Up (maximize panel)
            Self::ChevronUp => br##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="#000" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"><path d="m4 10 4-4 4 4"/></svg>"##,

            // Exact VS Code Codicon `close` (razor-sharp 16x16 thin cross)
            Self::Close => br##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="#000" stroke-width="1.25" stroke-linecap="round"><path d="M4.25 4.25 11.75 11.75M11.75 4.25 4.25 11.75"/></svg>"##,

            // Exact VS Code Codicon `circle-filled` (unsaved dirty tab dot)
            Self::DirtyDot => br##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16"><circle cx="8" cy="8" r="3.6" fill="#000"/></svg>"##,

            // Explorer New File
            Self::NewFile => br##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="#000" stroke-width="1.25" stroke-linecap="round" stroke-linejoin="round"><path d="M9.5 2.25H4.25A1.25 1.25 0 0 0 3 3.5v9a1.25 1.25 0 0 0 1.25 1.25h4.25"/><path d="M9.25 2.25V6H13v2.5"/><path d="M11.75 10.25v4M9.75 12.25h4"/></svg>"##,

            // Explorer New Folder
            Self::NewFolder => br##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="#000" stroke-width="1.25" stroke-linecap="round" stroke-linejoin="round"><path d="M2 4.25A1.25 1.25 0 0 1 3.25 3h3l1.4 1.5h5.1A1.25 1.25 0 0 1 14 5.75V8.5"/><path d="M2 4.25v7.5A1.25 1.25 0 0 0 3.25 13H8"/><path d="M11.75 9.75v4M9.75 11.75h4"/></svg>"##,

            // Explorer Refresh
            Self::Refresh => br##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="#000" stroke-width="1.3" stroke-linecap="round" stroke-linejoin="round"><path d="M13 8a5 5 0 1 1-1.4-3.45L13 6"/><path d="M13 2.75V6H9.75"/></svg>"##,

            // VS Code `collapse-all` (stacked folders with minus)
            Self::CollapseAll => br##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="#000" stroke-width="1.25" stroke-linecap="round" stroke-linejoin="round"><rect x="2.25" y="4.75" width="8.5" height="8.5" rx="1.1"/><path d="M4.75 9h3.5"/><path d="M5.25 4.75V3.5a1 1 0 0 1 1-1h6.5a1 1 0 0 1 1 1v6.5a1 1 0 0 1-1 1h-1.25"/></svg>"##,

            // VS Code `file-code` (`<>` inside sheet)
            Self::FileCode => br##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="#000" stroke-width="1.2" stroke-linecap="round" stroke-linejoin="round"><path d="M9.5 2.25H4.25A1.25 1.25 0 0 0 3 3.5v9a1.25 1.25 0 0 0 1.25 1.25h7.5A1.25 1.25 0 0 0 13 12.5V5.75L9.5 2.25Z"/><path d="M9.25 2.25V5.75H13"/><path d="m6.5 8.5-1.4 1.25 1.4 1.25M9.5 8.5l1.4 1.25-1.4 1.25"/></svg>"##,

            // VS Code `json` (`{}` braces)
            Self::FileJson => br##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="#000" stroke-width="1.3" stroke-linecap="round" stroke-linejoin="round"><path d="M6 3c-1.1 0-1.5.6-1.5 1.5v2c0 .7-.4 1.2-1 1.5.6.3 1 .8 1 1.5v2c0 .9.4 1.5 1.5 1.5"/><path d="M10 3c1.1 0 1.5.6 1.5 1.5v2c0 .7.4 1.2 1 1.5-.6.3-1 .8-1 1.5v2c0 .9-.4 1.5-1.5 1.5"/></svg>"##,

            // VS Code `markdown` (`M↓` badge)
            Self::FileMarkdown => br##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="#000" stroke-width="1.25" stroke-linecap="round" stroke-linejoin="round"><rect x="1.75" y="3.25" width="12.5" height="9.5" rx="1.25"/><path d="M3.75 10.25v-4.5l1.75 2.2 1.75-2.2v4.5"/><path d="M11 5.75v4.5m-1.5-1.5 1.5 1.5 1.5-1.5"/></svg>"##,

            // VS Code `file-binary` (`01` inside sheet)
            Self::FileBinary => br##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="#000" stroke-width="1.2" stroke-linecap="round" stroke-linejoin="round"><path d="M9.5 2.25H4.25A1.25 1.25 0 0 0 3 3.5v9a1.25 1.25 0 0 0 1.25 1.25h7.5A1.25 1.25 0 0 0 13 12.5V5.75L9.5 2.25Z"/><rect x="5.25" y="7.75" width="2" height="3.25" rx="0.8"/><path d="M9.75 7.75v3.25"/></svg>"##,

            // Crisp Arrow Down (Find next)
            Self::ArrowDown => br##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="#000" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round"><path d="M8 3.5v9M4.5 9 8 12.5 11.5 9"/></svg>"##,
        }
    }
}

/// Renders a crisp GPUI vector SVG icon tinted with `color`.
pub fn icon_svg(icon: Icon, size_px: f32, color: RgbaColor) -> Svg {
    svg()
        .data(icon.bytes())
        .w(px(size_px))
        .h(px(size_px))
        .flex_none()
        .text_color(c(color))
}

/// Renders a crisp GPUI vector SVG icon that brightens to `hover_color` when its
/// parent `.group(group_name)` container is hovered (matching VS Code Activity Bar behavior).
pub fn icon_svg_group_hover(
    icon: Icon,
    size_px: f32,
    color: RgbaColor,
    hover_color: RgbaColor,
    group_name: impl Into<SharedString>,
) -> Svg {
    svg()
        .data(icon.bytes())
        .w(px(size_px))
        .h(px(size_px))
        .flex_none()
        .text_color(c(color))
        .group_hover(group_name, move |s| s.text_color(c(hover_color)))
}
