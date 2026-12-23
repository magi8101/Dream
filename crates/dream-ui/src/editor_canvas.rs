//! High-throughput 120 Hz GPUI [`Element`] for Dream's text editor canvas.
//!
//! - Uses [`dream_workbench::editor_state::ByteLruCache`] (`16 MiB` byte-bounded) keyed by
//!   [`ShapeCacheKey`] (line content hash + style hash + font/tab/wrap — never buffer-global
//!   `BufferRev`) so editing 1 line preserves ~59/60 cache hits across the viewport.
//! - Applies [`cap_line_for_shaping`] (`8 KiB` UTF-8-safe slice) so minified single-line files
//!   never stall the 8.33 ms frame budget.
//! - Splices non-mutating [`dream_workbench::editor_state::PreeditState`] visually with an
//!   underline `TextRun` without mutating `Kernel`.
//! - Records per-frame `(shape_us, layout_us, paint_us)` into [`dream_workbench::Workbench`].

use crate::app::DreamApp;
use crate::theme_bridge::{c, hsla_color};
use dream_sdk::kernel::{BufferId, LineText, PositionEncoding, TextPosition};
use dream_workbench::editor_state::{FrameSample, ShapeCacheKey, cap_line_for_shaping};
use dream_workbench::syntax::{
    HighlightSpan, LanguageId, LineState, hash_highlight_spans, tokenize_line,
};
use dream_workbench::theme::metrics;
use gpui::{
    App, Bounds, Element, ElementId, ElementInputHandler, Entity, Font, FontWeight,
    GlobalElementId, LayoutId, PaintQuad, Pixels, Point, ShapedLine, SharedString, Style,
    TextAlign, TextRun, UnderlineStyle, Window, fill, point, px, relative, size,
};
use std::sync::Arc;
use std::time::Instant;

/// Width of the right-edge vertical scrollbar track (matches VS Code's 14 px slider track).
pub const SCROLLBAR_WIDTH_PX: f32 = 14.0;
const SCROLLBAR_MIN_THUMB_PX: f32 = 28.0;

/// Computes exact `(thumb_top_px, thumb_height_px)` relative to the editor track top.
///
/// - For exact line counts (`<= 64 MiB` or fully scanned `> 64 MiB` files), computes in `f64`
///   so multi-million-line files never quantize or jump.
/// - For lazily-paged large files (`!line_count_exact`), switches to exact byte-proportional
///   positioning (`byte_pos / byte_len`) so the thumb NEVER shrinks or bounces backwards as
///   background line checkpoints advance!
#[must_use]
pub fn scrollbar_geometry(
    track_h: f32,
    total_lines: usize,
    visible_rows: usize,
    scroll_line: usize,
    byte_pos: usize,
    byte_len: usize,
    line_count_exact: bool,
) -> Option<(f32, f32)> {
    if track_h <= SCROLLBAR_MIN_THUMB_PX {
        return None;
    }
    if line_count_exact {
        if total_lines <= visible_rows {
            return None;
        }
        let track_h_f64 = f64::from(track_h);
        let thumb_h = ((visible_rows as f64 / total_lines.max(1) as f64) * track_h_f64)
            .clamp(f64::from(SCROLLBAR_MIN_THUMB_PX), track_h_f64);
        let max_scroll = total_lines.saturating_sub(visible_rows).max(1) as f64;
        let frac = (scroll_line as f64 / max_scroll).clamp(0.0, 1.0);
        let thumb_top = frac * (track_h_f64 - thumb_h);
        Some((thumb_top as f32, thumb_h as f32))
    } else {
        if byte_len == 0 {
            return None;
        }
        let track_h_f64 = f64::from(track_h);
        let thumb_h = f64::from(SCROLLBAR_MIN_THUMB_PX).min(track_h_f64);
        let frac = (byte_pos as f64 / byte_len as f64).clamp(0.0, 1.0);
        let thumb_top = frac * (track_h_f64 - thumb_h);
        Some((thumb_top as f32, thumb_h as f32))
    }
}

/// Cached per-row paint geometry retained on [`DreamApp`] for exact mouse hit-testing.
#[derive(Clone)]
pub struct PaintedLineLayout {
    pub line_idx: usize,
    pub byte_start: usize,
    pub byte_end: usize,
    /// Byte offset inside the raw line where the shaped slice begins (for >8 KiB lines).
    pub slice_offset_in_line: usize,
    /// Visual splice range of active IME preedit inside `shaped.text`, if any.
    pub preedit_visual_range: Option<std::ops::Range<usize>>,
    pub origin: Point<Pixels>,
    pub line_height: Pixels,
    pub shaped: Arc<ShapedLine>,
}

impl PaintedLineLayout {
    /// Converts an editor-local X coordinate into a true document byte offset (accounting for
    /// 8 KiB horizontal slice offsets and non-mutating IME preedit visual splice).
    #[must_use]
    pub fn byte_offset_for_x(&self, local_x: Pixels) -> usize {
        let visual_idx = self.shaped.closest_index_for_x(local_x);
        let adjusted_in_slice = if let Some(ref pre) = self.preedit_visual_range {
            if visual_idx <= pre.start {
                visual_idx
            } else if visual_idx <= pre.end {
                pre.start
            } else {
                visual_idx - (pre.end - pre.start)
            }
        } else {
            visual_idx
        };
        let doc_byte = self
            .byte_start
            .saturating_add(self.slice_offset_in_line)
            .saturating_add(adjusted_in_slice);
        doc_byte.min(self.byte_end)
    }
}

/// Custom GPUI [`Element`] that shapes and paints only the visible viewport rows.
pub struct EditorCanvasElement {
    pub app: Entity<DreamApp>,
    /// When `Some((buf_id, scroll_line))`, paints a secondary split editor pane for `buf_id`
    /// without overwriting primary IME input handling or hit-test layout state.
    pub secondary: Option<(BufferId, usize)>,
}

pub struct EditorPrepaintState {
    gutter_width: Pixels,
    line_height: Pixels,
    visible_rows: usize,
    first_visible_byte: usize,
    bg_quads: Vec<PaintQuad>,
    gutter_lines: Vec<(Point<Pixels>, ShapedLine)>,
    text_lines: Vec<(Point<Pixels>, Arc<ShapedLine>)>,
    caret_quads: Vec<PaintQuad>,
    scrollbar_quads: Vec<PaintQuad>,
    painted_layouts: Vec<PaintedLineLayout>,
    shape_us: u64,
    layout_us: u64,
}

impl Element for EditorCanvasElement {
    type RequestLayoutState = ();
    type PrepaintState = EditorPrepaintState;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&gpui::InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let mut style = Style::default();
        style.size.width = relative(1.0).into();
        style.size.height = relative(1.0).into();
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let prepaint_start = Instant::now();
        let mut shape_ns: u128 = 0;

        let font_size_f32;
        let line_height_f32;
        let theme;
        let scroll_line;
        let scroll_x_px;
        let selections;
        let preedit;
        let visible_lines;
        let first_visible_byte_start;
        let active_line_idx;
        let total_line_count;
        let total_byte_len;
        let line_count_exact;
        let is_focused;
        let is_dragging_scrollbar;
        let is_hovering_scrollbar;
        let find_query: String;
        let find_active_offset: Option<usize>;
        let bracket_pair: Option<(usize, usize)>;
        let target_buffer_id: Option<BufferId>;
        let hovered_line_idx: Option<usize>;
        let buffer_diagnostics: Vec<dream_workbench::lsp_host::DiagnosticEntry>;
        let cached_find_lines: Vec<usize>;
        let show_overview_ruler: bool;

        {
            let app = self.app.read(cx);
            theme = app.workbench.theme;
            font_size_f32 = app.workbench.layout.editor_font_size;
            line_height_f32 = app.workbench.layout.line_height_px();
            show_overview_ruler = app.workbench.settings.show_overview_ruler;
            hovered_line_idx = if self.secondary.is_none() {
                app.hovered_editor_line
            } else {
                None
            };
            cached_find_lines = if self.secondary.is_none() && app.workbench.find.visible {
                app.workbench.find.cached_match_lines.clone()
            } else {
                Vec::new()
            };
            if let Some((sec_buf, sec_scroll)) = self.secondary {
                target_buffer_id = Some(sec_buf);
                is_focused = false;
                is_dragging_scrollbar = false;
                is_hovering_scrollbar = false;
                find_query = String::new();
                find_active_offset = None;
                scroll_x_px = 0.0;
                selections = Vec::new();
                preedit = None;
                bracket_pair = None;
                let visible_count =
                    ((f32::from(bounds.size.height) / line_height_f32).ceil() as usize).max(1) + 2;
                if let Ok(info) = app.workbench.kernel.buffer_info(sec_buf) {
                    total_line_count = info.line_count.max(1);
                    total_byte_len = info.byte_len;
                    line_count_exact = info.line_count_exact;
                } else {
                    total_line_count = 1;
                    total_byte_len = 0;
                    line_count_exact = true;
                }
                let mut requested_scroll = sec_scroll.min(total_line_count.saturating_sub(1));
                let mut fetched = app
                    .workbench
                    .kernel
                    .read_lines(sec_buf, None, requested_scroll, visible_count)
                    .unwrap_or_default();
                if fetched.is_empty() && requested_scroll > 0 && total_line_count > 0 {
                    requested_scroll = total_line_count.saturating_sub(1);
                    fetched = app
                        .workbench
                        .kernel
                        .read_lines(sec_buf, None, requested_scroll, visible_count)
                        .unwrap_or_default();
                }
                scroll_line = requested_scroll;
                visible_lines = fetched;
                first_visible_byte_start = app
                    .workbench
                    .kernel
                    .pos_to_byte(
                        sec_buf,
                        TextPosition {
                            line: scroll_line as u32,
                            col: 0,
                        },
                        PositionEncoding::Utf8Bytes,
                    )
                    .unwrap_or(0);
                active_line_idx = usize::MAX;
            } else {
                is_focused = app.focus_handle.is_focused(window)
                    && app.workbench.layout.focus == dream_workbench::layout::FocusTarget::Editor;
                is_dragging_scrollbar = app.is_dragging_scrollbar();
                is_hovering_scrollbar = app.is_hovering_scrollbar();
                if app.workbench.find.visible && !app.workbench.find.query.is_empty() {
                    find_query = app.workbench.find.query.clone();
                    find_active_offset = app.workbench.find.last_match_offset;
                } else {
                    find_query = String::new();
                    find_active_offset = None;
                }

                if let Some(tab) = app.workbench.active_tab() {
                    target_buffer_id = Some(tab.buffer_id);
                    scroll_x_px = tab.view.scroll_x_px;
                    selections = tab.view.selections.clone();
                    preedit = tab.view.preedit.clone();
                    let visible_count =
                        ((f32::from(bounds.size.height) / line_height_f32).ceil() as usize).max(1)
                            + 2;
                    let mut requested_scroll = tab.view.scroll_line;
                    let mut fetched = app
                        .workbench
                        .read_active_viewport(requested_scroll, visible_count);
                    if let Ok(info) = app.workbench.kernel.buffer_info(tab.buffer_id) {
                        total_line_count = info.line_count.max(1);
                        total_byte_len = info.byte_len;
                        line_count_exact = info.line_count_exact;
                    } else {
                        total_line_count = 1;
                        total_byte_len = 0;
                        line_count_exact = true;
                    }
                    // If scrolled past true EOF (e.g., wheeling past EOF on a paged file),
                    // clamp cleanly to the last visible page so the viewport never flashes blank.
                    if fetched.is_empty() && requested_scroll > 0 && total_line_count > 0 {
                        requested_scroll = total_line_count.saturating_sub(1);
                        fetched = app
                            .workbench
                            .read_active_viewport(requested_scroll, visible_count);
                    }
                    scroll_line = requested_scroll;
                    visible_lines = fetched;
                    first_visible_byte_start = app
                        .workbench
                        .kernel
                        .pos_to_byte(
                            tab.buffer_id,
                            TextPosition {
                                line: scroll_line as u32,
                                col: 0,
                            },
                            PositionEncoding::Utf8Bytes,
                        )
                        .unwrap_or(0);
                    let primary = tab.view.primary();
                    active_line_idx = app
                        .workbench
                        .kernel
                        .byte_to_pos(tab.buffer_id, primary.focus, PositionEncoding::Utf8Bytes)
                        .map(|p| p.line as usize)
                        .unwrap_or(0);
                    // Bounded ±8 KiB bracket-match scan around primary caret (O(1) even on 1 GiB files)
                    let win_start = primary.focus.saturating_sub(8 * 1024);
                    let win_end = primary.focus.saturating_add(8 * 1024).min(total_byte_len);
                    bracket_pair = if win_end > win_start {
                        app.workbench
                            .kernel
                            .read_bytes(tab.buffer_id, None, win_start..win_end)
                            .ok()
                            .and_then(|bytes| {
                                dream_workbench::find_matching_bracket_in_window(
                                    &bytes,
                                    win_start,
                                    primary.focus,
                                )
                            })
                    } else {
                        None
                    };
                } else {
                    target_buffer_id = None;
                    scroll_line = 0;
                    scroll_x_px = 0.0;
                    selections = Vec::new();
                    preedit = None;
                    visible_lines = Vec::new();
                    first_visible_byte_start = 0;
                    active_line_idx = 0;
                    total_line_count = 1;
                    total_byte_len = 0;
                    line_count_exact = true;
                    bracket_pair = None;
                }
            }
            buffer_diagnostics = target_buffer_id
                .map(|bid| app.workbench.diagnostics_for_buffer(bid))
                .unwrap_or_default();
        }

        let font_size = px(font_size_f32);
        let line_height = px(line_height_f32);
        let max_visible_line = scroll_line.saturating_add(visible_lines.len()).max(total_line_count);
        let digits = max_visible_line.to_string().len().max(4);
        let gutter_width = px((digits as f32 * (font_size_f32 * 0.65) + 26.0).round());
        let text_left = bounds.left() + gutter_width + px(12.0);
        let text_origin_x = text_left - px(scroll_x_px);

        let font_family_str = if cfg!(target_os = "macos") {
            "Menlo"
        } else if cfg!(windows) {
            "Consolas"
        } else {
            "DejaVu Sans Mono"
        };
        let editor_font = Font {
            family: SharedString::from(font_family_str),
            features: Default::default(),
            fallbacks: None,
            weight: FontWeight::NORMAL,
            style: Default::default(),
        };
        let fg_hsla = hsla_color(theme.editor_foreground);
        let gutter_fg = hsla_color(theme.editor_line_number_foreground);
        let gutter_active_fg = hsla_color(theme.editor_line_number_active_foreground);

        let mut bg_quads = Vec::with_capacity(visible_lines.len() + 8);
        let mut gutter_lines = Vec::with_capacity(visible_lines.len());
        let mut text_lines = Vec::with_capacity(visible_lines.len());
        let mut caret_quads = Vec::with_capacity(selections.len().max(1));
        let mut painted_layouts = Vec::with_capacity(visible_lines.len());

        // Gutter hairline divider
        bg_quads.push(fill(
            Bounds::new(
                point(bounds.left() + gutter_width, bounds.top()),
                size(px(metrics::HAIRLINE_BORDER), bounds.size.height),
            ),
            c(theme.border),
        ));

        // Update shape cache in one mutable borrow of DreamApp
        self.app.update(cx, |app, _cx| {
            let (syntax_lang, mut syntax_state) = target_buffer_id
                .map(|bid| app.workbench.syntax_entry_state_for_viewport(bid, scroll_line))
                .unwrap_or((LanguageId::Plain, LineState::Normal));
            let approx_char_px = (font_size_f32 * 0.6).max(4.0);
            let approx_start_byte = (scroll_x_px / approx_char_px).max(0.0) as usize;
            let mut running_byte = first_visible_byte_start;

            if visible_lines.is_empty() && total_line_count <= 1 && scroll_line == 0 {
                // Ensure an empty untitled buffer still shows gutter line 1 and caret
                let row_y = bounds.top();
                let num_str = SharedString::from(format!("{:>width$}", 1, width = digits));
                let num_run = TextRun {
                    len: num_str.len(),
                    font: editor_font.clone(),
                    color: gutter_active_fg,
                    background_color: None,
                    underline: None,
                    strikethrough: None,
                };
                let shaped_num =
                    window
                        .text_system()
                        .shape_line(num_str, font_size, &[num_run], None);
                gutter_lines.push((point(bounds.left() + px(8.0), row_y), shaped_num));
                caret_quads.push(fill(
                    Bounds::new(
                        point(text_origin_x, row_y),
                        size(px(metrics::CARET_WIDTH), line_height),
                    ),
                    c(theme.editor_caret_foreground),
                ));
            }

            for (row_idx, line) in visible_lines.iter().enumerate() {
                let row_y = bounds.top() + px(row_idx as f32 * line_height_f32);
                if row_y > bounds.bottom() {
                    break;
                }

                let doc_line_idx = scroll_line + row_idx;
                let owned_lossy;
                let line_str: &str = match line {
                    LineText::Utf8(s) => s.as_str(),
                    LineText::Raw(b) => {
                        owned_lossy = String::from_utf8_lossy(b).into_owned();
                        owned_lossy.as_str()
                    }
                    _ => "",
                };
                let line_start = target_buffer_id
                    .and_then(|bid| {
                        app.workbench
                            .kernel
                            .pos_to_byte(
                                bid,
                                TextPosition {
                                    line: doc_line_idx as u32,
                                    col: 0,
                                },
                                PositionEncoding::Utf8Bytes,
                            )
                            .ok()
                    })
                    .unwrap_or(running_byte);
                let clean_text = line_str.trim_end_matches(['\r', '\n']);
                let content_end = line_start.saturating_add(clean_text.len());
                let line_end_raw = target_buffer_id
                    .and_then(|bid| {
                        app.workbench
                            .kernel
                            .pos_to_byte(
                                bid,
                                TextPosition {
                                    line: (doc_line_idx + 1) as u32,
                                    col: 0,
                                },
                                PositionEncoding::Utf8Bytes,
                            )
                            .ok()
                    })
                    .unwrap_or(content_end)
                    .max(content_end);
                running_byte = line_end_raw;

                // Active line highlight (clipped before the 14 px right-edge scrollbar track)
                // with VS Code's crisp top/bottom hairline borders + 2 px left-gutter focus bar.
                if doc_line_idx == active_line_idx {
                    bg_quads.push(fill(
                        Bounds::new(
                            point(bounds.left(), row_y),
                            size(px(2.0), line_height),
                        ),
                        c(theme.focus_border),
                    ));
                    let highlight_w = (bounds.size.width
                        - gutter_width
                        - px(SCROLLBAR_WIDTH_PX + 1.0))
                    .max(px(0.0));
                    let hl_left = bounds.left() + gutter_width + px(1.0);
                    bg_quads.push(fill(
                        Bounds::new(point(hl_left, row_y), size(highlight_w, line_height)),
                        c(theme.editor_line_highlight),
                    ));
                    bg_quads.push(fill(
                        Bounds::new(point(hl_left, row_y), size(highlight_w, px(1.0))),
                        c(theme.border),
                    ));
                    bg_quads.push(fill(
                        Bounds::new(
                            point(hl_left, row_y + line_height - px(1.0)),
                            size(highlight_w, px(1.0)),
                        ),
                        c(theme.border),
                    ));
                } else if hovered_line_idx == Some(doc_line_idx) {
                    let highlight_w = (bounds.size.width
                        - gutter_width
                        - px(SCROLLBAR_WIDTH_PX + 1.0))
                    .max(px(0.0));
                    let hover_bg = match theme.kind {
                        dream_workbench::theme::ThemeKind::DarkModern => {
                            dream_workbench::theme::RgbaColor::rgba(0xFFFFFF09)
                        }
                        dream_workbench::theme::ThemeKind::LightModern => {
                            dream_workbench::theme::RgbaColor::rgba(0x00000006)
                        }
                    };
                    bg_quads.push(fill(
                        Bounds::new(
                            point(bounds.left() + gutter_width + px(1.0), row_y),
                            size(highlight_w, line_height),
                        ),
                        c(hover_bg),
                    ));
                }

                // Line number in gutter (right-aligned)
                let num_str =
                    SharedString::from(format!("{:>width$}", doc_line_idx + 1, width = digits));
                let num_color = if doc_line_idx == active_line_idx
                    || hovered_line_idx == Some(doc_line_idx)
                {
                    gutter_active_fg
                } else {
                    gutter_fg
                };
                let num_run = TextRun {
                    len: num_str.len(),
                    font: editor_font.clone(),
                    color: num_color,
                    background_color: None,
                    underline: None,
                    strikethrough: None,
                };
                let t0 = Instant::now();
                let shaped_num =
                    window
                        .text_system()
                        .shape_line(num_str, font_size, &[num_run], None);
                shape_ns += t0.elapsed().as_nanos();
                gutter_lines.push((point(bounds.left() + px(8.0), row_y), shaped_num));

                // Horizontal 8 KiB slice cap for giant minified lines
                let (sliced, slice_offset) = cap_line_for_shaping(clean_text, approx_start_byte);

                // O(viewport) pure-Rust syntax tokenization with multi-line state carry-over.
                // Tokenize the capped slice (or full clean_text when <= 8 KiB) so minified
                // 50 MB single-line files never stall the 120 Hz frame budget.
                let sliced_spans: Vec<HighlightSpan> = if syntax_lang == LanguageId::Plain {
                    Vec::new()
                } else if slice_offset == 0 && sliced.len() == clean_text.len() {
                    let (spans, next_st) = tokenize_line(syntax_lang, clean_text, syntax_state);
                    syntax_state = next_st;
                    spans
                } else {
                    let (spans, next_st) = tokenize_line(syntax_lang, sliced, syntax_state);
                    syntax_state = next_st;
                    spans
                };
                let line_style_hash =
                    hash_highlight_spans(theme.kind, syntax_lang, &sliced_spans);

                // Check if active IME preedit lands on this line (non-mutating visual splice)
                let preedit_on_line = preedit.as_ref().and_then(|pre| {
                    if pre.anchor_byte >= line_start && pre.anchor_byte <= content_end {
                        let rel = pre.anchor_byte - line_start;
                        if rel >= slice_offset && rel <= slice_offset + sliced.len() {
                            return Some((rel - slice_offset, pre));
                        }
                    }
                    None
                });

                let (shaped_line, preedit_visual_range) = if let Some((ins_at, pre)) = preedit_on_line
                {
                    let mut composed = String::with_capacity(sliced.len() + pre.text.len());
                    composed.push_str(&sliced[..ins_at]);
                    composed.push_str(&pre.text);
                    composed.push_str(&sliced[ins_at..]);
                    let pre_range = ins_at..(ins_at + pre.text.len());
                    let mut runs = Vec::with_capacity(3);
                    if pre_range.start > 0 {
                        runs.push(TextRun {
                            len: pre_range.start,
                            font: editor_font.clone(),
                            color: fg_hsla,
                            background_color: None,
                            underline: None,
                            strikethrough: None,
                        });
                    }
                    runs.push(TextRun {
                        len: pre.text.len(),
                        font: editor_font.clone(),
                        color: fg_hsla,
                        background_color: None,
                        underline: Some(UnderlineStyle {
                            color: Some(hsla_color(theme.focus_border)),
                            thickness: px(1.5),
                            wavy: false,
                        }),
                        strikethrough: None,
                    });
                    let tail = composed.len() - pre_range.end;
                    if tail > 0 {
                        runs.push(TextRun {
                            len: tail,
                            font: editor_font.clone(),
                            color: fg_hsla,
                            background_color: None,
                            underline: None,
                            strikethrough: None,
                        });
                    }
                    let t0 = Instant::now();
                    let shaped = Arc::new(window.text_system().shape_line(
                        SharedString::from(composed),
                        font_size,
                        &runs,
                        None,
                    ));
                    shape_ns += t0.elapsed().as_nanos();
                    (shaped, Some(pre_range))
                } else {
                    // Content-hashed byte-bounded LRU cache lookup (NEVER keyed by BufferRev!)
                    // `line_style_hash` incorporates theme, language, and multi-line-derived spans
                    // so editing a block comment/raw string above automatically misses the cache.
                    let key = ShapeCacheKey::for_line(
                        sliced.as_bytes(),
                        line_style_hash,
                        font_family_str,
                        font_size_f32,
                        "",
                        4,
                        None,
                    );
                    let shaped = if let Some(cached) = app.shape_cache.get(&key) {
                        Arc::clone(cached)
                    } else {
                        let shared = SharedString::from(sliced.to_owned());
                        let runs: Vec<TextRun> = if shared.is_empty() {
                            Vec::new()
                        } else if sliced_spans.is_empty() {
                            vec![TextRun {
                                len: shared.len(),
                                font: editor_font.clone(),
                                color: fg_hsla,
                                background_color: None,
                                underline: None,
                                strikethrough: None,
                            }]
                        } else {
                            let mut out = Vec::with_capacity(sliced_spans.len());
                            let mut cursor = 0usize;
                            for sp in &sliced_spans {
                                if sp.start > cursor {
                                    out.push(TextRun {
                                        len: sp.start - cursor,
                                        font: editor_font.clone(),
                                        color: fg_hsla,
                                        background_color: None,
                                        underline: None,
                                        strikethrough: None,
                                    });
                                }
                                let seg_len = sp.end.saturating_sub(sp.start);
                                if seg_len > 0 {
                                    out.push(TextRun {
                                        len: seg_len,
                                        font: editor_font.clone(),
                                        color: hsla_color(sp.kind.color(&theme)),
                                        background_color: None,
                                        underline: None,
                                        strikethrough: None,
                                    });
                                }
                                cursor = sp.end;
                            }
                            if cursor < shared.len() {
                                out.push(TextRun {
                                    len: shared.len() - cursor,
                                    font: editor_font.clone(),
                                    color: fg_hsla,
                                    background_color: None,
                                    underline: None,
                                    strikethrough: None,
                                });
                            }
                            out
                        };
                        let t0 = Instant::now();
                        let new_shaped = Arc::new(if runs.is_empty() {
                            window.text_system().shape_line(shared, font_size, &[], None)
                        } else {
                            window
                                .text_system()
                                .shape_line(shared, font_size, &runs, None)
                        });
                        shape_ns += t0.elapsed().as_nanos();
                        // Estimate heap bytes: string + ~24 bytes per glyph + layout struct
                        let est_bytes = sliced.len().saturating_mul(28).saturating_add(192);
                        app.shape_cache
                            .insert(key, Arc::clone(&new_shaped), est_bytes);
                        new_shaped
                    };
                    (shaped, None)
                };

                // Helper to map a document byte offset on this line into visual byte index
                let doc_to_visual = |doc_byte: usize| -> usize {
                    let clamped = doc_byte.clamp(line_start + slice_offset, content_end);
                    let in_slice = (clamped - (line_start + slice_offset)).min(sliced.len());
                    if let Some(ref pre) = preedit_visual_range {
                        if in_slice > pre.start {
                            in_slice + (pre.end - pre.start)
                        } else {
                            in_slice
                        }
                    } else {
                        in_slice
                    }
                };

                // Live Find-match highlighting on visible lines (O(viewport), zero full-buffer alloc)
                if !find_query.is_empty() && sliced.len() >= find_query.len() {
                    let match_bg = match theme.kind {
                        dream_workbench::theme::ThemeKind::DarkModern => {
                            dream_workbench::theme::RgbaColor::rgba(0xEA5C0055)
                        }
                        dream_workbench::theme::ThemeKind::LightModern => {
                            dream_workbench::theme::RgbaColor::rgba(0xEA5C0033)
                        }
                    };
                    let active_match_bg = match theme.kind {
                        dream_workbench::theme::ThemeKind::DarkModern => {
                            dream_workbench::theme::RgbaColor::rgba(0xF8A54B88)
                        }
                        dream_workbench::theme::ThemeKind::LightModern => {
                            dream_workbench::theme::RgbaColor::rgba(0xE8820066)
                        }
                    };
                    let mut scan_from = 0usize;
                    while let Some(rel) = sliced[scan_from..].find(&find_query) {
                        let abs_in_slice = scan_from + rel;
                        let doc_off = line_start + slice_offset + abs_in_slice;
                        let doc_end = doc_off + find_query.len();
                        let x0 = text_origin_x + shaped_line.x_for_index(doc_to_visual(doc_off));
                        let x1 = text_origin_x + shaped_line.x_for_index(doc_to_visual(doc_end));
                        if x1 > x0 {
                            let is_cur = find_active_offset == Some(doc_off);
                            bg_quads.push(fill(
                                Bounds::new(point(x0, row_y), size(x1 - x0, line_height)),
                                c(if is_cur { active_match_bg } else { match_bg }),
                            ));
                        }
                        scan_from = abs_in_slice + find_query.len().max(1);
                    }
                }

                // Matching bracket pair highlight (`()`, `[]`, `{}`)
                if let Some((b_open, b_close)) = bracket_pair {
                    let bracket_bg = match theme.kind {
                        dream_workbench::theme::ThemeKind::DarkModern => {
                            dream_workbench::theme::RgbaColor::rgba(0x0078D455)
                        }
                        dream_workbench::theme::ThemeKind::LightModern => {
                            dream_workbench::theme::RgbaColor::rgba(0x005FB833)
                        }
                    };
                    for b_off in [b_open, b_close] {
                        if b_off >= line_start + slice_offset && b_off < content_end {
                            let x0 = text_origin_x + shaped_line.x_for_index(doc_to_visual(b_off));
                            let x1 = text_origin_x
                                + shaped_line.x_for_index(doc_to_visual(b_off + 1));
                            if x1 > x0 {
                                bg_quads.push(fill(
                                    Bounds::new(point(x0, row_y), size(x1 - x0, line_height)),
                                    c(bracket_bg),
                                ));
                            }
                        }
                    }
                }

                // VS Code-style post-shape diagnostic squiggly underlines (zero shape-cache impact!)
                for diag in &buffer_diagnostics {
                    if diag.byte_range.end >= line_start && diag.byte_range.start <= content_end {
                        let d_start = diag.byte_range.start.max(line_start + slice_offset);
                        let d_end = diag
                            .byte_range
                            .end
                            .min(content_end)
                            .max(d_start.saturating_add(1).min(content_end));
                        if d_start <= content_end {
                            let x0 = text_origin_x + shaped_line.x_for_index(doc_to_visual(d_start));
                            let raw_x1 =
                                text_origin_x + shaped_line.x_for_index(doc_to_visual(d_end));
                            let x1 = if raw_x1 > x0 + px(3.0) {
                                raw_x1
                            } else {
                                x0 + px(7.0)
                            };
                            let squiggle_color = match diag.severity {
                                dream_workbench::lsp_host::DiagnosticSeverity::Error => {
                                    dream_workbench::theme::RgbaColor::rgb(0xF14C4C)
                                }
                                dream_workbench::lsp_host::DiagnosticSeverity::Warning => {
                                    dream_workbench::theme::RgbaColor::rgb(0xCCA700)
                                }
                                dream_workbench::lsp_host::DiagnosticSeverity::Info => {
                                    dream_workbench::theme::RgbaColor::rgb(0x3794FF)
                                }
                            };
                            // Crisp alternating wave teeth along the baseline (O(span_px / 3))
                            let base_y = row_y + line_height - px(2.5);
                            let mut sx = f32::from(x0);
                            let end_x = f32::from(x1).min(f32::from(bounds.right()));
                            let mut tooth = 0usize;
                            while sx < end_x {
                                let seg_w = (end_x - sx).min(2.5);
                                let y_off = if tooth.is_multiple_of(2) { 0.0 } else { 1.2 };
                                caret_quads.push(fill(
                                    Bounds::new(
                                        point(px(sx), base_y + px(y_off)),
                                        size(px(seg_w), px(1.3)),
                                    ),
                                    c(squiggle_color),
                                ));
                                sx += 2.5;
                                tooth += 1;
                            }
                        }
                    }
                }

                // Selection highlight quads
                for sel in &selections {
                    if !sel.is_empty() && sel.end() > line_start && sel.start() <= line_end_raw {
                        let s_start = sel.start().max(line_start);
                        let s_end = sel.end().min(content_end);
                        let x0 = text_origin_x + shaped_line.x_for_index(doc_to_visual(s_start));
                        let mut x1 = text_origin_x + shaped_line.x_for_index(doc_to_visual(s_end));
                        if sel.end() > content_end {
                            x1 += px(8.0);
                        }
                        if x1 > x0 {
                            bg_quads.push(fill(
                                Bounds::new(point(x0, row_y), size(x1 - x0, line_height)),
                                c(theme.editor_selection_background),
                            ));
                        }
                    }

                    // Multi-caret bars (positioned inside preedit if active on this line)
                    if sel.focus >= line_start && sel.focus <= content_end {
                        let caret_visual = if let Some((_, pre)) = preedit_on_line {
                            let base = doc_to_visual(sel.focus);
                            base.saturating_add(pre.cursor_in_preedit)
                                .min(shaped_line.text.len())
                        } else {
                            doc_to_visual(sel.focus)
                        };
                        let cx_pos = text_origin_x + shaped_line.x_for_index(caret_visual);
                        if is_focused || !selections.is_empty() {
                            caret_quads.push(fill(
                                Bounds::new(
                                    point(cx_pos, row_y),
                                    size(px(metrics::CARET_WIDTH), line_height),
                                ),
                                c(theme.editor_caret_foreground),
                            ));
                        }
                    }
                }

                let row_origin = point(text_origin_x, row_y);
                text_lines.push((row_origin, Arc::clone(&shaped_line)));
                painted_layouts.push(PaintedLineLayout {
                    line_idx: doc_line_idx,
                    byte_start: line_start,
                    byte_end: content_end,
                    slice_offset_in_line: slice_offset,
                    preedit_visual_range,
                    origin: row_origin,
                    line_height,
                    shaped: shaped_line,
                });
            }
        });

        let visible_rows_fit =
            ((f32::from(bounds.size.height) / line_height_f32).floor() as usize).max(1);
        let mut scrollbar_quads = Vec::with_capacity(3);
        let track_h = f32::from(bounds.size.height);
        if let Some((thumb_top, thumb_h)) = scrollbar_geometry(
            track_h,
            total_line_count,
            visible_rows_fit,
            scroll_line,
            first_visible_byte_start,
            total_byte_len,
            line_count_exact,
        ) {
            let track_left = bounds.right() - px(SCROLLBAR_WIDTH_PX);
            // Opaque right-edge scrollbar track + 1 px hairline divider so long lines never
            // bleed or flicker behind the scrollbar thumb.
            scrollbar_quads.push(fill(
                Bounds::new(
                    point(track_left, bounds.top()),
                    size(px(SCROLLBAR_WIDTH_PX), bounds.size.height),
                ),
                c(theme.editor_background),
            ));
            scrollbar_quads.push(fill(
                Bounds::new(
                    point(track_left, bounds.top()),
                    size(px(1.0), bounds.size.height),
                ),
                c(theme.border),
            ));
            let thumb_color = match (theme.kind, is_dragging_scrollbar, is_hovering_scrollbar) {
                (dream_workbench::theme::ThemeKind::DarkModern, true, _) => {
                    dream_workbench::theme::RgbaColor::rgba(0xBFBFBF99)
                }
                (dream_workbench::theme::ThemeKind::DarkModern, false, true) => {
                    dream_workbench::theme::RgbaColor::rgba(0x9E9E9E80)
                }
                (dream_workbench::theme::ThemeKind::DarkModern, false, false) => {
                    dream_workbench::theme::RgbaColor::rgba(0x79797966)
                }
                (dream_workbench::theme::ThemeKind::LightModern, true, _) => {
                    dream_workbench::theme::RgbaColor::rgba(0x44444499)
                }
                (dream_workbench::theme::ThemeKind::LightModern, false, true) => {
                    dream_workbench::theme::RgbaColor::rgba(0x55555577)
                }
                (dream_workbench::theme::ThemeKind::LightModern, false, false) => {
                    dream_workbench::theme::RgbaColor::rgba(0x64646455)
                }
            };
            scrollbar_quads.push(fill(
                Bounds::new(
                    point(track_left + px(2.0), bounds.top() + px(thumb_top)),
                    size(px(SCROLLBAR_WIDTH_PX - 4.0), px(thumb_h)),
                ),
                c(thumb_color),
            ));

            // Cached Overview Ruler markers on the scrollbar track (zero scanning during paint)
            if show_overview_ruler && total_line_count > 0 {
                let track_h = f32::from(bounds.size.height).max(1.0);
                let denom = total_line_count.max(1) as f32;
                // 1. Active caret line marker
                let caret_y = (active_line_idx as f32 / denom).clamp(0.0, 1.0) * (track_h - 2.0);
                scrollbar_quads.push(fill(
                    Bounds::new(
                        point(track_left + px(2.0), bounds.top() + px(caret_y)),
                        size(px(SCROLLBAR_WIDTH_PX - 4.0), px(2.0)),
                    ),
                    c(theme.focus_border),
                ));
                // 2. Cached Find match line markers
                for &m_line in cached_find_lines.iter().take(256) {
                    let my = (m_line as f32 / denom).clamp(0.0, 1.0) * (track_h - 2.0);
                    scrollbar_quads.push(fill(
                        Bounds::new(
                            point(track_left + px(2.0), bounds.top() + px(my)),
                            size(px(4.0), px(2.0)),
                        ),
                        c(dream_workbench::theme::RgbaColor::rgb(0xEA8C00)),
                    ));
                }
                // 3. Cached LSP diagnostic markers (right half of track, VS Code style)
                for diag in buffer_diagnostics.iter().take(256) {
                    let dy = (diag.line_0based as f32 / denom).clamp(0.0, 1.0) * (track_h - 2.0);
                    let col = match diag.severity {
                        dream_workbench::lsp_host::DiagnosticSeverity::Error => {
                            dream_workbench::theme::RgbaColor::rgb(0xF14C4C)
                        }
                        dream_workbench::lsp_host::DiagnosticSeverity::Warning => {
                            dream_workbench::theme::RgbaColor::rgb(0xCCA700)
                        }
                        dream_workbench::lsp_host::DiagnosticSeverity::Info => {
                            dream_workbench::theme::RgbaColor::rgb(0x3794FF)
                        }
                    };
                    scrollbar_quads.push(fill(
                        Bounds::new(
                            point(track_left + px(SCROLLBAR_WIDTH_PX - 6.0), bounds.top() + px(dy)),
                            size(px(4.0), px(2.5)),
                        ),
                        c(col),
                    ));
                }
            }
        }

        let total_prepaint_ns = prepaint_start.elapsed().as_nanos();
        let layout_ns = total_prepaint_ns.saturating_sub(shape_ns);

        EditorPrepaintState {
            gutter_width,
            line_height,
            visible_rows: visible_rows_fit,
            first_visible_byte: first_visible_byte_start,
            bg_quads,
            gutter_lines,
            text_lines,
            caret_quads,
            scrollbar_quads,
            painted_layouts,
            shape_us: (shape_ns / 1_000) as u64,
            layout_us: (layout_ns / 1_000) as u64,
        }
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let paint_start = Instant::now();
        if self.secondary.is_none() {
            let focus_handle = self.app.read(cx).focus_handle.clone();
            window.handle_input(
                &focus_handle,
                ElementInputHandler::new(bounds, self.app.clone()),
                cx,
            );
        }

        let _ = prepaint.gutter_width;
        for quad in prepaint.bg_quads.drain(..) {
            window.paint_quad(quad);
        }
        for (origin, shaped_num) in prepaint.gutter_lines.drain(..) {
            let _ = shaped_num.paint(
                origin,
                prepaint.line_height,
                TextAlign::Left,
                None,
                window,
                cx,
            );
        }
        for (origin, shaped_line) in prepaint.text_lines.drain(..) {
            let _ = shaped_line.paint(
                origin,
                prepaint.line_height,
                TextAlign::Left,
                None,
                window,
                cx,
            );
        }
        for quad in prepaint.caret_quads.drain(..) {
            window.paint_quad(quad);
        }
        for quad in prepaint.scrollbar_quads.drain(..) {
            window.paint_quad(quad);
        }

        if self.secondary.is_none() {
            let paint_us = paint_start.elapsed().as_micros() as u64;
            let sample = FrameSample {
                shape_us: prepaint.shape_us,
                layout_us: prepaint.layout_us,
                paint_us,
            };
            let layouts = std::mem::take(&mut prepaint.painted_layouts);
            let vis_rows = prepaint.visible_rows;
            let gutter_w = f32::from(prepaint.gutter_width);
            let first_byte = prepaint.first_visible_byte;
            self.app.update(cx, |app, _cx| {
                app.painted_lines = layouts;
                app.last_editor_bounds = Some(bounds);
                app.last_visible_rows = vis_rows;
                app.last_gutter_width_px = gutter_w;
                app.last_first_visible_byte = first_byte;
                app.workbench.record_frame_timing(sample);
            });
        }
    }
}
