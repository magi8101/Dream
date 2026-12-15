#![forbid(unsafe_code)]

//! Pure-Rust, zero-`cc`, `#![forbid(unsafe_code)]` Markdown reader component for Dream,
//! powered by [`pulldown_cmark`].

use pulldown_cmark::{CodeBlockKind, Event, Options, Parser, Tag, TagEnd};

/// Hard byte ceiling parsed into a live preview (2 MiB keeps preview fast at 120 Hz).
pub const MAX_MARKDOWN_PREVIEW_BYTES: usize = 2 * 1024 * 1024;

/// Parsed Markdown document ready for rendering.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MarkdownDocument {
    pub blocks: Vec<Block>,
    /// True if input exceeded [`MAX_MARKDOWN_PREVIEW_BYTES`] and was truncated safely.
    pub truncated: bool,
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
    List {
        ordered_start: Option<u64>,
        items: Vec<ListItem>,
    },
    Table {
        headers: Vec<Vec<Inline>>,
        rows: Vec<Vec<Vec<Inline>>>,
    },
    ThematicBreak,
}

/// Single list item (optionally carrying a GitHub task checkbox).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListItem {
    pub checked: Option<bool>,
    pub spans: Vec<Inline>,
}

/// Inline styled span inside paragraphs, headings, lists, and table cells.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Inline {
    Text(String),
    Bold(String),
    Italic(String),
    Strikethrough(String),
    Code(String),
    Link { label: String, url: String },
}

/// Parses `input` using CommonMark + GFM (`tables`, `strikethrough`, `tasklists`).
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

    let parser = Parser::new_ext(slice, opts);
    let mut blocks: Vec<Block> = Vec::new();
    let mut quote_depth = 0usize;
    let mut quote_blocks: Vec<Block> = Vec::new();

    let mut in_heading: Option<u8> = None;
    let mut in_paragraph = false;
    let mut in_code: Option<(String, String)> = None;
    let mut in_list: Option<(Option<u64>, Vec<ListItem>)> = None;
    let mut current_item_checked: Option<bool> = None;
    let mut in_list_item = false;

    let mut in_table = false;
    let mut in_table_head = false;
    let mut table_headers: Vec<Vec<Inline>> = Vec::new();
    let mut table_rows: Vec<Vec<Vec<Inline>>> = Vec::new();
    let mut current_row: Vec<Vec<Inline>> = Vec::new();

    let mut spans: Vec<Inline> = Vec::new();
    let mut bold = false;
    let mut italic = false;
    let mut strike = false;
    let mut link_url: Option<String> = None;
    let mut link_label = String::new();

    let push_block = |b: Block, qd: usize, qb: &mut Vec<Block>, root: &mut Vec<Block>| {
        if qd > 0 {
            qb.push(b);
        } else {
            root.push(b);
        }
    };

    for event in parser {
        match event {
            Event::Start(tag) => match tag {
                Tag::Heading { level, .. } => {
                    in_heading = Some(level as u8);
                    spans.clear();
                }
                Tag::Paragraph => {
                    if !in_list_item {
                        in_paragraph = true;
                        spans.clear();
                    }
                }
                Tag::CodeBlock(kind) => {
                    let lang = match kind {
                        CodeBlockKind::Fenced(l) => l.trim().to_owned(),
                        CodeBlockKind::Indented => String::new(),
                    };
                    in_code = Some((lang, String::new()));
                }
                Tag::BlockQuote(_) => {
                    quote_depth += 1;
                }
                Tag::List(start) => {
                    in_list = Some((start, Vec::new()));
                }
                Tag::Item => {
                    in_list_item = true;
                    current_item_checked = None;
                    spans.clear();
                }
                Tag::Table(_) => {
                    in_table = true;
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
                _ => {}
            },
            Event::End(tag) => match tag {
                TagEnd::Heading(_) => {
                    if let Some(level) = in_heading.take() {
                        push_block(
                            Block::Heading {
                                level,
                                spans: std::mem::take(&mut spans),
                            },
                            quote_depth,
                            &mut quote_blocks,
                            &mut blocks,
                        );
                    }
                }
                TagEnd::Paragraph => {
                    if in_paragraph {
                        in_paragraph = false;
                        if !spans.is_empty() {
                            push_block(
                                Block::Paragraph(std::mem::take(&mut spans)),
                                quote_depth,
                                &mut quote_blocks,
                                &mut blocks,
                            );
                        }
                    }
                }
                TagEnd::CodeBlock => {
                    if let Some((language, code)) = in_code.take() {
                        push_block(
                            Block::CodeBlock {
                                language,
                                code: code.trim_end_matches('\n').to_owned(),
                            },
                            quote_depth,
                            &mut quote_blocks,
                            &mut blocks,
                        );
                    }
                }
                TagEnd::BlockQuote(_) => {
                    quote_depth = quote_depth.saturating_sub(1);
                    if quote_depth == 0 && !quote_blocks.is_empty() {
                        blocks.push(Block::BlockQuote(std::mem::take(&mut quote_blocks)));
                    }
                }
                TagEnd::Item => {
                    in_list_item = false;
                    if let Some((_, ref mut items)) = in_list {
                        items.push(ListItem {
                            checked: current_item_checked.take(),
                            spans: std::mem::take(&mut spans),
                        });
                    }
                }
                TagEnd::List(_) => {
                    if let Some((ordered_start, items)) = in_list.take() {
                        push_block(
                            Block::List {
                                ordered_start,
                                items,
                            },
                            quote_depth,
                            &mut quote_blocks,
                            &mut blocks,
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
                        Block::Table {
                            headers: std::mem::take(&mut table_headers),
                            rows: std::mem::take(&mut table_rows),
                        },
                        quote_depth,
                        &mut quote_blocks,
                        &mut blocks,
                    );
                }
                TagEnd::Strong => bold = false,
                TagEnd::Emphasis => italic = false,
                TagEnd::Strikethrough => strike = false,
                TagEnd::Link => {
                    if let Some(url) = link_url.take() {
                        let label = if link_label.is_empty() {
                            url.clone()
                        } else {
                            std::mem::take(&mut link_label)
                        };
                        spans.push(Inline::Link { label, url });
                    }
                }
                _ => {}
            },
            Event::Text(text) => {
                if let Some((_, ref mut code)) = in_code {
                    code.push_str(&text);
                } else if link_url.is_some() {
                    link_label.push_str(&text);
                } else if strike {
                    spans.push(Inline::Strikethrough(text.to_string()));
                } else if bold {
                    spans.push(Inline::Bold(text.to_string()));
                } else if italic {
                    spans.push(Inline::Italic(text.to_string()));
                } else {
                    spans.push(Inline::Text(text.to_string()));
                }
            }
            Event::Code(code) => {
                if link_url.is_some() {
                    link_label.push_str(&code);
                } else {
                    spans.push(Inline::Code(code.to_string()));
                }
            }
            Event::SoftBreak => {
                if let Some((_, ref mut code)) = in_code {
                    code.push('\n');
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
                push_block(
                    Block::ThematicBreak,
                    quote_depth,
                    &mut quote_blocks,
                    &mut blocks,
                );
            }
            Event::TaskListMarker(checked) => {
                current_item_checked = Some(checked);
            }
            _ => {}
        }
    }

    MarkdownDocument { blocks, truncated }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_commonmark_and_gfm_via_pulldown_cmark() {
        let md = "\
# Dream IDE

Hello **world** with `code` and [link](https://example.com) and ~~old~~ *ital*.

> Quoted line

```rust
fn main() {}
```

- [x] Done task
- [ ] Open task

| Name | Size |
| --- | --- |
| dream | 4 MB |

---
";
        let doc = parse(md);
        assert!(!doc.truncated);
        assert!(matches!(doc.blocks[0], Block::Heading { level: 1, .. }));
        assert!(matches!(doc.blocks[1], Block::Paragraph(_)));
        assert!(matches!(doc.blocks[2], Block::BlockQuote(_)));
        assert!(matches!(
            doc.blocks[3],
            Block::CodeBlock { ref language, .. } if language == "rust"
        ));
        match &doc.blocks[4] {
            Block::List {
                ordered_start: None,
                items,
            } => {
                assert_eq!(items.len(), 2);
                assert_eq!(items[0].checked, Some(true));
                assert_eq!(items[1].checked, Some(false));
            }
            other => panic!("expected task list, got {other:?}"),
        }
        match &doc.blocks[5] {
            Block::Table { headers, rows } => {
                assert_eq!(headers.len(), 2);
                assert_eq!(rows.len(), 1);
            }
            other => panic!("expected table, got {other:?}"),
        }
        assert_eq!(doc.blocks[6], Block::ThematicBreak);
    }
}
