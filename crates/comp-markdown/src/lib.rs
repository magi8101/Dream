#![forbid(unsafe_code)]

//! Pure-Rust, zero-`cc`, `#![forbid(unsafe_code)]` Markdown reader component for Dream,
//! powered by [`pulldown_cmark`].

use pulldown_cmark::{Alignment, BlockQuoteKind, CodeBlockKind, Event, Options, Parser, Tag, TagEnd};

/// Hard byte ceiling parsed into a live preview (2 MiB keeps preview fast at 120 Hz).
pub const MAX_MARKDOWN_PREVIEW_BYTES: usize = 2 * 1024 * 1024;

/// Parsed Markdown document ready for rendering.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MarkdownDocument {
    pub blocks: Vec<Block>,
    /// True if input exceeded [`MAX_MARKDOWN_PREVIEW_BYTES`] and was truncated safely.
    pub truncated: bool,
}

impl MarkdownDocument {
    /// Extracts `(level, plain_text)` for all top-level headings in document order.
    #[must_use]
    pub fn headings(&self) -> Vec<(u8, String)> {
        let mut out = Vec::new();
        for block in &self.blocks {
            if let Block::Heading { level, spans } = block {
                let text = plain_text_of_inlines(spans);
                if !text.is_empty() {
                    out.push((*level, text));
                }
            }
        }
        out
    }
}

/// Concatenates the visible text of inline spans into a plain string.
#[must_use]
pub fn plain_text_of_inlines(spans: &[Inline]) -> String {
    let mut out = String::new();
    for span in spans {
        match span {
            Inline::Text(s)
            | Inline::Bold(s)
            | Inline::Italic(s)
            | Inline::BoldItalic(s)
            | Inline::Strikethrough(s)
            | Inline::Code(s) => out.push_str(s),
            Inline::Link { label, .. } => out.push_str(label),
            Inline::Image { alt, .. } => out.push_str(alt),
            Inline::Badge { label, message, .. } => {
                out.push_str(label);
                if !message.is_empty() {
                    out.push(' ');
                    out.push_str(message);
                }
            }
            Inline::Kbd(s) => out.push_str(s),
        }
    }
    out
}

/// GitHub-flavored Markdown alert/callout kind (`> [!NOTE]`, etc.).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AlertKind {
    Note,
    Tip,
    Important,
    Warning,
    Caution,
}

/// Column alignment in a GFM table.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ColumnAlign {
    #[default]
    None,
    Left,
    Center,
    Right,
}

/// Top-level Markdown block element.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Block {
    Heading {
        level: u8,
        spans: Vec<Inline>,
    },
    Paragraph(Vec<Inline>),
    CodeBlock {
        language: String,
        code: String,
    },
    BlockQuote(Vec<Block>),
    Alert {
        kind: AlertKind,
        blocks: Vec<Block>,
    },
    List {
        ordered_start: Option<u64>,
        items: Vec<ListItem>,
    },
    Table {
        alignments: Vec<ColumnAlign>,
        headers: Vec<Vec<Inline>>,
        rows: Vec<Vec<Vec<Inline>>>,
    },
    HtmlImage {
        src: String,
        alt: String,
        width: Option<u32>,
        centered: bool,
    },
    Details {
        summary: String,
        blocks: Vec<Block>,
    },
    ThematicBreak,
}

/// Single list item (optionally carrying a GitHub task checkbox and nested child blocks).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListItem {
    pub checked: Option<bool>,
    pub spans: Vec<Inline>,
    pub children: Vec<Block>,
}

/// Inline styled span inside paragraphs, headings, lists, and table cells.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Inline {
    Text(String),
    Bold(String),
    Italic(String),
    BoldItalic(String),
    Strikethrough(String),
    Code(String),
    Kbd(String),
    Link {
        label: String,
        url: String,
    },
    Image {
        alt: String,
        url: String,
    },
    Badge {
        label: String,
        message: String,
        color: Option<String>,
        link_url: Option<String>,
    },
}

enum Container {
    Root(Vec<Block>),
    BlockQuote {
        kind: Option<AlertKind>,
        blocks: Vec<Block>,
    },
    List {
        ordered_start: Option<u64>,
        items: Vec<ListItem>,
    },
    ListItem {
        checked: Option<bool>,
        spans: Vec<Inline>,
        children: Vec<Block>,
        has_inline_paragraph: bool,
    },
    Details {
        summary: String,
        blocks: Vec<Block>,
    },
}

fn push_block(stack: &mut [Container], block: Block) {
    for container in stack.iter_mut().rev() {
        match container {
            Container::Root(blocks)
            | Container::BlockQuote { blocks, .. }
            | Container::Details { blocks, .. } => {
                blocks.push(block);
                return;
            }
            Container::ListItem { children, .. } => {
                children.push(block);
                return;
            }
            Container::List { .. } => {}
        }
    }
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(h), Some(l)) = (
                (bytes[i + 1] as char).to_digit(16),
                (bytes[i + 2] as char).to_digit(16),
            )
        {
            out.push(((h << 4) | l) as u8);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| input.to_owned())
}

fn shields_decode_part(s: &str) -> String {
    let decoded = percent_decode(s);
    decoded
        .replace("--", "\x00")
        .replace("__", "\x01")
        .replace('_', " ")
        .replace('\x00', "-")
        .replace('\x01', "_")
        .trim()
        .to_owned()
}

fn extract_query_param<'a>(query: &'a str, key: &str) -> Option<&'a str> {
    for pair in query.split('&') {
        if let Some((k, v)) = pair.split_once('=')
            && k.eq_ignore_ascii_case(key)
        {
            return Some(v);
        }
    }
    None
}

/// Recognizes GitHub Actions, Shields.io, Crates.io, docs.rs, Codecov, and Badgen badge URLs
/// and converts them into a crisp pure-Rust two-tone [`Inline::Badge`].
fn parse_badge_from_image(alt: &str, url: &str, link_url: Option<String>) -> Option<Inline> {
    let lower = url.to_ascii_lowercase();
    let (path_part, query_part) = url.split_once('?').unwrap_or((url, ""));
    let query_label = extract_query_param(query_part, "label").map(shields_decode_part);
    let query_color = extract_query_param(query_part, "color").map(percent_decode);

    // 1. Shields.io static badge: https://img.shields.io/badge/<label>-<message>-<color>
    if let Some(rest) = path_part
        .split_once("img.shields.io/badge/")
        .or_else(|| path_part.split_once("shields.io/badge/"))
        .map(|(_, r)| r.trim_end_matches(".svg"))
    {
        // Split on single `-` (ignoring `--`).
        let mut parts: Vec<String> = Vec::new();
        let mut cur = String::new();
        let bytes = rest.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b'-' {
                if bytes.get(i + 1) == Some(&b'-') {
                    cur.push('-');
                    cur.push('-');
                    i += 2;
                    continue;
                }
                parts.push(std::mem::take(&mut cur));
                i += 1;
                continue;
            }
            cur.push(bytes[i] as char);
            i += 1;
        }
        parts.push(cur);

        let (label, message, color) = match parts.len() {
            0 => (alt.to_owned(), String::new(), query_color),
            1 => (
                query_label.unwrap_or_else(|| alt.to_owned()),
                shields_decode_part(&parts[0]),
                query_color,
            ),
            2 => (
                query_label.unwrap_or_else(|| shields_decode_part(&parts[0])),
                String::new(),
                query_color.or_else(|| Some(percent_decode(&parts[1]))),
            ),
            _ => {
                let color = query_color.or_else(|| Some(percent_decode(parts.last().unwrap())));
                let label = query_label.unwrap_or_else(|| shields_decode_part(&parts[0]));
                let msg = parts[1..parts.len() - 1]
                    .iter()
                    .map(|p| shields_decode_part(p))
                    .collect::<Vec<_>>()
                    .join("-");
                (label, msg, color)
            }
        };
        return Some(Inline::Badge {
            label,
            message,
            color,
            link_url,
        });
    }

    // 2. GitHub Actions workflow badge: github.com/<owner>/<repo>/actions/workflows/<file>/badge.svg
    if lower.contains("/actions/workflows/") && lower.contains("badge.svg") {
        let workflow = path_part
            .split("/actions/workflows/")
            .nth(1)
            .and_then(|s| s.split('/').next())
            .map(|f| {
                f.trim_end_matches(".yml")
                    .trim_end_matches(".yaml")
                    .to_owned()
            })
            .unwrap_or_else(|| "workflow".to_owned());
        let label = if alt.is_empty() { workflow } else { alt.to_owned() };
        return Some(Inline::Badge {
            label,
            message: "actions".to_owned(),
            color: Some("brightgreen".to_owned()),
            link_url,
        });
    }

    // 3. Dynamic Shields.io / docs.rs / codecov / badgen badges
    if lower.contains("img.shields.io/")
        || lower.contains("badgen.net/")
        || (lower.contains("docs.rs/") && lower.contains("badge.svg"))
        || (lower.contains("codecov.io/") && lower.contains("badge.svg"))
    {
        let (default_label, default_msg, default_color) = if lower.contains("/crates/v/") {
            let krate = path_part
                .split("/crates/v/")
                .nth(1)
                .unwrap_or("")
                .trim_end_matches(".svg");
            ("crates.io", krate.to_owned(), "orange")
        } else if lower.contains("/crates/d/") {
            ("downloads", "crates.io".to_owned(), "blue")
        } else if lower.contains("/github/license/") {
            ("license", "open source".to_owned(), "blue")
        } else if lower.contains("/github/v/release/") {
            ("release", "latest".to_owned(), "blue")
        } else if lower.contains("/github/stars/") {
            ("stars", "github".to_owned(), "yellow")
        } else if lower.contains("docs.rs/") {
            ("docs.rs", "reference".to_owned(), "blue")
        } else if lower.contains("codecov.io/") {
            ("codecov", "coverage".to_owned(), "brightgreen")
        } else if lower.contains("workflow/status") {
            ("build", "ci".to_owned(), "brightgreen")
        } else {
            ("badge", String::new(), "blue")
        };

        let (label, message) = if let Some((l, m)) = alt.split_once(':') {
            (l.trim().to_owned(), m.trim().to_owned())
        } else if !alt.is_empty() {
            (
                query_label.unwrap_or_else(|| alt.to_owned()),
                default_msg,
            )
        } else {
            (
                query_label.unwrap_or_else(|| default_label.to_owned()),
                default_msg,
            )
        };
        return Some(Inline::Badge {
            label,
            message,
            color: query_color.or_else(|| Some(default_color.to_owned())),
            link_url,
        });
    }

    None
}

fn extract_html_attr(tag: &str, attr_name: &str) -> Option<String> {
    let lower = tag.to_ascii_lowercase();
    let needle = format!("{attr_name}=");
    let pos = lower.find(&needle)?;
    let rest = tag[pos + needle.len()..].trim_start();
    if let Some(after) = rest.strip_prefix('"') {
        let end = after.find('"')?;
        Some(after[..end].to_owned())
    } else if let Some(after) = rest.strip_prefix('\'') {
        let end = after.find('\'')?;
        Some(after[..end].to_owned())
    } else {
        let end = rest
            .find(|c: char| c.is_whitespace() || c == '>' || c == '/')
            .unwrap_or(rest.len());
        Some(rest[..end].to_owned())
    }
}

fn extract_html_imgs(html: &str) -> Vec<(String, String, Option<u32>, Option<String>)> {
    let mut out = Vec::new();
    let lower = html.to_ascii_lowercase();
    let mut cursor = 0usize;
    while let Some(rel) = lower[cursor..].find("<img") {
        let start = cursor + rel;
        let Some(end_rel) = html[start..].find('>') else {
            break;
        };
        let tag = &html[start..=start + end_rel];
        // Check if wrapped in a preceding `<a href="...">`
        let link_url = lower[..start]
            .rfind("<a ")
            .and_then(|a_pos| {
                if lower[a_pos..start].contains("</a>") {
                    None
                } else {
                    extract_html_attr(&html[a_pos..start], "href")
                }
            });
        if let Some(src) = extract_html_attr(tag, "src") {
            let alt = extract_html_attr(tag, "alt").unwrap_or_default();
            let width = extract_html_attr(tag, "width")
                .and_then(|w| w.trim_end_matches("px").parse::<u32>().ok());
            out.push((src, alt, width, link_url));
        }
        cursor = start + end_rel + 1;
    }
    out
}

fn process_html_block(raw: &str, stack: &mut Vec<Container>) {
    let lower = raw.to_ascii_lowercase();
    if lower.contains("<details") {
        let summary = lower
            .find("<summary")
            .and_then(|s_start| {
                let after = &raw[s_start..];
                let gt = after.find('>')?;
                let close = after.to_ascii_lowercase().find("</summary>")?;
                Some(after[gt + 1..close].trim().to_owned())
            })
            .unwrap_or_else(|| "Details".to_owned());
        stack.push(Container::Details {
            summary,
            blocks: Vec::new(),
        });
        return;
    }
    if lower.contains("<summary") {
        if let Some(Container::Details { summary, .. }) = stack.last_mut()
            && let Some(gt) = raw.find('>')
        {
            let end = lower.find("</summary>").unwrap_or(raw.len());
            let text = raw[gt + 1..end].trim();
            if !text.is_empty() {
                *summary = text.to_owned();
            }
        }
        return;
    }
    if lower.contains("</details>") {
        if let Some(Container::Details { summary, blocks }) = stack.pop() {
            push_block(stack, Block::Details { summary, blocks });
        }
        return;
    }

    let centered = lower.contains("align=\"center\"") || lower.contains("align='center'");
    let imgs = extract_html_imgs(raw);
    if !imgs.is_empty() {
        let mut badge_spans = Vec::new();
        for (src, alt, width, link) in imgs {
            if let Some(badge) = parse_badge_from_image(&alt, &src, link) {
                badge_spans.push(badge);
            } else {
                if !badge_spans.is_empty() {
                    push_block(stack, Block::Paragraph(std::mem::take(&mut badge_spans)));
                }
                push_block(
                    stack,
                    Block::HtmlImage {
                        src,
                        alt,
                        width,
                        centered,
                    },
                );
            }
        }
        if !badge_spans.is_empty() {
            push_block(stack, Block::Paragraph(badge_spans));
        }
    }
}

/// Parses `input` using CommonMark + GFM (`tables`, `strikethrough`, `tasklists`, `alerts`).
#[must_use]
pub fn parse(input: &str) -> MarkdownDocument {
    let (slice, truncated) = if input.len() > MAX_MARKDOWN_PREVIEW_BYTES {
        let mut end = MAX_MARKDOWN_PREVIEW_BYTES;
        while end > 0 && !input.is_char_boundary(end) {
            end -= 1;
        }
        (&input[..end], true)
    } else {
        (input, false)
    };

    let mut opts = Options::empty();
    opts.insert(Options::ENABLE_TABLES);
    opts.insert(Options::ENABLE_STRIKETHROUGH);
    opts.insert(Options::ENABLE_TASKLISTS);
    opts.insert(Options::ENABLE_GFM);

    let parser = Parser::new_ext(slice, opts);
    let mut stack: Vec<Container> = vec![Container::Root(Vec::new())];

    let mut in_heading: Option<u8> = None;
    let mut in_paragraph = false;
    let mut in_code: Option<(String, String)> = None;
    let mut in_html_block: Option<String> = None;

    let mut in_table = false;
    let mut in_table_head = false;
    let mut table_alignments: Vec<ColumnAlign> = Vec::new();
    let mut table_headers: Vec<Vec<Inline>> = Vec::new();
    let mut table_rows: Vec<Vec<Vec<Inline>>> = Vec::new();
    let mut current_row: Vec<Vec<Inline>> = Vec::new();

    let mut spans: Vec<Inline> = Vec::new();
    let mut bold = false;
    let mut italic = false;
    let mut strike = false;
    let mut in_kbd = false;
    let mut link_url: Option<String> = None;
    let mut link_label = String::new();
    let mut link_badge: Option<Inline> = None;
    let mut image_url: Option<String> = None;
    let mut image_alt = String::new();

    for event in parser {
        match event {
            Event::Start(tag) => match tag {
                Tag::Heading { level, .. } => {
                    in_heading = Some(level as u8);
                    spans.clear();
                }
                Tag::Paragraph => {
                    if let Some(Container::ListItem {
                        has_inline_paragraph,
                        ..
                    }) = stack.last_mut()
                    {
                        if !*has_inline_paragraph {
                            *has_inline_paragraph = true;
                            spans.clear();
                        } else {
                            in_paragraph = true;
                            spans.clear();
                        }
                    } else {
                        in_paragraph = true;
                        spans.clear();
                    }
                }
                Tag::CodeBlock(kind) => {
                    // Flush any accumulated tight list-item inline spans before nested code block.
                    if let Some(Container::ListItem {
                        spans: item_spans, ..
                    }) = stack.last_mut()
                        && !spans.is_empty()
                    {
                        item_spans.append(&mut spans);
                    }
                    let lang = match kind {
                        CodeBlockKind::Fenced(l) => {
                            l.split_whitespace().next().unwrap_or("").to_owned()
                        }
                        CodeBlockKind::Indented => String::new(),
                    };
                    in_code = Some((lang, String::new()));
                }
                Tag::BlockQuote(kind) => {
                    if let Some(Container::ListItem {
                        spans: item_spans, ..
                    }) = stack.last_mut()
                        && !spans.is_empty()
                    {
                        item_spans.append(&mut spans);
                    }
                    let alert_kind = kind.map(|k| match k {
                        BlockQuoteKind::Note => AlertKind::Note,
                        BlockQuoteKind::Tip => AlertKind::Tip,
                        BlockQuoteKind::Important => AlertKind::Important,
                        BlockQuoteKind::Warning => AlertKind::Warning,
                        BlockQuoteKind::Caution => AlertKind::Caution,
                    });
                    stack.push(Container::BlockQuote {
                        kind: alert_kind,
                        blocks: Vec::new(),
                    });
                }
                Tag::List(start) => {
                    if let Some(Container::ListItem {
                        spans: item_spans, ..
                    }) = stack.last_mut()
                        && !spans.is_empty()
                    {
                        item_spans.append(&mut spans);
                    }
                    stack.push(Container::List {
                        ordered_start: start,
                        items: Vec::new(),
                    });
                }
                Tag::Item => {
                    spans.clear();
                    stack.push(Container::ListItem {
                        checked: None,
                        spans: Vec::new(),
                        children: Vec::new(),
                        has_inline_paragraph: false,
                    });
                }
                Tag::Table(aligns) => {
                    in_table = true;
                    table_alignments = aligns
                        .into_iter()
                        .map(|a| match a {
                            Alignment::None => ColumnAlign::None,
                            Alignment::Left => ColumnAlign::Left,
                            Alignment::Center => ColumnAlign::Center,
                            Alignment::Right => ColumnAlign::Right,
                        })
                        .collect();
                    table_headers.clear();
                    table_rows.clear();
                }
                Tag::TableHead => {
                    in_table_head = true;
                    current_row.clear();
                }
                Tag::TableRow => {
                    current_row.clear();
                }
                Tag::TableCell => {
                    spans.clear();
                }
                Tag::Strong => bold = true,
                Tag::Emphasis => italic = true,
                Tag::Strikethrough => strike = true,
                Tag::Link { dest_url, .. } => {
                    link_url = Some(dest_url.to_string());
                    link_label.clear();
                }
                Tag::Image { dest_url, .. } => {
                    image_url = Some(dest_url.to_string());
                    image_alt.clear();
                }
                Tag::HtmlBlock => {
                    in_html_block = Some(String::new());
                }
                _ => {}
            },
            Event::End(tag) => match tag {
                TagEnd::Heading(_) => {
                    if let Some(level) = in_heading.take() {
                        push_block(
                            &mut stack,
                            Block::Heading {
                                level,
                                spans: std::mem::take(&mut spans),
                            },
                        );
                    }
                }
                TagEnd::Paragraph => {
                    if in_paragraph {
                        in_paragraph = false;
                        if !spans.is_empty() {
                            push_block(&mut stack, Block::Paragraph(std::mem::take(&mut spans)));
                        }
                    } else if let Some(Container::ListItem {
                        spans: item_spans, ..
                    }) = stack.last_mut()
                        && !spans.is_empty()
                    {
                        item_spans.append(&mut spans);
                    }
                }
                TagEnd::CodeBlock => {
                    if let Some((language, code)) = in_code.take() {
                        push_block(
                            &mut stack,
                            Block::CodeBlock {
                                language,
                                code: code.trim_end_matches('\n').to_owned(),
                            },
                        );
                    }
                }
                TagEnd::BlockQuote(_) => {
                    if let Some(Container::BlockQuote { kind, blocks }) = stack.pop()
                        && !blocks.is_empty()
                    {
                        let block = match kind {
                            Some(alert_kind) => Block::Alert {
                                kind: alert_kind,
                                blocks,
                            },
                            None => Block::BlockQuote(blocks),
                        };
                        push_block(&mut stack, block);
                    }
                }
                TagEnd::Item => {
                    if let Some(Container::ListItem {
                        checked,
                        spans: mut item_spans,
                        children,
                        ..
                    }) = stack.pop()
                    {
                        if !spans.is_empty() {
                            item_spans.append(&mut spans);
                        }
                        if let Some(Container::List { items, .. }) = stack.last_mut() {
                            items.push(ListItem {
                                checked,
                                spans: item_spans,
                                children,
                            });
                        }
                    }
                }
                TagEnd::List(_) => {
                    if let Some(Container::List {
                        ordered_start,
                        items,
                    }) = stack.pop()
                    {
                        push_block(
                            &mut stack,
                            Block::List {
                                ordered_start,
                                items,
                            },
                        );
                    }
                }
                TagEnd::TableCell => {
                    if in_table {
                        current_row.push(std::mem::take(&mut spans));
                    }
                }
                TagEnd::TableHead => {
                    in_table_head = false;
                    table_headers = std::mem::take(&mut current_row);
                }
                TagEnd::TableRow => {
                    if !in_table_head && !current_row.is_empty() {
                        table_rows.push(std::mem::take(&mut current_row));
                    }
                }
                TagEnd::Table => {
                    in_table = false;
                    push_block(
                        &mut stack,
                        Block::Table {
                            alignments: std::mem::take(&mut table_alignments),
                            headers: std::mem::take(&mut table_headers),
                            rows: std::mem::take(&mut table_rows),
                        },
                    );
                }
                TagEnd::Strong => bold = false,
                TagEnd::Emphasis => italic = false,
                TagEnd::Strikethrough => strike = false,
                TagEnd::Link => {
                    if let Some(url) = link_url.take() {
                        if let Some(badge) = link_badge.take() {
                            spans.push(badge);
                            link_label.clear();
                        } else {
                            let label = if link_label.is_empty() {
                                url.clone()
                            } else {
                                std::mem::take(&mut link_label)
                            };
                            spans.push(Inline::Link { label, url });
                        }
                    }
                }
                TagEnd::Image => {
                    if let Some(url) = image_url.take() {
                        let alt = std::mem::take(&mut image_alt);
                        if let Some(badge) = parse_badge_from_image(&alt, &url, link_url.clone()) {
                            if link_url.is_some() {
                                link_badge = Some(badge);
                            } else {
                                spans.push(badge);
                            }
                        } else if link_url.is_some() {
                            if !alt.is_empty() {
                                link_label.push_str(&alt);
                            }
                        } else {
                            spans.push(Inline::Image { alt, url });
                        }
                    }
                }
                TagEnd::HtmlBlock => {
                    if let Some(raw) = in_html_block.take() {
                        process_html_block(&raw, &mut stack);
                    }
                }
                _ => {}
            },
            Event::Text(text) => {
                if let Some((_, ref mut code)) = in_code {
                    code.push_str(&text);
                } else if image_url.is_some() {
                    image_alt.push_str(&text);
                } else if link_url.is_some() {
                    link_label.push_str(&text);
                } else if in_kbd {
                    spans.push(Inline::Kbd(text.to_string()));
                } else if strike {
                    spans.push(Inline::Strikethrough(text.to_string()));
                } else if bold && italic {
                    spans.push(Inline::BoldItalic(text.to_string()));
                } else if bold {
                    spans.push(Inline::Bold(text.to_string()));
                } else if italic {
                    spans.push(Inline::Italic(text.to_string()));
                } else {
                    spans.push(Inline::Text(text.to_string()));
                }
            }
            Event::Html(html) => {
                if let Some(ref mut buf) = in_html_block {
                    buf.push_str(html.as_ref());
                } else {
                    process_html_block(html.as_ref(), &mut stack);
                }
            }
            Event::InlineHtml(html) => {
                let trimmed = html.trim().to_ascii_lowercase();
                if trimmed == "<kbd>" {
                    in_kbd = true;
                } else if trimmed == "</kbd>" {
                    in_kbd = false;
                } else if trimmed == "<br>" || trimmed == "<br/>" || trimmed == "<br />" {
                    spans.push(Inline::Text("\n".to_owned()));
                } else if trimmed == "<b>" || trimmed == "<strong>" {
                    bold = true;
                } else if trimmed == "</b>" || trimmed == "</strong>" {
                    bold = false;
                } else if trimmed == "<i>" || trimmed == "<em>" {
                    italic = true;
                } else if trimmed == "</i>" || trimmed == "</em>" {
                    italic = false;
                } else if trimmed == "<s>" || trimmed == "<del>" {
                    strike = true;
                } else if trimmed == "</s>" || trimmed == "</del>" {
                    strike = false;
                } else if trimmed.starts_with("<img") {
                    for (src, alt, _, link) in extract_html_imgs(html.as_ref()) {
                        if let Some(badge) = parse_badge_from_image(&alt, &src, link.or_else(|| link_url.clone())) {
                            spans.push(badge);
                        } else {
                            spans.push(Inline::Image { alt, url: src });
                        }
                    }
                }
            }
            Event::Code(code) => {
                if image_url.is_some() {
                    image_alt.push_str(&code);
                } else if link_url.is_some() {
                    link_label.push_str(&code);
                } else {
                    spans.push(Inline::Code(code.to_string()));
                }
            }
            Event::SoftBreak => {
                if let Some((_, ref mut code)) = in_code {
                    code.push('\n');
                } else if image_url.is_some() {
                    image_alt.push(' ');
                } else if link_url.is_some() {
                    link_label.push(' ');
                } else {
                    spans.push(Inline::Text(" ".to_owned()));
                }
            }
            Event::HardBreak => {
                spans.push(Inline::Text("\n".to_owned()));
            }
            Event::Rule => {
                push_block(&mut stack, Block::ThematicBreak);
            }
            Event::TaskListMarker(checked) => {
                if let Some(Container::ListItem {
                    checked: item_checked,
                    ..
                }) = stack.last_mut()
                {
                    *item_checked = Some(checked);
                }
            }
            _ => {}
        }
    }

    let blocks = match stack.into_iter().next() {
        Some(Container::Root(blocks)) => blocks,
        _ => Vec::new(),
    };
    MarkdownDocument { blocks, truncated }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_commonmark_and_gfm_via_pulldown_cmark() {
        let md = "\
# Dream IDE

Hello **world** with `code` and [link](https://example.com) and ~~old~~ *ital* ***both***.

> Quoted line

> [!TIP]
> Press Ctrl+K V for live split preview.

```rust
fn main() {}
```

- [x] Done task
  - Nested bullet
- [ ] Open task

| Name | Size |
| :--- | ---: |
| dream | 4 MB |

![Preview](assets/preview.png)

---
";
        let doc = parse(md);
        assert!(!doc.truncated);
        assert!(matches!(doc.blocks[0], Block::Heading { level: 1, .. }));
        assert_eq!(doc.headings(), vec![(1, "Dream IDE".to_owned())]);
        assert!(matches!(doc.blocks[1], Block::Paragraph(_)));
        assert!(matches!(doc.blocks[2], Block::BlockQuote(_)));
        assert!(matches!(
            doc.blocks[3],
            Block::Alert {
                kind: AlertKind::Tip,
                ..
            }
        ));
        assert!(matches!(
            doc.blocks[4],
            Block::CodeBlock { ref language, .. } if language == "rust"
        ));
        match &doc.blocks[5] {
            Block::List {
                ordered_start: None,
                items,
            } => {
                assert_eq!(items.len(), 2);
                assert_eq!(items[0].checked, Some(true));
                assert_eq!(items[0].children.len(), 1);
                assert!(matches!(items[0].children[0], Block::List { .. }));
                assert_eq!(items[1].checked, Some(false));
            }
            other => panic!("expected task list, got {other:?}"),
        }
        match &doc.blocks[6] {
            Block::Table {
                alignments,
                headers,
                rows,
            } => {
                assert_eq!(alignments, &[ColumnAlign::Left, ColumnAlign::Right]);
                assert_eq!(headers.len(), 2);
                assert_eq!(rows.len(), 1);
            }
            other => panic!("expected table, got {other:?}"),
        }
        assert!(matches!(
            &doc.blocks[7],
            Block::Paragraph(spans) if matches!(spans.first(), Some(Inline::Image { alt, url }) if alt == "Preview" && url == "assets/preview.png")
        ));
        assert_eq!(doc.blocks[8], Block::ThematicBreak);
    }

    #[test]
    fn parses_github_badges_html_images_kbd_and_details() {
        let md = r#"<p align="center">
  <img src="assets/logo.jpg" alt="Dream" width="420" />
</p>

[![CI](https://github.com/magi8101/Dream/actions/workflows/ci.yml/badge.svg)](https://github.com/magi8101/Dream/actions/workflows/ci.yml)
![License](https://img.shields.io/badge/license-MIT-blue)

Press <kbd>Ctrl+P</kbd> to open.

<details>
<summary>Benchmarks</summary>

1.3 ms open time.

</details>
"#;
        let doc = parse(md);
        assert!(matches!(
            &doc.blocks[0],
            Block::HtmlImage { src, alt, width: Some(420), centered: true }
                if src == "assets/logo.jpg" && alt == "Dream"
        ));
        match &doc.blocks[1] {
            Block::Paragraph(spans) => {
                let badges: Vec<_> = spans
                    .iter()
                    .filter(|s| matches!(s, Inline::Badge { .. }))
                    .collect();
                assert_eq!(badges.len(), 2, "expected 2 badges, got {spans:?}");
            }
            other => panic!("expected badge paragraph, got {other:?}"),
        }
        assert!(matches!(
            &doc.blocks[2],
            Block::Paragraph(spans) if spans.iter().any(|s| matches!(s, Inline::Kbd(k) if k == "Ctrl+P"))
        ));
        assert!(matches!(
            &doc.blocks[3],
            Block::Details { summary, blocks } if summary == "Benchmarks" && !blocks.is_empty()
        ));
    }
}
