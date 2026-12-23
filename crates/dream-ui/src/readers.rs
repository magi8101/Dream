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
use comp_markdown::{AlertKind, Block, ColumnAlign, Inline, MarkdownDocument};
use comp_pdf::PdfDocument;
use dream_sdk::buffer::Editability;
use dream_sdk::kernel::{BufferId, LineText};
use dream_workbench::syntax::{LanguageId, LineState, tokenize_line};
use dream_workbench::theme::{DreamTheme, RgbaColor, ThemeKind};
use gpui::{
    AnyElement, ClipboardItem, Context, FontStyle, FontWeight, HighlightStyle, Image, ImageFormat,
    ObjectFit, Role, ScrollDelta, ScrollEvent, ScrollHandle, SharedString, StrikethroughStyle,
    StyledText, UnderlineStyle, div, img, point, prelude::*, px,
};
use std::collections::HashMap;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Specialized pure-Rust reader available for a tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReaderKind {
    Markdown,
    Mermaid,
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
            Self::Mermaid => "Diagram",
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
        matches!(
            self,
            Self::Markdown | Self::Mermaid | Self::Json | Self::Toml | Self::Csv
        )
    }

    #[must_use]
    pub const fn default_mode(self) -> TabViewMode {
        match self {
            Self::Pdf | Self::Image | Self::Csv | Self::Hex => TabViewMode::Preview,
            Self::Mermaid => TabViewMode::SplitPreview,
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

/// Cached Mermaid SVG rasterization result: `(GPUI SVG Image, raw SVG markup)`.
type MermaidRenderResult = Result<(Arc<Image>, String), String>;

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
    /// Cached parsed Markdown document keyed by `(buffer_rev, word_count)`.
    pub cached_markdown: Option<(u64, usize, Arc<MarkdownDocument>)>,
    /// Whether the Markdown Table of Contents / Outline drawer is expanded.
    pub md_show_toc: bool,
    /// Cached standalone `.mmd`/`.mermaid` diagram keyed by `(buffer_rev, theme_kind)`.
    pub cached_mermaid: Option<(u64, ThemeKind, MermaidRenderResult)>,
    /// Cached inline ```` ```mermaid ```` blocks inside Markdown keyed by `(code_hash, theme_kind)`.
    pub cached_md_diagrams: HashMap<(u64, ThemeKind), MermaidRenderResult>,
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
            cached_markdown: None,
            md_show_toc: false,
            cached_mermaid: None,
            cached_md_diagrams: HashMap::new(),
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
        "mmd" | "mermaid" => Some(ReaderKind::Mermaid),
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
        ReaderKind::Mermaid => render_mermaid_reader(app, buffer_id, theme, cx),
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
    let buf_info = app.workbench.kernel.buffer_info(buffer_id).ok();
    let rev = buf_info.as_ref().map_or(0, |i| i.rev.0);
    let base_dir: Option<PathBuf> = buf_info
        .as_ref()
        .and_then(|i| i.path.as_ref())
        .and_then(|p| p.parent())
        .map(Path::to_path_buf);

    let (doc, words, scroll_handle, show_toc) = {
        let needs_reparse = app
            .reader_state_mut(buffer_id)
            .cached_markdown
            .as_ref()
            .is_none_or(|(cached_rev, _, _)| *cached_rev != rev);
        if needs_reparse {
            let raw = read_text_preview(app, buffer_id, comp_markdown::MAX_MARKDOWN_PREVIEW_BYTES);
            let words = raw.split_whitespace().count();
            let parsed = Arc::new(comp_markdown::parse(&raw));
            app.reader_state_mut(buffer_id).cached_markdown = Some((rev, words, parsed));
        }
        let st = app.reader_state_mut(buffer_id);
        let (_, words, doc) = st.cached_markdown.as_ref().expect("populated above");
        (
            Arc::clone(doc),
            *words,
            st.scroll_handle.clone(),
            st.md_show_toc,
        )
    };
    let read_mins = (words / 220).max(1);
    let headings = doc.headings();

    let mut content = div()
        .w_full()
        .max_w(px(860.0))
        .mx_auto()
        .pb(px(80.0))
        .flex()
        .flex_col()
        .gap_3();

    if show_toc && !headings.is_empty() {
        let mut toc = div()
            .w_full()
            .p_3()
            .rounded(px(6.0))
            .bg(c(t.side_bar_background))
            .border_1()
            .border_color(c(t.border))
            .flex()
            .flex_col()
            .gap(px(4.0))
            .child(
                div()
                    .text_size(px(11.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(c(t.description_foreground))
                    .pb(px(2.0))
                    .child("TABLE OF CONTENTS"),
            );
        for (level, title) in headings.iter().take(60) {
            let indent = f32::from(level.saturating_sub(1).min(5)) * 14.0;
            toc = toc.child(
                div()
                    .pl(px(indent))
                    .text_size(px(if *level <= 2 { 13.0 } else { 12.0 }))
                    .font_weight(if *level == 1 {
                        FontWeight::SEMIBOLD
                    } else {
                        FontWeight::NORMAL
                    })
                    .text_color(c(if *level <= 2 {
                        t.editor_foreground
                    } else {
                        t.description_foreground
                    }))
                    .child(format!("· {title}")),
            );
        }
        content = content.child(toc);
    }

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
    let mut diagram_cache = std::mem::take(&mut app.reader_state_mut(buffer_id).cached_md_diagrams);
    for block in doc.blocks.iter().take(MAX_RENDERED_BLOCKS) {
        content = content.child(render_md_block(
            block,
            t,
            base_dir.as_deref(),
            0,
            &mut code_idx,
            &mut diagram_cache,
            cx,
        ));
    }
    if diagram_cache.len() > 32 {
        diagram_cache.clear();
    }
    app.reader_state_mut(buffer_id).cached_md_diagrams = diagram_cache;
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
    let heading_count = headings.len();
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
                        .flex()
                        .items_center()
                        .gap_2()
                        .when(heading_count > 0, |row| {
                            row.child(
                                div()
                                    .id("md-toggle-toc")
                                    .role(Role::Button)
                                    .aria_label("Toggle Outline")
                                    .px_2()
                                    .py(px(2.0))
                                    .rounded(px(4.0))
                                    .when(show_toc, |el| {
                                        el.bg(c(t.list_hover_background))
                                            .text_color(c(t.editor_foreground))
                                    })
                                    .hover(|s| {
                                        s.bg(c(t.list_hover_background))
                                            .text_color(c(t.editor_foreground))
                                    })
                                    .cursor_pointer()
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        let st = this.reader_state_mut(buffer_id);
                                        st.md_show_toc = !st.md_show_toc;
                                        cx.notify();
                                    }))
                                    .child(format!("Outline ({heading_count})")),
                            )
                        })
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

fn render_highlighted_code_line(
    line: &str,
    lang: LanguageId,
    state: LineState,
    t: &DreamTheme,
) -> (StyledText, LineState) {
    if line.is_empty() {
        return (StyledText::new(" "), state);
    }
    if lang == LanguageId::Plain {
        return (StyledText::new(line.to_owned()), state);
    }
    let (spans, next_state) = tokenize_line(lang, line, state);
    let mut highlights = Vec::with_capacity(spans.len());
    for sp in spans {
        if sp.end > sp.start && sp.end <= line.len() {
            highlights.push((
                sp.start..sp.end,
                HighlightStyle {
                    color: Some(hsla_color(sp.kind.color(t))),
                    ..Default::default()
                },
            ));
        }
    }
    (StyledText::new(line.to_owned()).with_highlights(highlights), next_state)
}

fn render_md_block(
    block: &Block,
    t: DreamTheme,
    base_dir: Option<&Path>,
    list_depth: usize,
    code_idx: &mut usize,
    diagram_cache: &mut HashMap<(u64, ThemeKind), MermaidRenderResult>,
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
            let (sz, pt, underline) = match level {
                1 => (26.0, 12.0, true),
                2 => (21.0, 10.0, true),
                3 => (17.0, 8.0, false),
                4 => (15.0, 6.0, false),
                _ => (13.5, 4.0, false),
            };
            let mut h = div()
                .pt(px(pt))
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
        Block::Paragraph(spans) => {
            // Standalone image paragraph -> render crisp native image preview if local file exists.
            if let [Inline::Image { alt, url }] = spans.as_slice() {
                let resolved = if !url.starts_with("http://") && !url.starts_with("https://") {
                    let candidate = base_dir
                        .map(|d| d.join(url))
                        .unwrap_or_else(|| PathBuf::from(url));
                    candidate.is_file().then_some(candidate)
                } else {
                    None
                };
                if let Some(img_path) = resolved {
                    let mut card = div()
                        .my_1()
                        .p_2()
                        .rounded(px(6.0))
                        .bg(c(code_bg))
                        .border_1()
                        .border_color(c(t.border))
                        .flex()
                        .flex_col()
                        .items_center()
                        .gap_1()
                        .child(
                            img(img_path)
                                .max_w_full()
                                .max_h(px(360.0))
                                .object_fit(ObjectFit::Contain),
                        );
                    if !alt.is_empty() {
                        card = card.child(
                            div()
                                .text_size(px(12.0))
                                .text_color(c(t.description_foreground))
                                .child(alt.clone()),
                        );
                    }
                    return card.into_any_element();
                }
            }
            // Badge row paragraph (e.g., GitHub Actions / Shields.io badges at top of README)
            if spans.iter().any(|s| matches!(s, Inline::Badge { .. })) {
                let mut row = div().flex().flex_wrap().items_center().gap_2().py(px(2.0));
                let mut text_run: Vec<Inline> = Vec::new();
                for span in spans {
                    if let Inline::Badge {
                        label,
                        message,
                        color,
                        ..
                    } = span
                    {
                        if !text_run.is_empty() {
                            let is_ws = text_run.iter().all(|s| {
                                matches!(s, Inline::Text(txt) if txt.trim().is_empty())
                            });
                            if !is_ws {
                                row = row.child(
                                    div()
                                        .text_size(px(14.0))
                                        .child(render_md_inlines(&text_run, t, link_color, code_bg)),
                                );
                            }
                            text_run.clear();
                        }
                        row = row.child(render_badge_pill(label, message, color.as_deref()));
                    } else {
                        text_run.push(span.clone());
                    }
                }
                if !text_run.is_empty()
                    && !text_run
                        .iter()
                        .all(|s| matches!(s, Inline::Text(txt) if txt.trim().is_empty()))
                {
                    row = row.child(
                        div()
                            .text_size(px(14.0))
                            .child(render_md_inlines(&text_run, t, link_color, code_bg)),
                    );
                }
                return row.into_any_element();
            }
            div()
                .text_size(px(14.0))
                .line_height(px(22.5))
                .child(render_md_inlines(spans, t, link_color, code_bg))
                .into_any_element()
        }
        Block::CodeBlock { language, code } => {
            let cid = *code_idx;
            *code_idx += 1;
            if language.eq_ignore_ascii_case("mermaid") {
                return render_inline_mermaid_card(code, cid, t, code_bg, diagram_cache, cx);
            }
            let code_to_copy = code.clone();
            let lang_label = if language.is_empty() {
                "text".to_owned()
            } else {
                language.clone()
            };
            let lang_id = LanguageId::from_fence_tag(language);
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
                        .py(px(5.0))
                        .bg(c(t.side_bar_background))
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
            const MAX_CODE_LINES: usize = 500;
            let total_lines = code.lines().count();
            let mut pre = div()
                .id(("md-code-scroll", cid))
                .w_full()
                .overflow_x_scroll()
                .p_3()
                .font_family("monospace")
                .text_size(px(13.0))
                .line_height(px(19.5))
                .flex()
                .flex_col();
            let mut lex_state = LineState::Normal;
            for line in code.lines().take(MAX_CODE_LINES) {
                let (styled, next_state) = render_highlighted_code_line(line, lang_id, lex_state, &t);
                lex_state = next_state;
                pre = pre.child(div().whitespace_nowrap().child(styled));
            }
            if total_lines > MAX_CODE_LINES {
                pre = pre.child(
                    div()
                        .pt_2()
                        .text_size(px(11.5))
                        .text_color(c(t.description_foreground))
                        .child(format!(
                            "… +{} more lines (switch to Editor to view full block)",
                            total_lines - MAX_CODE_LINES
                        )),
                );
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
                q = q.child(render_md_block(
                    b,
                    t,
                    base_dir,
                    list_depth,
                    code_idx,
                    diagram_cache,
                    cx,
                ));
            }
            q.into_any_element()
        }
        Block::Alert { kind, blocks } => {
            let (label, accent, tint) = match (kind, t.kind) {
                (AlertKind::Note, ThemeKind::DarkModern) => {
                    ("NOTE", RgbaColor::rgb(0x3B82F6), RgbaColor::rgba(0x3B82F618))
                }
                (AlertKind::Note, ThemeKind::LightModern) => {
                    ("NOTE", RgbaColor::rgb(0x0969DA), RgbaColor::rgba(0x0969DA12))
                }
                (AlertKind::Tip, ThemeKind::DarkModern) => {
                    ("TIP", RgbaColor::rgb(0x3FB950), RgbaColor::rgba(0x3FB95018))
                }
                (AlertKind::Tip, ThemeKind::LightModern) => {
                    ("TIP", RgbaColor::rgb(0x1A7F37), RgbaColor::rgba(0x1A7F3712))
                }
                (AlertKind::Important, ThemeKind::DarkModern) => (
                    "IMPORTANT",
                    RgbaColor::rgb(0xA371F7),
                    RgbaColor::rgba(0xA371F718),
                ),
                (AlertKind::Important, ThemeKind::LightModern) => (
                    "IMPORTANT",
                    RgbaColor::rgb(0x8250DF),
                    RgbaColor::rgba(0x8250DF12),
                ),
                (AlertKind::Warning, ThemeKind::DarkModern) => (
                    "WARNING",
                    RgbaColor::rgb(0xD29922),
                    RgbaColor::rgba(0xD299221A),
                ),
                (AlertKind::Warning, ThemeKind::LightModern) => (
                    "WARNING",
                    RgbaColor::rgb(0x9A6700),
                    RgbaColor::rgba(0x9A670012),
                ),
                (AlertKind::Caution, ThemeKind::DarkModern) => (
                    "CAUTION",
                    RgbaColor::rgb(0xF85149),
                    RgbaColor::rgba(0xF851491A),
                ),
                (AlertKind::Caution, ThemeKind::LightModern) => (
                    "CAUTION",
                    RgbaColor::rgb(0xCF222E),
                    RgbaColor::rgba(0xCF222E12),
                ),
            };
            let mut card = div()
                .w_full()
                .px_4()
                .py_3()
                .rounded(px(6.0))
                .bg(c(tint))
                .border_l(px(3.5))
                .border_color(c(accent))
                .flex()
                .flex_col()
                .gap_2()
                .child(
                    div()
                        .text_size(px(11.5))
                        .font_weight(FontWeight::BOLD)
                        .text_color(c(accent))
                        .child(label),
                );
            for b in blocks {
                card = card.child(render_md_block(
                    b,
                    t,
                    base_dir,
                    list_depth,
                    code_idx,
                    diagram_cache,
                    cx,
                ));
            }
            card.into_any_element()
        }
        Block::List {
            ordered_start,
            items,
        } => {
            let mut list = div()
                .pl(px(if list_depth == 0 { 10.0 } else { 18.0 }))
                .flex()
                .flex_col()
                .gap(px(5.0));
            for (idx, item) in items.iter().enumerate() {
                let marker: AnyElement = match (item.checked, ordered_start) {
                    (Some(true), _) => div()
                        .mt(px(3.0))
                        .w(px(14.0))
                        .h(px(14.0))
                        .rounded(px(3.0))
                        .bg(c(t.added_foreground))
                        .text_color(c(t.editor_background))
                        .text_size(px(10.0))
                        .font_weight(FontWeight::BOLD)
                        .flex()
                        .items_center()
                        .justify_center()
                        .child("✓")
                        .into_any_element(),
                    (Some(false), _) => div()
                        .mt(px(3.0))
                        .w(px(14.0))
                        .h(px(14.0))
                        .rounded(px(3.0))
                        .border_1()
                        .border_color(c(t.description_foreground))
                        .into_any_element(),
                    (None, Some(start)) => div()
                        .min_w(px(20.0))
                        .text_color(c(t.description_foreground))
                        .child(format!("{}.", start + idx as u64))
                        .into_any_element(),
                    (None, None) => {
                        let glyph = match list_depth % 3 {
                            0 => "•",
                            1 => "◦",
                            _ => "▪",
                        };
                        div()
                            .min_w(px(14.0))
                            .text_color(c(t.description_foreground))
                            .child(glyph)
                            .into_any_element()
                    }
                };
                let mut body = div().flex_1().min_w_0().flex().flex_col().gap_1();
                if !item.spans.is_empty() {
                    body = body.child(render_md_inlines(&item.spans, t, link_color, code_bg));
                }
                for child_block in &item.children {
                    body = body.child(render_md_block(
                        child_block,
                        t,
                        base_dir,
                        list_depth + 1,
                        code_idx,
                        diagram_cache,
                        cx,
                    ));
                }
                list = list.child(
                    div()
                        .flex()
                        .items_start()
                        .gap_2()
                        .text_size(px(14.0))
                        .line_height(px(21.5))
                        .child(marker)
                        .child(body),
                );
            }
            list.into_any_element()
        }
        Block::Table {
            alignments,
            headers,
            rows,
        } => {
            let align_cell = |col_idx: usize, el: gpui::Div| match alignments
                .get(col_idx)
                .copied()
                .unwrap_or(ColumnAlign::None)
            {
                ColumnAlign::Center => el.flex().justify_center(),
                ColumnAlign::Right => el.flex().justify_end(),
                ColumnAlign::None | ColumnAlign::Left => el,
            };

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
            for (c_idx, cell) in headers.iter().enumerate() {
                let mut cell_div = align_cell(
                    c_idx,
                    div()
                        .flex_1()
                        .min_w(px(80.0))
                        .px_3()
                        .py(px(6.0))
                        .text_size(px(13.0)),
                );
                if c_idx > 0 {
                    cell_div = cell_div.border_l_1().border_color(c(t.border));
                }
                head_row = head_row
                    .child(cell_div.child(render_md_inlines(cell, t, link_color, code_bg)));
            }
            tbl = tbl.child(head_row);

            for (r_idx, row) in rows.iter().take(120).enumerate() {
                let mut r_el = div()
                    .w_full()
                    .flex()
                    .when(r_idx + 1 < rows.len().min(120), |el| {
                        el.border_b_1().border_color(c(t.border))
                    })
                    .bg(c(if r_idx % 2 == 1 {
                        t.editor_line_highlight
                    } else {
                        t.editor_background
                    }));
                for (c_idx, cell) in row.iter().enumerate() {
                    let mut cell_div = align_cell(
                        c_idx,
                        div()
                            .flex_1()
                            .min_w(px(80.0))
                            .px_3()
                            .py(px(5.0))
                            .text_size(px(13.0)),
                    );
                    if c_idx > 0 {
                        cell_div = cell_div.border_l_1().border_color(c(t.border));
                    }
                    r_el = r_el
                        .child(cell_div.child(render_md_inlines(cell, t, link_color, code_bg)));
                }
                tbl = tbl.child(r_el);
            }
            tbl.into_any_element()
        }
        Block::HtmlImage {
            src,
            alt,
            width,
            centered,
        } => {
            let resolved = if !src.starts_with("http://") && !src.starts_with("https://") {
                let candidate = base_dir
                    .map(|d| d.join(src))
                    .unwrap_or_else(|| PathBuf::from(src));
                candidate.is_file().then_some(candidate)
            } else {
                None
            };
            let mut wrap = div().w_full().my_1().flex().flex_col();
            if *centered {
                wrap = wrap.items_center();
            }
            if let Some(img_path) = resolved {
                let mut image_el = img(img_path)
                    .max_w_full()
                    .max_h(px(360.0))
                    .rounded(px(6.0))
                    .object_fit(ObjectFit::Contain);
                if let Some(w) = width {
                    image_el = image_el.w(px((*w).min(800) as f32));
                }
                wrap = wrap.child(image_el);
                if !alt.is_empty() {
                    wrap = wrap.child(
                        div()
                            .pt_1()
                            .text_size(px(12.0))
                            .text_color(c(t.description_foreground))
                            .child(alt.clone()),
                    );
                }
            } else {
                let label = if alt.is_empty() {
                    format!("[IMG: {src}]")
                } else {
                    format!("[IMG: {alt}]")
                };
                wrap = wrap.child(
                    div()
                        .px_3()
                        .py_1()
                        .rounded(px(4.0))
                        .bg(c(code_bg))
                        .border_1()
                        .border_color(c(t.border))
                        .text_size(px(12.0))
                        .text_color(c(t.description_foreground))
                        .child(label),
                );
            }
            wrap.into_any_element()
        }
        Block::Details { summary, blocks } => {
            let mut card = div()
                .w_full()
                .px_3()
                .py_2()
                .rounded(px(6.0))
                .bg(c(t.side_bar_background))
                .border_1()
                .border_color(c(t.border))
                .flex()
                .flex_col()
                .gap_2()
                .child(
                    div()
                        .text_size(px(13.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(c(t.tab_active_foreground))
                        .child(format!("▾ {summary}")),
                );
            for b in blocks {
                card = card.child(div().pl_3().child(render_md_block(
                    b,
                    t,
                    base_dir,
                    list_depth,
                    code_idx,
                    diagram_cache,
                    cx,
                )));
            }
            card.into_any_element()
        }
        Block::ThematicBreak => div()
            .my_2()
            .h(px(1.0))
            .w_full()
            .bg(c(t.border))
            .into_any_element(),
    }
}

fn shields_badge_color(spec: Option<&str>) -> RgbaColor {
    let Some(raw) = spec else {
        return RgbaColor::rgb(0x007EC6);
    };
    let lower = raw.trim().trim_start_matches('#').to_ascii_lowercase();
    match lower.as_str() {
        "brightgreen" | "success" => RgbaColor::rgb(0x44CC11),
        "green" => RgbaColor::rgb(0x3FB950),
        "yellowgreen" => RgbaColor::rgb(0xA4A61D),
        "yellow" => RgbaColor::rgb(0xDFB317),
        "orange" | "important" => RgbaColor::rgb(0xFE7D37),
        "red" | "critical" => RgbaColor::rgb(0xE05D44),
        "blue" | "informational" => RgbaColor::rgb(0x007EC6),
        "lightgrey" | "lightgray" | "inactive" => RgbaColor::rgb(0x9F9F9F),
        "purple" | "blueviolet" => RgbaColor::rgb(0x8A2BE2),
        "ff69b4" | "pink" => RgbaColor::rgb(0xFF69B4),
        hex if hex.len() == 6 => u32::from_str_radix(hex, 16)
            .map(RgbaColor::rgb)
            .unwrap_or_else(|_| RgbaColor::rgb(0x007EC6)),
        _ => RgbaColor::rgb(0x007EC6),
    }
}

fn render_badge_pill(label: &str, message: &str, color: Option<&str>) -> AnyElement {
    let accent = shields_badge_color(color);
    let left_bg = RgbaColor::rgb(0x4B5563);
    let white = RgbaColor::rgb(0xFFFFFF);
    let mut pill = div()
        .rounded(px(4.0))
        .overflow_hidden()
        .flex()
        .items_center()
        .text_size(px(11.0))
        .line_height(px(16.0))
        .font_weight(FontWeight::SEMIBOLD);
    if !label.is_empty() {
        pill = pill.child(
            div()
                .px(px(7.0))
                .py(px(2.0))
                .bg(c(left_bg))
                .text_color(c(white))
                .child(label.to_owned()),
        );
    }
    if !message.is_empty() {
        pill = pill.child(
            div()
                .px(px(7.0))
                .py(px(2.0))
                .bg(c(accent))
                .text_color(c(white))
                .child(message.to_owned()),
        );
    } else if label.is_empty() {
        pill = pill.child(
            div()
                .px(px(7.0))
                .py(px(2.0))
                .bg(c(accent))
                .text_color(c(white))
                .child("badge"),
        );
    }
    pill.into_any_element()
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
            Inline::BoldItalic(s) => {
                text.push_str(s);
                let end = text.len();
                if end > start {
                    highlights.push((
                        start..end,
                        HighlightStyle {
                            font_weight: Some(FontWeight::BOLD),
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
            Inline::Image { alt, url } => {
                let chip = if alt.is_empty() {
                    format!(" [IMG: {url}] ")
                } else {
                    format!(" [IMG: {alt}] ")
                };
                text.push_str(&chip);
                let end = text.len();
                if end > start {
                    highlights.push((
                        start..end,
                        HighlightStyle {
                            color: Some(hsla_color(t.description_foreground)),
                            background_color: Some(hsla_color(code_bg)),
                            ..Default::default()
                        },
                    ));
                }
            }
            Inline::Kbd(s) => {
                text.push(' ');
                text.push_str(s);
                text.push(' ');
                let end = text.len();
                if end > start {
                    highlights.push((
                        start..end,
                        HighlightStyle {
                            font_weight: Some(FontWeight::SEMIBOLD),
                            color: Some(hsla_color(t.tab_active_foreground)),
                            background_color: Some(hsla_color(t.side_bar_background)),
                            ..Default::default()
                        },
                    ));
                }
            }
            Inline::Badge {
                label,
                message,
                color,
                ..
            } => {
                let accent = shields_badge_color(color.as_deref());
                let chip = if message.is_empty() {
                    format!(" {label} ")
                } else {
                    format!(" {label}: {message} ")
                };
                text.push_str(&chip);
                let end = text.len();
                if end > start {
                    highlights.push((
                        start..end,
                        HighlightStyle {
                            font_weight: Some(FontWeight::SEMIBOLD),
                            color: Some(hsla_color(RgbaColor::rgb(0xFFFFFF))),
                            background_color: Some(hsla_color(accent)),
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
// 1b. Pure-Rust Mermaid Diagram Renderer (`mermaid-rs-renderer` -> GPUI SVG)
// ---------------------------------------------------------------------------

const MAX_MERMAID_SOURCE_BYTES: usize = 512 * 1024;

fn hash_mermaid_source(src: &str) -> u64 {
    let mut h = DefaultHasher::new();
    src.hash(&mut h);
    h.finish()
}

pub(crate) fn render_mermaid_to_image(source: &str, theme_kind: ThemeKind) -> MermaidRenderResult {
    let trimmed = source.trim();
    if trimmed.is_empty() {
        return Err("Empty Mermaid diagram".to_owned());
    }
    if trimmed.len() > MAX_MERMAID_SOURCE_BYTES {
        return Err(format!(
            "Mermaid source exceeds {} KiB limit",
            MAX_MERMAID_SOURCE_BYTES / 1024
        ));
    }
    let parsed = mermaid_rs_renderer::parse_mermaid(trimmed)
        .map_err(|e| format!("Mermaid parse error: {e}"))?;
    let mut theme = match theme_kind {
        ThemeKind::DarkModern => {
            let mut dark = mermaid_rs_renderer::Theme::dark();
            dark.background = "#181818".to_owned();
            dark
        }
        ThemeKind::LightModern => mermaid_rs_renderer::Theme::modern(),
    };
    theme.font_size = 14.0;
    let config = mermaid_rs_renderer::LayoutConfig::default();
    let layout = mermaid_rs_renderer::compute_layout(&parsed.graph, &theme, &config);
    let svg = mermaid_rs_renderer::render_svg(&layout, &theme, &config);
    let image = Arc::new(Image::from_bytes(ImageFormat::Svg, svg.as_bytes().to_vec()));
    Ok((image, svg))
}

fn render_inline_mermaid_card(
    code: &str,
    cid: usize,
    t: DreamTheme,
    code_bg: RgbaColor,
    diagram_cache: &mut HashMap<(u64, ThemeKind), MermaidRenderResult>,
    cx: &mut Context<DreamApp>,
) -> AnyElement {
    let key = (hash_mermaid_source(code), t.kind);
    let result = diagram_cache
        .entry(key)
        .or_insert_with(|| render_mermaid_to_image(code, t.kind))
        .clone();

    let source_to_copy = code.to_owned();
    let svg_to_copy = result.as_ref().ok().map(|(_, s)| s.clone());

    let mut header_actions = div().flex().items_center().gap_2().child(
        div()
            .id(("md-mermaid-copy-src", cid))
            .role(Role::Button)
            .aria_label("Copy Mermaid Source")
            .px_2()
            .py(px(1.0))
            .rounded(px(3.0))
            .hover(|s| {
                s.bg(c(t.list_hover_background))
                    .text_color(c(t.editor_foreground))
            })
            .cursor_pointer()
            .on_click(cx.listener(move |this, _, _, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(source_to_copy.clone()));
                this.show_toast("Copied Mermaid source".to_owned(), false);
                cx.notify();
            }))
            .child("Copy Source"),
    );

    if let Some(svg_markup) = svg_to_copy {
        header_actions = header_actions.child(
            div()
                .id(("md-mermaid-copy-svg", cid))
                .role(Role::Button)
                .aria_label("Copy Mermaid SVG")
                .px_2()
                .py(px(1.0))
                .rounded(px(3.0))
                .hover(|s| {
                    s.bg(c(t.list_hover_background))
                        .text_color(c(t.editor_foreground))
                })
                .cursor_pointer()
                .on_click(cx.listener(move |this, _, _, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(svg_markup.clone()));
                    this.show_toast("Copied Mermaid SVG".to_owned(), false);
                    cx.notify();
                }))
                .child("Copy SVG"),
        );
    }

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
                .py(px(5.0))
                .bg(c(t.side_bar_background))
                .border_b_1()
                .border_color(c(t.border))
                .flex()
                .items_center()
                .justify_between()
                .text_size(px(11.0))
                .text_color(c(t.description_foreground))
                .child(div().font_weight(FontWeight::SEMIBOLD).child("mermaid"))
                .child(header_actions),
        );

    match result {
        Ok((svg_img, _)) => card
            .child(
                div()
                    .w_full()
                    .p_4()
                    .flex()
                    .justify_center()
                    .items_center()
                    .child(
                        img(svg_img)
                            .max_w_full()
                            .max_h(px(520.0))
                            .object_fit(ObjectFit::Contain),
                    ),
            )
            .into_any_element(),
        Err(err) => card
            .child(
                div()
                    .p_3()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .text_size(px(12.0))
                            .text_color(c(t.warning_foreground))
                            .child(err),
                    )
                    .child(
                        div()
                            .font_family("monospace")
                            .text_size(px(12.5))
                            .text_color(c(t.description_foreground))
                            .child(code.to_owned()),
                    ),
            )
            .into_any_element(),
    }
}

fn render_mermaid_reader(
    app: &mut DreamApp,
    buffer_id: BufferId,
    t: DreamTheme,
    cx: &mut Context<DreamApp>,
) -> AnyElement {
    let rev = app
        .workbench
        .kernel
        .buffer_info(buffer_id)
        .ok()
        .map_or(0, |i| i.rev.0);

    let (result, scroll_handle, zoom_pct) = {
        let needs_rerender = app
            .reader_state_mut(buffer_id)
            .cached_mermaid
            .as_ref()
            .is_none_or(|(cached_rev, cached_theme, _)| {
                *cached_rev != rev || *cached_theme != t.kind
            });
        if needs_rerender {
            let raw = read_text_preview(app, buffer_id, MAX_MERMAID_SOURCE_BYTES);
            let rendered = render_mermaid_to_image(&raw, t.kind);
            app.reader_state_mut(buffer_id).cached_mermaid = Some((rev, t.kind, rendered));
        }
        let st = app.reader_state_mut(buffer_id);
        let (_, _, res) = st.cached_mermaid.as_ref().expect("populated above");
        (
            res.clone(),
            st.scroll_handle.clone(),
            st.image_zoom_pct.clamp(25, 400),
        )
    };

    let svg_to_copy = result.as_ref().ok().map(|(_, s)| s.clone());

    let mut toolbar_right = div()
        .flex()
        .items_center()
        .gap_1()
        .child(
            div()
                .id("mermaid-zoom-out")
                .role(Role::Button)
                .aria_label("Zoom Out")
                .px_2()
                .py(px(2.0))
                .rounded(px(4.0))
                .hover(|s| {
                    s.bg(c(t.list_hover_background))
                        .text_color(c(t.editor_foreground))
                })
                .cursor_pointer()
                .on_click(cx.listener(move |this, _, _, cx| {
                    let st = this.reader_state_mut(buffer_id);
                    st.image_zoom_pct = st.image_zoom_pct.saturating_sub(25).max(25);
                    cx.notify();
                }))
                .child("−"),
        )
        .child(
            div()
                .id("mermaid-zoom-reset")
                .role(Role::Button)
                .aria_label("Reset Zoom")
                .px_2()
                .py(px(2.0))
                .rounded(px(4.0))
                .hover(|s| {
                    s.bg(c(t.list_hover_background))
                        .text_color(c(t.editor_foreground))
                })
                .cursor_pointer()
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.reader_state_mut(buffer_id).image_zoom_pct = 100;
                    cx.notify();
                }))
                .child(format!("{zoom_pct}%")),
        )
        .child(
            div()
                .id("mermaid-zoom-in")
                .role(Role::Button)
                .aria_label("Zoom In")
                .px_2()
                .py(px(2.0))
                .rounded(px(4.0))
                .hover(|s| {
                    s.bg(c(t.list_hover_background))
                        .text_color(c(t.editor_foreground))
                })
                .cursor_pointer()
                .on_click(cx.listener(move |this, _, _, cx| {
                    let st = this.reader_state_mut(buffer_id);
                    st.image_zoom_pct = (st.image_zoom_pct + 25).min(400);
                    cx.notify();
                }))
                .child("+"),
        );

    if let Some(svg_markup) = svg_to_copy {
        toolbar_right = toolbar_right.child(
            div()
                .id("mermaid-copy-svg")
                .role(Role::Button)
                .aria_label("Copy SVG")
                .ml_2()
                .px_2()
                .py(px(2.0))
                .rounded(px(4.0))
                .hover(|s| {
                    s.bg(c(t.list_hover_background))
                        .text_color(c(t.editor_foreground))
                })
                .cursor_pointer()
                .on_click(cx.listener(move |this, _, _, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(svg_markup.clone()));
                    this.show_toast("Copied Mermaid SVG".to_owned(), false);
                    cx.notify();
                }))
                .child("Copy SVG"),
        );
    }

    let body: AnyElement = match result {
        Ok((svg_img, _)) => {
            let max_dim = 680.0 * (zoom_pct as f32 / 100.0);
            div()
                .id("mermaid-reader-pane")
                .flex_1()
                .min_w_0()
                .min_h_0()
                .h_full()
                .overflow_y_scroll()
                .track_scroll(&scroll_handle)
                .p_6()
                .flex()
                .justify_center()
                .items_start()
                .child(
                    img(svg_img)
                        .max_w(px(max_dim))
                        .max_h(px(max_dim))
                        .object_fit(ObjectFit::Contain),
                )
                .into_any_element()
        }
        Err(err) => div()
            .flex_1()
            .p_6()
            .flex()
            .items_start()
            .justify_center()
            .child(
                div()
                    .max_w(px(640.0))
                    .p_4()
                    .rounded(px(6.0))
                    .bg(c(t.quick_input_background))
                    .border_1()
                    .border_color(c(t.warning_foreground))
                    .text_size(px(13.0))
                    .text_color(c(t.warning_foreground))
                    .child(err),
            )
            .into_any_element(),
    };

    div()
        .id("mermaid-reader-wrapper")
        .role(Role::Document)
        .aria_label("Mermaid Diagram Preview")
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
                .child("Mermaid Diagram · Pure-Rust SVG")
                .child(toolbar_right),
        )
        .child(body)
        .into_any_element()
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_mermaid_flowchart_and_sequence_svg_for_dark_and_light_themes() {
        assert_eq!(
            detect_reader_kind(
                Some(Path::new("arch.mmd")),
                "arch.mmd",
                Editability::EditableText
            ),
            Some(ReaderKind::Mermaid)
        );
        assert_eq!(
            detect_reader_kind(
                Some(Path::new("flow.mermaid")),
                "flow.mermaid",
                Editability::EditableText
            ),
            Some(ReaderKind::Mermaid)
        );

        let flowchart = "flowchart LR\n  A[Dream Kernel] --> B[GPUI Desktop]\n  A --> C[SSH TUI]";
        let (dark_img, dark_svg) =
            render_mermaid_to_image(flowchart, ThemeKind::DarkModern).unwrap();
        assert!(dark_svg.contains("<svg"), "expected valid SVG output");
        assert!(dark_svg.contains("Dream Kernel"));
        assert_eq!(dark_img.format(), ImageFormat::Svg);

        let seq = "sequenceDiagram\n  User->>Dream: Open 1GB file\n  Dream-->>User: Ready in 1.3ms";
        let (_light_img, light_svg) =
            render_mermaid_to_image(seq, ThemeKind::LightModern).unwrap();
        assert!(light_svg.contains("<svg"));
        assert!(light_svg.contains("Open 1GB file"));

        assert!(render_mermaid_to_image("   ", ThemeKind::DarkModern).is_err());
    }
}
