//! Pure-Rust native file readers rendered in GPUI for Dream (`dream-ui`):
//!
//! - Markdown Preview & Live Split Preview (`comp-markdown` / `pulldown-cmark`)
//! - Streaming Multi-GB CSV/TSV Table Viewer (`comp-csv` / `csv`)
//! - Paginated PDF Document Reader (`comp-pdf` / `lopdf`)
//! - JSON & TOML Tree Inspector + Streaming Hex Viewer (`comp-data` / `serde_json` + `toml`)
//! - Native Image Preview (`gpui::img`)

use crate::app::DreamApp;
use crate::theme_bridge::{c, hsla_color};
use comp_data::{DataKind, format_hex_rows, parse_json_tree, parse_toml_tree};
use comp_markdown::{Block, Inline};
use comp_pdf::PdfDocument;
use dream_sdk::buffer::Editability;
use dream_sdk::kernel::{BufferId, LineText};
use dream_workbench::theme::{DreamTheme, RgbaColor, ThemeKind};
use gpui::{
    AnyElement, ClipboardItem, Context, FontStyle, FontWeight, HighlightStyle, ObjectFit, Role,
    ScrollDelta, ScrollEvent, ScrollHandle, SharedString, StrikethroughStyle, StyledText,
    UnderlineStyle, div, img, point, prelude::*, px,
};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Specialized pure-Rust reader available for a tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReaderKind {
    Markdown,
    Csv,
    Pdf,
    Json,
    Toml,
    Image,
    Hex,
}

impl ReaderKind {
    #[must_use]
    pub const fn button_label(self) -> &'static str {
        match self {
            Self::Markdown => "Preview",
            Self::Csv => "Table",
            Self::Pdf => "PDF",
            Self::Json => "JSON Tree",
            Self::Toml => "TOML Tree",
            Self::Image => "Image",
            Self::Hex => "Hex",
        }
    }

    #[must_use]
    pub const fn supports_split(self) -> bool {
        matches!(self, Self::Markdown | Self::Json | Self::Toml | Self::Csv)
    }

    #[must_use]
    pub const fn default_mode(self) -> TabViewMode {
        match self {
            Self::Pdf | Self::Image | Self::Csv | Self::Hex => TabViewMode::Preview,
            Self::Markdown | Self::Json | Self::Toml => TabViewMode::Editor,
        }
    }
}

/// Active rendering mode for a tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TabViewMode {
    #[default]
    Editor,
    SplitPreview,
    Preview,
}

/// Per-buffer reader scroll/page/cache state held in `DreamApp`.
#[derive(Default)]
pub struct ReaderViewState {
    pub mode: TabViewMode,
    pub scroll_row: usize,
    pub scroll_accum_rows: f32,
    pub scroll_handle: ScrollHandle,
    pub pdf_page_idx: usize,
    pub image_zoom_pct: u32,
    pub cached_pdf: Option<(PathBuf, usize, Result<Arc<PdfDocument>, String>)>,
}

impl ReaderViewState {
    pub fn for_kind(kind: Option<ReaderKind>) -> Self {
        Self {
            mode: kind.map_or(TabViewMode::Editor, ReaderKind::default_mode),
            scroll_row: 0,
            scroll_accum_rows: 0.0,
            scroll_handle: ScrollHandle::new(),
            pdf_page_idx: 0,
            image_zoom_pct: 100,
            cached_pdf: None,
        }
    }

    /// Accumulates fractional scroll deltas for virtualized row-based readers (CSV/Tree/Hex).
    ///
    /// Wayland/OS wheel events already scale `ScrollDelta::Lines` by system scroll lines (~3),
    /// so we never double-multiply; touchpad `ScrollDelta::Pixels` accumulate fractionally.
    pub fn apply_row_scroll(&mut self, event: &ScrollEvent, row_height_px: f32, max_row: usize) {
        let delta_rows = match event.delta {
            ScrollDelta::Lines(pt) => -pt.y,
            ScrollDelta::Pixels(pt) => -f32::from(pt.y) / row_height_px.max(12.0),
        };
        self.scroll_accum_rows += delta_rows;
        let whole = self.scroll_accum_rows.trunc() as isize;
        if whole != 0 {
            self.scroll_accum_rows -= whole as f32;
            let next = (self.scroll_row as isize + whole).clamp(0, max_row as isize) as usize;
            if next == 0 || next == max_row {
                self.scroll_accum_rows = 0.0;
            }
            self.scroll_row = next;
        }
    }
}

/// Detects the most appropriate pure-Rust reader for a buffer based on extension / editability.
#[must_use]
pub fn detect_reader_kind(
    path: Option<&Path>,
    name: &str,
    editability: Editability,
) -> Option<ReaderKind> {
    let ext = path
        .and_then(|p| p.extension())
        .or_else(|| Path::new(name).extension())
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();

    match ext.as_str() {
        "md" | "markdown" | "mdx" => Some(ReaderKind::Markdown),
        "csv" | "tsv" => Some(ReaderKind::Csv),
        "pdf" => Some(ReaderKind::Pdf),
        "json" => Some(ReaderKind::Json),
        "toml" => Some(ReaderKind::Toml),
        "png" | "jpg" | "jpeg" | "webp" | "gif" | "bmp" => Some(ReaderKind::Image),
        _ if !matches!(
            editability,
            Editability::EditableText | Editability::LargeFileReadOnly
        ) =>
        {
            Some(ReaderKind::Hex)
        }
        _ => None,
    }
}

/// Flips the current PDF page by `delta` (`-1` or `+1`) when the active buffer is showing a PDF
/// in Preview mode, resetting the page scroll offset to top. Returns `true` if handled.
pub fn flip_pdf_page(app: &mut DreamApp, delta: isize) -> bool {
    let Some(tab) = app.workbench.active_tab() else {
        return false;
    };
    let buf_id = tab.buffer_id;
    if app.active_reader_kind() != Some(ReaderKind::Pdf) {
        return false;
    }
    let Some(st) = app.reader_states.get_mut(&buf_id) else {
        return false;
    };
    if st.mode != TabViewMode::Preview {
        return false;
    }
    let total_pages = st
        .cached_pdf
        .as_ref()
        .and_then(|(_, _, res)| res.as_ref().ok())
        .map(|doc| doc.pages.len().max(1))
        .unwrap_or(1);
    let max_idx = total_pages.saturating_sub(1) as isize;
    let next = (st.pdf_page_idx as isize + delta).clamp(0, max_idx) as usize;
    if next != st.pdf_page_idx {
        st.pdf_page_idx = next;
        st.scroll_handle.set_offset(point(px(0.0), px(0.0)));
    }
    true
}

/// Renders the active reader pane for `buffer_id` according to `kind`.
pub fn render_reader_pane(
    app: &mut DreamApp,
    buffer_id: BufferId,
    kind: ReaderKind,
    cx: &mut Context<DreamApp>,
) -> AnyElement {
    let theme = app.workbench.theme;
    match kind {
        ReaderKind::Markdown => render_markdown_reader(app, buffer_id, theme, cx),
        ReaderKind::Csv => render_csv_reader(app, buffer_id, theme, cx),
        ReaderKind::Pdf => render_pdf_reader(app, buffer_id, theme, cx),
        ReaderKind::Json => render_structured_tree(app, buffer_id, false, theme, cx),
        ReaderKind::Toml => render_structured_tree(app, buffer_id, true, theme, cx),
        ReaderKind::Image => render_image_reader(app, buffer_id, theme, cx),
        ReaderKind::Hex => render_hex_reader(app, buffer_id, theme, cx),
    }
}

fn read_text_preview(app: &DreamApp, buffer_id: BufferId, max_bytes: usize) -> String {
    let len = app
        .workbench
        .kernel
        .buffer_info(buffer_id)
        .map(|i| i.byte_len)
        .unwrap_or(0);
    let take = len.min(max_bytes);
    app.workbench
        .kernel
        .read_bytes(buffer_id, None, 0..take)
        .map(|b| String::from_utf8_lossy(&b).into_owned())
        .unwrap_or_default()
}

// ---------------------------------------------------------------------------
// 1. Markdown Reader (`comp-markdown` / pulldown-cmark)
// ---------------------------------------------------------------------------

fn render_markdown_reader(
    app: &mut DreamApp,
    buffer_id: BufferId,
    t: DreamTheme,
    cx: &mut Context<DreamApp>,
) -> AnyElement {
    let raw = read_text_preview(app, buffer_id, comp_markdown::MAX_MARKDOWN_PREVIEW_BYTES);
    let doc = comp_markdown::parse(&raw);
    let scroll_handle = app.reader_state_mut(buffer_id).scroll_handle.clone();
    let words = raw.split_whitespace().count();
    let read_mins = (words / 220).max(1);

    let mut content = div()
        .w_full()
        .max_w(px(820.0))
        .mx_auto()
        .pb(px(80.0))
        .flex()
        .flex_col()
        .gap_3();

    if doc.truncated {
        content = content.child(
            div()
                .px_3()
                .py_1()
                .rounded(px(4.0))
                .bg(c(t.quick_input_background))
                .border_1()
                .border_color(c(t.warning_foreground))
                .text_size(px(12.0))
                .text_color(c(t.warning_foreground))
                .child("Preview truncated to first 2 MiB — switch to Editor for full file"),
        );
    }

    const MAX_RENDERED_BLOCKS: usize = 1_500;
    let mut code_idx = 0usize;
    for block in doc.blocks.iter().take(MAX_RENDERED_BLOCKS) {
        content = content.child(render_md_block(block, t, &mut code_idx, cx));
    }
    if doc.blocks.len() > MAX_RENDERED_BLOCKS {
        content = content.child(
            div()
                .px_3()
                .py_2()
                .rounded(px(4.0))
                .bg(c(t.quick_input_background))
                .text_size(px(12.0))
                .text_color(c(t.description_foreground))
                .child(format!(
                    "Showing first {MAX_RENDERED_BLOCKS} of {} Markdown blocks — switch to Editor to view all",
                    doc.blocks.len()
                )),
        );
    }

    let top_handle = scroll_handle.clone();
    div()
        .id("markdown-reader-wrapper")
        .role(Role::Document)
        .aria_label("Markdown Preview")
        .flex_1()
        .min_w_0()
        .min_h_0()
        .h_full()
        .flex()
        .flex_col()
        .bg(c(t.editor_background))
        .text_color(c(t.editor_foreground))
        .child(
            div()
                .h(px(28.0))
                .flex_none()
                .px_3()
                .flex()
                .items_center()
                .justify_between()
                .bg(c(t.quick_input_background))
                .border_b_1()
                .border_color(c(t.border))
                .text_size(px(11.5))
                .text_color(c(t.description_foreground))
                .child(format!(
                    "Markdown Preview · {words} words · ~{read_mins} min read"
                ))
                .child(
                    div()
                        .id("md-jump-top")
                        .role(Role::Button)
                        .aria_label("Scroll to Top")
                        .px_2()
                        .py(px(2.0))
                        .rounded(px(4.0))
                        .hover(|s| {
                            s.bg(c(t.list_hover_background))
                                .text_color(c(t.editor_foreground))
                        })
                        .cursor_pointer()
                        .on_click(cx.listener(move |_, _, _, cx| {
                            top_handle.set_offset(point(px(0.0), px(0.0)));
                            cx.notify();
                        }))
                        .child("↑ Top"),
                ),
        )
        .child(
            div()
                .id("markdown-reader-pane")
                .flex_1()
                .min_w_0()
                .min_h_0()
                .h_full()
                .overflow_y_scroll()
                .track_scroll(&scroll_handle)
                .p_6()
                .child(content),
        )
        .into_any_element()
}

fn render_md_block(
    block: &Block,
    t: DreamTheme,
    code_idx: &mut usize,
    cx: &mut Context<DreamApp>,
) -> AnyElement {
    let link_color = match t.kind {
        ThemeKind::DarkModern => RgbaColor::rgb(0x4DA6FF),
        ThemeKind::LightModern => RgbaColor::rgb(0x005FB8),
    };
    let code_bg = match t.kind {
        ThemeKind::DarkModern => RgbaColor::rgb(0x161616),
        ThemeKind::LightModern => RgbaColor::rgb(0xF3F3F3),
    };

    match block {
        Block::Heading { level, spans } => {
            let (sz, underline) = match level {
                1 => (26.0, true),
                2 => (21.0, true),
                3 => (17.0, false),
                4 => (15.0, false),
                _ => (13.5, false),
            };
            let mut h = div()
                .pt_2()
                .pb(px(if underline { 6.0 } else { 2.0 }))
                .text_size(px(sz))
                .font_weight(FontWeight::BOLD)
                .text_color(c(t.tab_active_foreground))
                .child(render_md_inlines(spans, t, link_color, code_bg));
            if underline {
                h = h.border_b_1().border_color(c(t.border));
            }
            h.into_any_element()
        }
        Block::Paragraph(spans) => div()
            .text_size(px(14.0))
            .line_height(px(22.0))
            .child(render_md_inlines(spans, t, link_color, code_bg))
            .into_any_element(),
        Block::CodeBlock { language, code } => {
            let cid = *code_idx;
            *code_idx += 1;
            let code_to_copy = code.clone();
            let lang_label = if language.is_empty() {
                "code".to_owned()
            } else {
                language.clone()
            };
            let card = div()
                .w_full()
                .rounded(px(6.0))
                .bg(c(code_bg))
                .border_1()
                .border_color(c(t.border))
                .overflow_hidden()
                .flex()
                .flex_col()
                .child(
                    div()
                        .px_3()
                        .py(px(4.0))
                        .border_b_1()
                        .border_color(c(t.border))
                        .flex()
                        .items_center()
                        .justify_between()
                        .text_size(px(11.0))
                        .text_color(c(t.description_foreground))
                        .child(div().font_weight(FontWeight::SEMIBOLD).child(lang_label))
                        .child(
                            div()
                                .id(("md-copy-code", cid))
                                .role(Role::Button)
                                .aria_label("Copy Code Block")
                                .px_2()
                                .py(px(1.0))
                                .rounded(px(3.0))
                                .hover(|s| {
                                    s.bg(c(t.list_hover_background))
                                        .text_color(c(t.editor_foreground))
                                })
                                .cursor_pointer()
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    cx.write_to_clipboard(ClipboardItem::new_string(
                                        code_to_copy.clone(),
                                    ));
                                    this.show_toast("Copied code block".to_owned(), false);
                                    cx.notify();
                                }))
                                .child("Copy"),
                        ),
                );
            let mut pre = div()
                .p_3()
                .font_family("monospace")
                .text_size(px(13.0))
                .line_height(px(19.0))
                .flex()
                .flex_col();
            for line in code.lines().take(120) {
                pre = pre.child(if line.is_empty() {
                    " ".to_owned()
                } else {
                    line.to_owned()
                });
            }
            card.child(pre).into_any_element()
        }
        Block::BlockQuote(inner) => {
            let mut q = div()
                .pl_4()
                .py_1()
                .border_l(px(3.0))
                .border_color(c(t.focus_border))
                .text_color(c(t.description_foreground))
                .flex()
                .flex_col()
                .gap_2();
            for b in inner {
                q = q.child(render_md_block(b, t, code_idx, cx));
            }
            q.into_any_element()
        }
        Block::List {
            ordered_start,
            items,
        } => {
            let mut list = div().pl_4().flex().flex_col().gap_1();
            for (idx, item) in items.iter().enumerate() {
                let bullet = match (item.checked, ordered_start) {
                    (Some(true), _) => "☑".to_owned(),
                    (Some(false), _) => "☐".to_owned(),
                    (None, Some(start)) => format!("{}.", start + idx as u64),
                    (None, None) => "•".to_owned(),
                };
                let bullet_col = if item.checked == Some(true) {
                    t.added_foreground
                } else {
                    t.description_foreground
                };
                list = list.child(
                    div()
                        .flex()
                        .items_start()
                        .gap_2()
                        .text_size(px(14.0))
                        .line_height(px(21.0))
                        .child(
                            div()
                                .min_w(px(18.0))
                                .text_color(c(bullet_col))
                                .child(bullet),
                        )
                        .child(
                            div()
                                .flex_1()
                                .child(render_md_inlines(&item.spans, t, link_color, code_bg)),
                        ),
                );
            }
            list.into_any_element()
        }
        Block::Table { headers, rows } => {
            let mut tbl = div()
                .w_full()
                .rounded(px(6.0))
                .border_1()
                .border_color(c(t.border))
                .overflow_hidden()
                .flex()
                .flex_col();

            let mut head_row = div()
                .w_full()
                .flex()
                .bg(c(t.side_bar_background))
                .border_b_1()
                .border_color(c(t.border))
                .font_weight(FontWeight::SEMIBOLD);
            for cell in headers {
                head_row = head_row.child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .px_3()
                        .py(px(6.0))
                        .text_size(px(13.0))
                        .child(render_md_inlines(cell, t, link_color, code_bg)),
                );
            }
            tbl = tbl.child(head_row);

            for (r_idx, row) in rows.iter().take(60).enumerate() {
                let mut r_el = div()
                    .w_full()
                    .flex()
                    .border_b_1()
                    .border_color(c(t.border))
                    .bg(c(if r_idx % 2 == 1 {
                        t.editor_line_highlight
                    } else {
                        t.editor_background
                    }));
                for cell in row {
                    r_el = r_el.child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .px_3()
                            .py(px(5.0))
                            .text_size(px(13.0))
                            .child(render_md_inlines(cell, t, link_color, code_bg)),
                    );
                }
                tbl = tbl.child(r_el);
            }
            tbl.into_any_element()
        }
        Block::ThematicBreak => div()
            .my_2()
            .h(px(1.0))
            .w_full()
            .bg(c(t.border))
            .into_any_element(),
    }
}

fn render_md_inlines(
    spans: &[Inline],
    t: DreamTheme,
    link_color: RgbaColor,
    code_bg: RgbaColor,
) -> StyledText {
    let mut text = String::new();
    let mut highlights: Vec<(std::ops::Range<usize>, HighlightStyle)> = Vec::new();
    for span in spans {
        let start = text.len();
        match span {
            Inline::Text(s) => text.push_str(s),
            Inline::Bold(s) => {
                text.push_str(s);
                let end = text.len();
                if end > start {
                    highlights.push((
                        start..end,
                        HighlightStyle {
                            font_weight: Some(FontWeight::BOLD),
                            ..Default::default()
                        },
                    ));
                }
            }
            Inline::Italic(s) => {
                text.push_str(s);
                let end = text.len();
                if end > start {
                    highlights.push((
                        start..end,
                        HighlightStyle {
                            font_style: Some(FontStyle::Italic),
                            ..Default::default()
                        },
                    ));
                }
            }
            Inline::Strikethrough(s) => {
                text.push_str(s);
                let end = text.len();
                if end > start {
                    highlights.push((
                        start..end,
                        HighlightStyle {
                            color: Some(hsla_color(t.description_foreground)),
                            strikethrough: Some(StrikethroughStyle {
                                thickness: px(1.0),
                                color: Some(hsla_color(t.description_foreground)),
                            }),
                            ..Default::default()
                        },
                    ));
                }
            }
            Inline::Code(s) => {
                text.push(' ');
                text.push_str(s);
                text.push(' ');
                let end = text.len();
                if end > start {
                    let code_fg = match t.kind {
                        ThemeKind::DarkModern => RgbaColor::rgb(0xCE9178),
                        ThemeKind::LightModern => RgbaColor::rgb(0xA31515),
                    };
                    highlights.push((
                        start..end,
                        HighlightStyle {
                            color: Some(hsla_color(code_fg)),
                            background_color: Some(hsla_color(code_bg)),
                            ..Default::default()
                        },
                    ));
                }
            }
            Inline::Link { label, .. } => {
                text.push_str(label);
                let end = text.len();
                if end > start {
                    highlights.push((
                        start..end,
                        HighlightStyle {
                            color: Some(hsla_color(link_color)),
                            underline: Some(UnderlineStyle {
                                thickness: px(1.0),
                                color: Some(hsla_color(link_color)),
                                wavy: false,
                            }),
                            ..Default::default()
                        },
                    ));
                }
            }
        }
    }
    StyledText::new(text).with_highlights(highlights)
}

// ---------------------------------------------------------------------------
// 2. Streaming CSV / TSV Table Viewer (`comp-csv` / csv crate, O(viewport) RAM!)
// ---------------------------------------------------------------------------

fn render_csv_reader(
    app: &DreamApp,
    buffer_id: BufferId,
    t: DreamTheme,
    cx: &mut Context<DreamApp>,
) -> AnyElement {
    let info = app.workbench.kernel.buffer_info(buffer_id).ok();
    let total_lines = info.as_ref().map(|i| i.line_count).unwrap_or(0);
    let exact = info.as_ref().is_some_and(|i| i.line_count_exact);
    let fname = info.as_ref().map(|i| i.name.as_str());
    let scroll_row = app.reader_scroll_row(buffer_id);

    let to_str = |lt: LineText| match lt {
        LineText::Utf8(s) => s,
        LineText::Raw(b) => String::from_utf8_lossy(&b).into_owned(),
        _ => String::new(),
    };

    let header_line = app
        .workbench
        .kernel
        .read_lines(buffer_id, None, 0, 1)
        .ok()
        .and_then(|mut v| v.pop())
        .map(to_str);

    let data_start_line = 1 + scroll_row;
    let visible_raw: Vec<String> = app
        .workbench
        .kernel
        .read_lines(buffer_id, None, data_start_line, 36)
        .unwrap_or_default()
        .into_iter()
        .map(to_str)
        .collect();

    let vp = comp_csv::build_viewport(
        header_line.as_deref(),
        &visible_raw,
        data_start_line,
        fname,
    );

    let delim_label = match vp.delimiter {
        b'\t' => "TSV (⇥)",
        b';' => "CSV (;)",
        b'|' => "DSV (|)",
        _ => "CSV (,)",
    };
    let rows_badge = if exact {
        format!("{} rows", total_lines.saturating_sub(1))
    } else {
        format!("{}+ rows (streaming paged)", total_lines.saturating_sub(1))
    };

    let col_px = |idx: usize| -> f32 {
        let chars = vp.col_char_widths.get(idx).copied().unwrap_or(10);
        (chars as f32 * 8.2 + 24.0).clamp(84.0, 300.0)
    };

    let mut header_row = div()
        .h(px(28.0))
        .w_full()
        .flex_none()
        .flex()
        .items_center()
        .bg(c(t.side_bar_background))
        .border_b_1()
        .border_color(c(t.border))
        .text_size(px(12.0))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(c(t.tab_active_foreground))
        .child(
            div()
                .w(px(56.0))
                .flex_none()
                .px_2()
                .border_r_1()
                .border_color(c(t.border))
                .text_color(c(t.description_foreground))
                .child("#"),
        );

    for (c_idx, h) in vp.headers.iter().take(24).enumerate() {
        header_row = header_row.child(
            div()
                .w(px(col_px(c_idx)))
                .flex_none()
                .px_2()
                .overflow_hidden()
                .border_r_1()
                .border_color(c(t.border))
                .child(h.clone()),
        );
    }

    let mut body = div().flex_1().min_h_0().flex().flex_col().overflow_hidden();
    for (i, (row_num, cells)) in vp.rows.iter().enumerate() {
        let mut r_el = div()
            .h(px(24.0))
            .w_full()
            .flex_none()
            .flex()
            .items_center()
            .text_size(px(12.5))
            .bg(c(if i % 2 == 1 {
                t.editor_line_highlight
            } else {
                t.editor_background
            }))
            .border_b_1()
            .border_color(c(t.border))
            .child(
                div()
                    .w(px(56.0))
                    .flex_none()
                    .px_2()
                    .border_r_1()
                    .border_color(c(t.border))
                    .text_color(c(t.editor_line_number_foreground))
                    .child(format!("{row_num}")),
            );
        for c_idx in 0..vp.headers.len().min(24) {
            let val = cells.get(c_idx).cloned().unwrap_or_default();
            let is_num = vp.numeric_cols.get(c_idx).copied().unwrap_or(false);
            let mut cell = div()
                .w(px(col_px(c_idx)))
                .flex_none()
                .px_2()
                .overflow_hidden()
                .border_r_1()
                .border_color(c(t.border))
                .flex();
            if is_num {
                cell = cell.justify_end().font_family("monospace");
            }
            r_el = r_el.child(cell.child(val));
        }
        body = body.child(r_el);
    }

    div()
        .id("csv-reader-pane")
        .role(Role::Grid)
        .aria_label("CSV Table Viewer")
        .flex_1()
        .min_w_0()
        .min_h_0()
        .h_full()
        .flex()
        .flex_col()
        .bg(c(t.editor_background))
        .text_color(c(t.editor_foreground))
        .on_scroll(cx.listener(move |this, event: &ScrollEvent, _, cx| {
            let max = total_lines.saturating_sub(2);
            this.reader_state_mut(buffer_id)
                .apply_row_scroll(event, 26.0, max);
            cx.notify();
        }))
        .child(
            div()
                .h(px(28.0))
                .flex_none()
                .px_3()
                .flex()
                .items_center()
                .justify_between()
                .bg(c(t.quick_input_background))
                .border_b_1()
                .border_color(c(t.border))
                .text_size(px(11.5))
                .text_color(c(t.description_foreground))
                .child(format!(
                    "{delim_label} · {} columns · {rows_badge}",
                    vp.headers.len()
                ))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(format!("Row {}", scroll_row + 1))
                        .child(
                            div()
                                .id("csv-jump-top")
                                .role(Role::Button)
                                .aria_label("Scroll to First Row")
                                .px_2()
                                .py(px(1.0))
                                .rounded(px(3.0))
                                .hover(|s| {
                                    s.bg(c(t.list_hover_background))
                                        .text_color(c(t.editor_foreground))
                                })
                                .cursor_pointer()
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    let st = this.reader_state_mut(buffer_id);
                                    st.scroll_row = 0;
                                    st.scroll_accum_rows = 0.0;
                                    cx.notify();
                                }))
                                .child("↑ Top"),
                        )
                        .child(
                            div()
                                .id("csv-jump-down")
                                .role(Role::Button)
                                .aria_label("Jump Down 100 Rows")
                                .px_2()
                                .py(px(1.0))
                                .rounded(px(3.0))
                                .hover(|s| {
                                    s.bg(c(t.list_hover_background))
                                        .text_color(c(t.editor_foreground))
                                })
                                .cursor_pointer()
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    let max = total_lines.saturating_sub(2);
                                    let st = this.reader_state_mut(buffer_id);
                                    st.scroll_row = st.scroll_row.saturating_add(100).min(max);
                                    cx.notify();
                                }))
                                .child("+100"),
                        ),
                ),
        )
        .child(header_row)
        .child(body)
        .into_any_element()
}

// ---------------------------------------------------------------------------
// 3. PDF Document Reader (`comp-pdf` / lopdf)
// ---------------------------------------------------------------------------

fn render_pdf_reader(
    app: &mut DreamApp,
    buffer_id: BufferId,
    t: DreamTheme,
    cx: &mut Context<DreamApp>,
) -> AnyElement {
    let info = app.workbench.kernel.buffer_info(buffer_id).ok();
    let path = info.as_ref().and_then(|i| i.path.clone());
    let byte_len = info.as_ref().map(|i| i.byte_len).unwrap_or(0);

    let parsed = {
        let st = app.reader_state_mut(buffer_id);
        let cache_hit = st
            .cached_pdf
            .as_ref()
            .is_some_and(|(p, sz, _)| path.as_deref() == Some(p.as_path()) && *sz == byte_len);
        if !cache_hit {
            let res = if let Some(ref p) = path {
                comp_pdf::read_pdf_file(p).map(Arc::new)
            } else {
                Err("PDF has no backing file path".to_owned())
            };
            if let Some(p) = path.clone() {
                st.cached_pdf = Some((p, byte_len, res.clone()));
            }
            res
        } else {
            st.cached_pdf.as_ref().unwrap().2.clone()
        }
    };

    let (page_idx, scroll_handle) = {
        let st = app.reader_state_mut(buffer_id);
        (st.pdf_page_idx, st.scroll_handle.clone())
    };

    match parsed {
        Err(err) => div()
            .flex_1()
            .p_6()
            .bg(c(t.editor_background))
            .text_color(c(t.error_foreground))
            .text_size(px(13.0))
            .child(format!("PDF Reader Error: {err}"))
            .into_any_element(),
        Ok(doc) => {
            let total_pages = doc.pages.len().max(1);
            let cur_idx = page_idx.min(total_pages - 1);
            let page = &doc.pages[cur_idx];
            let title = doc
                .metadata
                .title
                .clone()
                .or_else(|| info.as_ref().map(|i| i.name.clone()))
                .unwrap_or_else(|| "PDF Document".to_owned());
            let author = doc
                .metadata
                .author
                .as_deref()
                .map(|a| format!(" · {a}"))
                .unwrap_or_default();

            let lines: Vec<&str> = page.text.lines().collect();

            let mut page_body = div()
                .w_full()
                .max_w(px(760.0))
                .mx_auto()
                .mb(px(64.0))
                .p_6()
                .rounded(px(8.0))
                .bg(c(t.quick_input_background))
                .border_1()
                .border_color(c(t.border))
                .flex()
                .flex_col()
                .gap_1()
                .text_size(px(14.0))
                .line_height(px(22.0));

            if lines.is_empty() {
                page_body = page_body.child(
                    div()
                        .text_color(c(t.description_foreground))
                        .italic()
                        .child("(No extractable text on this page)"),
                );
            } else {
                for l in lines.iter().take(2_000) {
                    page_body = page_body.child(if l.is_empty() {
                        " ".to_owned()
                    } else {
                        (*l).to_owned()
                    });
                }
            }

            let mut warnings_bar = div().flex().flex_col().gap_1();
            for w in &doc.warnings {
                warnings_bar = warnings_bar.child(
                    div()
                        .px_3()
                        .py_1()
                        .bg(c(t.quick_input_background))
                        .border_b_1()
                        .border_color(c(t.warning_foreground))
                        .text_size(px(12.0))
                        .text_color(c(t.warning_foreground))
                        .child(w.clone()),
                );
            }

            div()
                .id("pdf-reader-pane")
                .role(Role::Document)
                .aria_label("PDF Reader")
                .flex_1()
                .min_w_0()
                .min_h_0()
                .h_full()
                .flex()
                .flex_col()
                .bg(c(t.editor_background))
                .text_color(c(t.editor_foreground))
                .child(
                    div()
                        .h(px(34.0))
                        .flex_none()
                        .px_3()
                        .flex()
                        .items_center()
                        .justify_between()
                        .bg(c(t.side_bar_background))
                        .border_b_1()
                        .border_color(c(t.border))
                        .text_size(px(12.0))
                        .child(format!(
                            "{title}{author} · PDF {} · {} KiB",
                            doc.version,
                            doc.file_bytes / 1024
                        ))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(
                                    div()
                                        .id("pdf-prev-page")
                                        .role(Role::Button)
                                        .aria_label("Previous Page")
                                        .px_2()
                                        .py(px(2.0))
                                        .rounded(px(4.0))
                                        .bg(c(t.input_background))
                                        .hover(|s| s.bg(c(t.list_hover_background)))
                                        .cursor_pointer()
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            let st = this.reader_state_mut(buffer_id);
                                            st.pdf_page_idx = st.pdf_page_idx.saturating_sub(1);
                                            st.scroll_handle
                                                .set_offset(point(px(0.0), px(0.0)));
                                            cx.notify();
                                        }))
                                        .child("◀"),
                                )
                                .child(format!("Page {} / {total_pages}", cur_idx + 1))
                                .child(
                                    div()
                                        .id("pdf-next-page")
                                        .role(Role::Button)
                                        .aria_label("Next Page")
                                        .px_2()
                                        .py(px(2.0))
                                        .rounded(px(4.0))
                                        .bg(c(t.input_background))
                                        .hover(|s| s.bg(c(t.list_hover_background)))
                                        .cursor_pointer()
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            let st = this.reader_state_mut(buffer_id);
                                            if st.pdf_page_idx + 1 < total_pages {
                                                st.pdf_page_idx += 1;
                                                st.scroll_handle
                                                    .set_offset(point(px(0.0), px(0.0)));
                                            }
                                            cx.notify();
                                        }))
                                        .child("▶"),
                                ),
                        ),
                )
                .child(warnings_bar)
                .child(
                    div()
                        .id("pdf-page-scroll")
                        .flex_1()
                        .min_h_0()
                        .overflow_y_scroll()
                        .track_scroll(&scroll_handle)
                        .p_6()
                        .child(page_body),
                )
                .into_any_element()
        }
    }
}

// ---------------------------------------------------------------------------
// 4. JSON / TOML Structured Tree Inspector (`comp-data`)
// ---------------------------------------------------------------------------

fn render_structured_tree(
    app: &DreamApp,
    buffer_id: BufferId,
    is_toml: bool,
    t: DreamTheme,
    cx: &mut Context<DreamApp>,
) -> AnyElement {
    let raw = read_text_preview(app, buffer_id, 2 * 1024 * 1024);
    let parsed = if is_toml {
        parse_toml_tree(&raw)
    } else {
        parse_json_tree(&raw)
    };
    let scroll_row = app.reader_scroll_row(buffer_id);

    let (key_col, str_col, num_col, bool_col) = match t.kind {
        ThemeKind::DarkModern => (
            RgbaColor::rgb(0x9CDCFE),
            RgbaColor::rgb(0xCE9178),
            RgbaColor::rgb(0xB5CEA8),
            RgbaColor::rgb(0x569CD6),
        ),
        ThemeKind::LightModern => (
            RgbaColor::rgb(0x0451A5),
            RgbaColor::rgb(0xA31515),
            RgbaColor::rgb(0x098658),
            RgbaColor::rgb(0x0000FF),
        ),
    };

    match parsed {
        Err(err) => div()
            .flex_1()
            .p_6()
            .bg(c(t.editor_background))
            .text_color(c(t.error_foreground))
            .text_size(px(13.0))
            .child(err)
            .into_any_element(),
        Ok((rows, truncated)) => {
            let total = rows.len();
            let mut list = div()
                .flex_1()
                .min_h_0()
                .overflow_hidden()
                .p_3()
                .flex()
                .flex_col()
                .font_family("monospace")
                .text_size(px(13.0));

            for row in rows.iter().skip(scroll_row).take(60) {
                let val_color = match row.kind {
                    DataKind::Object | DataKind::Array => t.description_foreground,
                    DataKind::String => str_col,
                    DataKind::Number => num_col,
                    DataKind::Bool | DataKind::Null => bool_col,
                };
                let mut line = div()
                    .h(px(22.0))
                    .flex_none()
                    .pl(px(row.depth as f32 * 18.0))
                    .flex()
                    .items_center()
                    .gap_2()
                    .hover(|s| s.bg(c(t.list_hover_background)));
                if let Some(ref k) = row.key {
                    line = line.child(div().text_color(c(key_col)).child(format!("{k}:")));
                }
                line = line.child(div().text_color(c(val_color)).child(row.value_preview.clone()));
                list = list.child(line);
            }

            div()
                .id("data-tree-pane")
                .role(Role::Tree)
                .aria_label(if is_toml { "TOML Tree" } else { "JSON Tree" })
                .flex_1()
                .min_w_0()
                .min_h_0()
                .h_full()
                .flex()
                .flex_col()
                .bg(c(t.editor_background))
                .text_color(c(t.editor_foreground))
                .on_scroll(cx.listener(move |this, event: &ScrollEvent, _, cx| {
                    let max = total.saturating_sub(1);
                    this.reader_state_mut(buffer_id)
                        .apply_row_scroll(event, 22.0, max);
                    cx.notify();
                }))
                .child(
                    div()
                        .h(px(28.0))
                        .flex_none()
                        .px_3()
                        .flex()
                        .items_center()
                        .justify_between()
                        .bg(c(t.quick_input_background))
                        .border_b_1()
                        .border_color(c(t.border))
                        .text_size(px(11.5))
                        .text_color(c(t.description_foreground))
                        .child(format!(
                            "{} Tree · {total} nodes{}",
                            if is_toml { "TOML" } else { "JSON" },
                            if truncated { " (truncated)" } else { "" }
                        )),
                )
                .child(list)
                .into_any_element()
        }
    }
}

// ---------------------------------------------------------------------------
// 5. Native GPUI Image Preview
// ---------------------------------------------------------------------------

fn render_image_reader(
    app: &DreamApp,
    buffer_id: BufferId,
    t: DreamTheme,
    cx: &mut Context<DreamApp>,
) -> AnyElement {
    let info = app.workbench.kernel.buffer_info(buffer_id).ok();
    let path = info.as_ref().and_then(|i| i.path.clone());
    let byte_len = info.as_ref().map(|i| i.byte_len).unwrap_or(0);
    let zoom = app
        .reader_state(buffer_id)
        .map(|s| s.image_zoom_pct.clamp(25, 400))
        .unwrap_or(100);
    let max_px = (520.0 * (zoom as f32 / 100.0)).clamp(120.0, 2000.0);

    let canvas = if let Some(p) = path {
        div()
            .flex_1()
            .min_h_0()
            .flex()
            .items_center()
            .justify_center()
            .overflow_hidden()
            .p_6()
            .child(
                img(p)
                    .max_w(px(max_px))
                    .max_h(px(max_px))
                    .object_fit(ObjectFit::Contain),
            )
    } else {
        div()
            .flex_1()
            .flex()
            .items_center()
            .justify_center()
            .text_color(c(t.description_foreground))
            .child("Image has no backing file path")
    };

    div()
        .id("image-reader-pane")
        .role(Role::Image)
        .aria_label("Image Preview")
        .flex_1()
        .min_w_0()
        .min_h_0()
        .h_full()
        .flex()
        .flex_col()
        .bg(c(t.editor_background))
        .child(
            div()
                .h(px(32.0))
                .flex_none()
                .px_3()
                .flex()
                .items_center()
                .justify_between()
                .bg(c(t.side_bar_background))
                .border_b_1()
                .border_color(c(t.border))
                .text_size(px(12.0))
                .text_color(c(t.description_foreground))
                .child(format!("Image Preview · {} KiB", byte_len / 1024))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1()
                        .child(
                            div()
                                .id("img-zoom-out")
                                .px_2()
                                .py(px(2.0))
                                .rounded(px(4.0))
                                .bg(c(t.input_background))
                                .hover(|s| s.bg(c(t.list_hover_background)))
                                .cursor_pointer()
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    let st = this.reader_state_mut(buffer_id);
                                    st.image_zoom_pct = st.image_zoom_pct.saturating_sub(25).max(25);
                                    cx.notify();
                                }))
                                .child("−"),
                        )
                        .child(SharedString::from(format!("{zoom}%")))
                        .child(
                            div()
                                .id("img-zoom-in")
                                .px_2()
                                .py(px(2.0))
                                .rounded(px(4.0))
                                .bg(c(t.input_background))
                                .hover(|s| s.bg(c(t.list_hover_background)))
                                .cursor_pointer()
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    let st = this.reader_state_mut(buffer_id);
                                    st.image_zoom_pct = (st.image_zoom_pct + 25).min(400);
                                    cx.notify();
                                }))
                                .child("+"),
                        ),
                ),
        )
        .child(canvas)
        .into_any_element()
}

// ---------------------------------------------------------------------------
// 6. Streaming Hex Dump Viewer (`comp-data`, O(viewport) RAM on multi-GB files!)
// ---------------------------------------------------------------------------

fn render_hex_reader(
    app: &DreamApp,
    buffer_id: BufferId,
    t: DreamTheme,
    cx: &mut Context<DreamApp>,
) -> AnyElement {
    let total_bytes = app
        .workbench
        .kernel
        .buffer_info(buffer_id)
        .map(|i| i.byte_len)
        .unwrap_or(0);
    let total_rows = total_bytes.div_ceil(16);
    let scroll_row = app.reader_scroll_row(buffer_id);
    let base = scroll_row.saturating_mul(16).min(total_bytes);
    let end = base.saturating_add(40 * 16).min(total_bytes);
    let bytes = app
        .workbench
        .kernel
        .read_bytes(buffer_id, None, base..end)
        .unwrap_or_default();
    let hex_rows = format_hex_rows(base, &bytes);

    let mut list = div()
        .flex_1()
        .min_h_0()
        .overflow_hidden()
        .p_3()
        .flex()
        .flex_col()
        .font_family("monospace")
        .text_size(px(13.0));

    for row in hex_rows {
        list = list.child(
            div()
                .h(px(21.0))
                .flex_none()
                .flex()
                .items_center()
                .gap_4()
                .hover(|s| s.bg(c(t.list_hover_background)))
                .child(
                    div()
                        .text_color(c(t.editor_line_number_foreground))
                        .child(format!("{:08X}", row.offset)),
                )
                .child(div().w(px(390.0)).child(row.hex_bytes))
                .child(
                    div()
                        .text_color(c(t.description_foreground))
                        .child(row.ascii),
                ),
        );
    }

    div()
        .id("hex-reader-pane")
        .role(Role::Document)
        .aria_label("Hex Viewer")
        .flex_1()
        .min_w_0()
        .min_h_0()
        .h_full()
        .flex()
        .flex_col()
        .bg(c(t.editor_background))
        .text_color(c(t.editor_foreground))
        .on_scroll(cx.listener(move |this, event: &ScrollEvent, _, cx| {
            let max = total_rows.saturating_sub(1);
            this.reader_state_mut(buffer_id)
                .apply_row_scroll(event, 21.0, max);
            cx.notify();
        }))
        .child(
            div()
                .h(px(28.0))
                .flex_none()
                .px_3()
                .flex()
                .items_center()
                .justify_between()
                .bg(c(t.quick_input_background))
                .border_b_1()
                .border_color(c(t.border))
                .text_size(px(11.5))
                .text_color(c(t.description_foreground))
                .child(format!(
                    "Hex Viewer (streaming O(1) RAM) · {total_bytes} bytes"
                ))
                .child(format!("Offset 0x{base:08X}")),
        )
        .child(list)
        .into_any_element()
}
