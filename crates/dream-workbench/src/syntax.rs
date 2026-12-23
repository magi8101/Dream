//! Pure-Rust, zero-`cc`, `O(viewport)` syntax tokenizer with 64-line checkpointed
//! multi-line state (nested Rust block comments, Rust raw strings, Python triple quotes,
//! JS/Go template/raw literals, HTML comments) and bounded 64 KiB lookback for `>64 MiB`
//! disk-paged files.
//!
//! Designed so future `.vsix` TextMate grammars and LSP Semantic Tokens emit the exact
//! same [`HighlightSpan`] representation into the editor canvas's `TextRun` builder.

use crate::theme::{DreamTheme, RgbaColor, ThemeKind};
use dream_sdk::buffer::BufferRev;
use dream_sdk::kernel::{BufferId, Kernel, LineText, PositionEncoding, TextPosition};
use std::path::Path;

/// Number of document lines between cached multi-line tokenizer checkpoints.
pub const CHECKPOINT_STRIDE: usize = 64;

/// Maximum lookback byte window used to seed multi-line state on `>64 MiB` disk-paged files
/// so opening or jumping inside a 1 GB file never triggers a full-file scan.
pub const PAGED_LOOKBACK_BYTES: usize = 64 * 1024;

/// Supported built-in syntax highlighting languages.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum LanguageId {
    #[default]
    Plain,
    Rust,
    JavaScript,
    TypeScript,
    Python,
    Json,
    Toml,
    Markdown,
    C,
    Cpp,
    Go,
    Shell,
    Html,
    Css,
}

impl LanguageId {
    /// Detects language from a file path's extension or well-known filename.
    #[must_use]
    pub fn from_path(path: Option<&Path>) -> Self {
        let Some(p) = path else {
            return Self::Plain;
        };
        if let Some(name) = p.file_name().and_then(|n| n.to_str()) {
            let lower_name = name.to_ascii_lowercase();
            match lower_name.as_str() {
                "cargo.lock" => return Self::Toml,
                "makefile" | "gnumakefile" | ".bashrc" | ".zshrc" | ".profile" | ".env" => {
                    return Self::Shell;
                }
                _ => {}
            }
        }
        let ext = p
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        match ext.as_str() {
            "rs" => Self::Rust,
            "js" | "mjs" | "cjs" | "jsx" => Self::JavaScript,
            "ts" | "mts" | "cts" | "tsx" => Self::TypeScript,
            "py" | "pyi" | "pyw" => Self::Python,
            "json" | "jsonc" => Self::Json,
            "toml" => Self::Toml,
            "md" | "mdx" | "markdown" => Self::Markdown,
            "c" | "h" => Self::C,
            "cpp" | "cc" | "cxx" | "hpp" | "hh" | "hxx" | "ino" => Self::Cpp,
            "go" => Self::Go,
            "sh" | "bash" | "zsh" | "fish" | "ksh" => Self::Shell,
            "html" | "htm" | "xml" | "svg" | "astro" | "vue" | "svelte" => Self::Html,
            "css" | "scss" | "less" => Self::Css,
            _ => Self::Plain,
        }
    }

    /// Detects language from a Markdown fenced code block info string (e.g. `"rust"`, `"ts"`, `"bash"`).
    #[must_use]
    pub fn from_fence_tag(tag: &str) -> Self {
        let key = tag
            .split([',', ' ', '\t'])
            .next()
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        match key.as_str() {
            "rs" | "rust" => Self::Rust,
            "js" | "mjs" | "cjs" | "jsx" | "javascript" => Self::JavaScript,
            "ts" | "mts" | "cts" | "tsx" | "typescript" => Self::TypeScript,
            "py" | "py3" | "python" | "python3" => Self::Python,
            "json" | "jsonc" | "json5" => Self::Json,
            "toml" => Self::Toml,
            "md" | "mdx" | "markdown" => Self::Markdown,
            "c" | "h" => Self::C,
            "cpp" | "c++" | "cc" | "cxx" | "hpp" | "hxx" => Self::Cpp,
            "go" | "golang" => Self::Go,
            "sh" | "bash" | "zsh" | "fish" | "shell" | "console" | "powershell" | "ps1" => {
                Self::Shell
            }
            "html" | "htm" | "xml" | "svg" | "astro" | "vue" | "svelte" => Self::Html,
            "css" | "scss" | "less" => Self::Css,
            _ => Self::Plain,
        }
    }

    /// Returns whether this language supports nested `/* /* ... */ */` block comments.
    #[must_use]
    pub const fn supports_nested_block_comments(self) -> bool {
        matches!(self, Self::Rust)
    }

    /// Returns the preferred single-line comment prefix for `Ctrl+/` toggling.
    #[must_use]
    pub const fn line_comment_prefix(self) -> Option<&'static str> {
        match self {
            Self::Rust | Self::JavaScript | Self::TypeScript | Self::C | Self::Cpp | Self::Go => {
                Some("//")
            }
            Self::Python | Self::Toml | Self::Shell => Some("#"),
            Self::Css => Some("/*"),
            Self::Html | Self::Markdown => Some("<!--"),
            Self::Json | Self::Plain => None,
        }
    }
}

/// Semantic token category mapped to VS Code Dark+ / Light+ colors.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum TokenKind {
    Plain = 0,
    Keyword = 1,
    Control = 2,
    Type = 3,
    String = 4,
    Comment = 5,
    Number = 6,
    Function = 7,
    Macro = 8,
    Attribute = 9,
}

impl TokenKind {
    /// Resolves the [`RgbaColor`] for this token kind under `theme`.
    #[must_use]
    pub const fn color(self, theme: &DreamTheme) -> RgbaColor {
        match self {
            Self::Plain => theme.editor_foreground,
            Self::Keyword => theme.syntax_keyword,
            Self::Control => theme.syntax_control,
            Self::Type => theme.syntax_type,
            Self::String => theme.syntax_string,
            Self::Comment => theme.syntax_comment,
            Self::Number => theme.syntax_number,
            Self::Function => theme.syntax_function,
            Self::Macro => theme.syntax_macro,
            Self::Attribute => theme.syntax_attribute,
        }
    }
}

/// Non-overlapping, UTF-8-aligned highlight span within a single line slice (`start..end`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct HighlightSpan {
    pub start: usize,
    pub end: usize,
    pub kind: TokenKind,
}

/// Multi-line lexer state carried across line boundaries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum LineState {
    #[default]
    Normal,
    /// C/JS/CSS (`depth = 1`) or nested Rust (`depth >= 1`) `/* ... */` block comment.
    BlockComment { depth: u16 },
    /// Rust multi-line raw string `r#"..."#` / `br#"..."#` with `hashes` `#` delimiters.
    RustRawString { hashes: u8 },
    /// Python / TOML triple-quoted string (`b'"'` or `b'\''`); `raw = true` treats `\` literally.
    TripleQuote { quote: u8, raw: bool },
    /// JS/TS/Go backtick multi-line template / raw string literal (with nested template depth).
    BacktickString { depth: u8 },
    /// HTML / Markdown `<!-- ... -->` multi-line comment.
    HtmlComment,
    /// Markdown fenced code block (```` ``` ```` or `~~~`) requiring `>= fence_len` of `fence_char` to close.
    MarkdownCodeFence { fence_char: u8, fence_len: u8 },
}

/// Per-tab 64-line checkpoint cache for multi-line syntax state.
///
/// Editing line `L` invalidates checkpoints `> L / 64`, and callers hash the resulting
/// [`HighlightSpan`]s into `ShapeCacheKey.style_hash` so affected lines miss the shape
/// cache cleanly while untouched lines above the edit stay cached.
#[derive(Debug, Clone, Default)]
pub struct SyntaxStateCache {
    cached_rev: Option<BufferRev>,
    cached_lang: LanguageId,
    /// `checkpoints[k]` stores the [`LineState`] at the START of line `k * CHECKPOINT_STRIDE`.
    checkpoints: Vec<LineState>,
}

impl SyntaxStateCache {
    #[must_use]
    pub fn new() -> Self {
        Self {
            cached_rev: None,
            cached_lang: LanguageId::Plain,
            checkpoints: vec![LineState::Normal],
        }
    }

    /// Invalidates all cached checkpoints at or after `edited_line` (preserving earlier checkpoints).
    pub fn invalidate_from_line(&mut self, edited_line: usize) {
        let keep = (edited_line / CHECKPOINT_STRIDE) + 1;
        if self.checkpoints.len() > keep {
            self.checkpoints.truncate(keep);
        }
        if self.checkpoints.is_empty() {
            self.checkpoints.push(LineState::Normal);
        }
        self.cached_rev = None;
    }

    /// Clears all cached checkpoints (e.g. on file reload or language change).
    pub fn clear(&mut self) {
        self.checkpoints.clear();
        self.checkpoints.push(LineState::Normal);
        self.cached_rev = None;
    }

    /// Returns the [`LineState`] at the start of `target_line`.
    ///
    /// - For `<= 64 MiB` in-memory files (`!is_file_backed`), lazily advances 64-line
    ///   checkpoints up to `target_line` so scrolling is flicker-free.
    /// - For `> 64 MiB` disk-paged files (`is_file_backed`), seeds state from a bounded
    ///   [`PAGED_LOOKBACK_BYTES`] (64 KiB) window before `target_line` so 1 GB files never
    ///   trigger a full-file scan.
    pub fn entry_state_for_line(
        &mut self,
        kernel: &Kernel,
        buffer_id: BufferId,
        rev: BufferRev,
        lang: LanguageId,
        target_line: usize,
        is_file_backed: bool,
    ) -> LineState {
        if lang == LanguageId::Plain || target_line == 0 {
            self.cached_rev = Some(rev);
            self.cached_lang = lang;
            return LineState::Normal;
        }

        if is_file_backed {
            return seed_paged_lookback_state(kernel, buffer_id, lang, target_line);
        }

        if self.cached_lang != lang {
            self.checkpoints.clear();
            self.checkpoints.push(LineState::Normal);
            self.cached_lang = lang;
            self.cached_rev = None;
        }
        if self.cached_rev != Some(rev) {
            // If an edit happened without an explicit `invalidate_from_line`, drop to checkpoint 0
            // so we never serve stale multi-line state.
            if self.cached_rev.is_some() {
                self.checkpoints.truncate(1);
            }
            if self.checkpoints.is_empty() {
                self.checkpoints.push(LineState::Normal);
            }
            self.cached_rev = Some(rev);
        }

        let target_cp = target_line / CHECKPOINT_STRIDE;
        let start_cp = target_cp.min(self.checkpoints.len().saturating_sub(1));
        let mut state = self.checkpoints[start_cp];
        let start_line = start_cp * CHECKPOINT_STRIDE;

        let count = target_line.saturating_sub(start_line);
        if count > 0
            && let Ok(lines) = kernel.read_lines(buffer_id, None, start_line, count)
        {
            for (offset, line_text) in lines.iter().enumerate() {
                let text = match line_text {
                    LineText::Utf8(s) => s.trim_end_matches(['\r', '\n']),
                    _ => "",
                };
                let (_, next_state) = tokenize_line_inner(lang, text, state, false);
                state = next_state;
                let next_line = start_line + offset + 1;
                if next_line.is_multiple_of(CHECKPOINT_STRIDE) {
                    let cp_idx = next_line / CHECKPOINT_STRIDE;
                    if cp_idx == self.checkpoints.len() {
                        self.checkpoints.push(state);
                    } else if cp_idx < self.checkpoints.len() {
                        self.checkpoints[cp_idx] = state;
                    }
                }
            }
        }
        state
    }
}

fn seed_paged_lookback_state(
    kernel: &Kernel,
    buffer_id: BufferId,
    lang: LanguageId,
    target_line: usize,
) -> LineState {
    let Ok(line_start_byte) = kernel.pos_to_byte(
        buffer_id,
        TextPosition {
            line: target_line as u32,
            col: 0,
        },
        PositionEncoding::Utf8Bytes,
    ) else {
        return LineState::Normal;
    };
    if line_start_byte == 0 {
        return LineState::Normal;
    }
    let lookback_start = line_start_byte.saturating_sub(PAGED_LOOKBACK_BYTES);
    let Ok(bytes) = kernel.read_bytes(buffer_id, None, lookback_start..line_start_byte) else {
        return LineState::Normal;
    };
    let text = String::from_utf8_lossy(&bytes);
    let mut lines = text.split('\n');
    if lookback_start > 0 {
        // Skip the potentially partial leading line when we started mid-file.
        let _ = lines.next();
    }
    let mut state = LineState::Normal;
    for raw_line in lines {
        let clean = raw_line.trim_end_matches('\r');
        let (_, next) = tokenize_line_inner(lang, clean, state, false);
        state = next;
    }
    state
}

/// Computes a fast, deterministic 64-bit FNV-1a hash of `(theme_kind, lang, spans)` for
/// [`crate::editor_state::ShapeCacheKey::style_hash`].
#[must_use]
pub fn hash_highlight_spans(
    theme_kind: ThemeKind,
    lang: LanguageId,
    spans: &[HighlightSpan],
) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let mix = |h: &mut u64, v: u64| {
        *h ^= v;
        *h = h.wrapping_mul(0x0100_0000_01b3);
    };
    mix(
        &mut h,
        match theme_kind {
            ThemeKind::DarkModern => 1,
            ThemeKind::LightModern => 2,
        },
    );
    mix(&mut h, lang as u64);
    mix(&mut h, spans.len() as u64);
    for sp in spans {
        mix(&mut h, sp.start as u64);
        mix(&mut h, sp.end as u64);
        mix(&mut h, sp.kind as u64);
    }
    h
}

/// Tokenizes a single line (without trailing `\r`/`\n`) starting from `entry_state`,
/// returning non-overlapping [`HighlightSpan`]s covering `0..line.len()` and the
/// outgoing [`LineState`] for the next line.
#[must_use]
pub fn tokenize_line(
    lang: LanguageId,
    line: &str,
    entry_state: LineState,
) -> (Vec<HighlightSpan>, LineState) {
    tokenize_line_inner(lang, line, entry_state, true)
}

/// Returns `true` if `byte_offset` inside `line` falls inside a string or comment token
/// (used by smart auto-closing pairs to suppress auto-close inside strings and comments).
#[must_use]
pub fn is_offset_in_string_or_comment(
    lang: LanguageId,
    line: &str,
    entry_state: LineState,
    byte_offset: usize,
) -> bool {
    let (spans, _) = tokenize_line(lang, line, entry_state);
    spans.iter().any(|sp| {
        matches!(sp.kind, TokenKind::String | TokenKind::Comment)
            && byte_offset > sp.start
            && byte_offset <= sp.end
    })
}

fn push_span(spans: &mut Vec<HighlightSpan>, emit: bool, start: usize, end: usize, kind: TokenKind) {
    if !emit || start >= end {
        return;
    }
    if let Some(last) = spans.last_mut()
        && last.kind == kind
        && last.end == start
    {
        last.end = end;
        return;
    }
    spans.push(HighlightSpan { start, end, kind });
}

fn tokenize_line_inner(
    lang: LanguageId,
    line: &str,
    entry_state: LineState,
    emit: bool,
) -> (Vec<HighlightSpan>, LineState) {
    let mut spans = if emit {
        Vec::with_capacity(16)
    } else {
        Vec::new()
    };
    if line.is_empty() {
        return (spans, entry_state);
    }
    if lang == LanguageId::Plain {
        push_span(&mut spans, emit, 0, line.len(), TokenKind::Plain);
        return (spans, LineState::Normal);
    }
    if lang == LanguageId::Markdown {
        return tokenize_markdown_line(line, entry_state, emit);
    }
    if lang == LanguageId::Html {
        return tokenize_html_line(line, entry_state, emit);
    }

    let bytes = line.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut state = entry_state;

    // 1. Resume any multi-line construct active at the start of this line
    match state {
        LineState::Normal => {}
        LineState::BlockComment { mut depth } => {
            let start = i;
            let nested = lang.supports_nested_block_comments();
            while i < len {
                if nested && i + 1 < len && bytes[i] == b'/' && bytes[i + 1] == b'*' {
                    depth = depth.saturating_add(1);
                    i += 2;
                } else if i + 1 < len && bytes[i] == b'*' && bytes[i + 1] == b'/' {
                    i += 2;
                    depth = depth.saturating_sub(1);
                    if depth == 0 {
                        state = LineState::Normal;
                        break;
                    }
                } else {
                    i = next_utf8(line, i);
                }
            }
            if state != LineState::Normal {
                state = LineState::BlockComment { depth };
            }
            push_span(&mut spans, emit, start, i, TokenKind::Comment);
        }
        LineState::RustRawString { hashes } => {
            let start = i;
            while i < len {
                if bytes[i] == b'"' && count_hashes(bytes, i + 1) >= hashes as usize {
                    i += 1 + hashes as usize;
                    state = LineState::Normal;
                    break;
                }
                i = next_utf8(line, i);
            }
            push_span(&mut spans, emit, start, i, TokenKind::String);
        }
        LineState::TripleQuote { quote, raw } => {
            let start = i;
            while i < len {
                if !raw && bytes[i] == b'\\' && i + 1 < len {
                    i = next_utf8(line, i + 1);
                    continue;
                }
                if i + 2 < len && bytes[i] == quote && bytes[i + 1] == quote && bytes[i + 2] == quote
                {
                    i += 3;
                    state = LineState::Normal;
                    break;
                }
                i = next_utf8(line, i);
            }
            push_span(&mut spans, emit, start, i, TokenKind::String);
        }
        LineState::BacktickString { depth: _ } => {
            let start = i;
            let escape_bs = matches!(lang, LanguageId::JavaScript | LanguageId::TypeScript);
            while i < len {
                if escape_bs && bytes[i] == b'\\' && i + 1 < len {
                    i = next_utf8(line, i + 1);
                    continue;
                }
                if bytes[i] == b'`' {
                    i += 1;
                    state = LineState::Normal;
                    break;
                }
                i = next_utf8(line, i);
            }
            push_span(&mut spans, emit, start, i, TokenKind::String);
        }
        LineState::HtmlComment | LineState::MarkdownCodeFence { .. } => {
            state = LineState::Normal;
        }
    }

    // Tracks whether a `/` in JS/TS can open a regex literal (vs division operator)
    let mut regex_allowed = true;

    // 2. Scan remainder of line in Normal state
    while i < len {
        let b = bytes[i];

        // Line comments
        if (matches!(
            lang,
            LanguageId::Rust
                | LanguageId::JavaScript
                | LanguageId::TypeScript
                | LanguageId::C
                | LanguageId::Cpp
                | LanguageId::Go
                | LanguageId::Json
        ) && i + 1 < len
            && b == b'/'
            && bytes[i + 1] == b'/')
            || (matches!(lang, LanguageId::Python | LanguageId::Toml | LanguageId::Shell)
                && b == b'#')
        {
            push_span(&mut spans, emit, i, len, TokenKind::Comment);
            break;
        }

        // Block comments (`/* ... */`, nested in Rust)
        if matches!(
            lang,
            LanguageId::Rust
                | LanguageId::JavaScript
                | LanguageId::TypeScript
                | LanguageId::C
                | LanguageId::Cpp
                | LanguageId::Go
                | LanguageId::Css
                | LanguageId::Json
        ) && i + 1 < len
            && b == b'/'
            && bytes[i + 1] == b'*'
        {
            let start = i;
            i += 2;
            let mut depth: u16 = 1;
            let nested = lang.supports_nested_block_comments();
            while i < len {
                if nested && i + 1 < len && bytes[i] == b'/' && bytes[i + 1] == b'*' {
                    depth = depth.saturating_add(1);
                    i += 2;
                } else if i + 1 < len && bytes[i] == b'*' && bytes[i + 1] == b'/' {
                    i += 2;
                    depth = depth.saturating_sub(1);
                    if depth == 0 {
                        break;
                    }
                } else {
                    i = next_utf8(line, i);
                }
            }
            push_span(&mut spans, emit, start, i, TokenKind::Comment);
            if depth > 0 {
                state = LineState::BlockComment { depth };
                break;
            }
            continue;
        }

        // Rust attributes `#[...]` / `#![...]`
        if lang == LanguageId::Rust
            && b == b'#'
            && ((i + 1 < len && bytes[i + 1] == b'[')
                || (i + 2 < len && bytes[i + 1] == b'!' && bytes[i + 2] == b'['))
        {
            let start = i;
            let mut bracket_depth = 0usize;
            while i < len {
                if bytes[i] == b'[' {
                    bracket_depth += 1;
                } else if bytes[i] == b']' {
                    bracket_depth = bracket_depth.saturating_sub(1);
                    if bracket_depth == 0 {
                        i += 1;
                        break;
                    }
                }
                i = next_utf8(line, i);
            }
            push_span(&mut spans, emit, start, i, TokenKind::Attribute);
            continue;
        }

        // C / C++ preprocessor directives (`#include`, `#define`, etc.)
        if matches!(lang, LanguageId::C | LanguageId::Cpp) && b == b'#' {
            let start = i;
            i += 1;
            while i < len && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            push_span(&mut spans, emit, start, i, TokenKind::Macro);
            continue;
        }

        // Python decorators `@foo` or CSS `@media`
        if matches!(lang, LanguageId::Python | LanguageId::Css)
            && b == b'@'
            && i + 1 < len
            && (bytes[i + 1].is_ascii_alphabetic() || bytes[i + 1] == b'_')
        {
            let start = i;
            i += 1;
            while i < len
                && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_' || bytes[i] == b'-')
            {
                i += 1;
            }
            push_span(
                &mut spans,
                emit,
                start,
                i,
                if lang == LanguageId::Python {
                    TokenKind::Attribute
                } else {
                    TokenKind::Macro
                },
            );
            continue;
        }

        // TOML section headers `[package]` / `[[bin]]`
        if lang == LanguageId::Toml && b == b'[' && line[..i].trim().is_empty() {
            let start = i;
            while i < len && bytes[i] != b']' {
                i = next_utf8(line, i);
            }
            while i < len && bytes[i] == b']' {
                i += 1;
            }
            push_span(&mut spans, emit, start, i, TokenKind::Type);
            continue;
        }

        // Shell variables `$VAR` / `${VAR}`
        if lang == LanguageId::Shell && b == b'$' {
            let start = i;
            i += 1;
            if i < len && bytes[i] == b'{' {
                while i < len && bytes[i] != b'}' {
                    i = next_utf8(line, i);
                }
                if i < len {
                    i += 1;
                }
            } else {
                while i < len && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                    i += 1;
                }
            }
            push_span(&mut spans, emit, start, i, TokenKind::Attribute);
            continue;
        }

        // Rust raw strings `r#"..."#` / `br#"..."#` / `cr#"..."#`
        if lang == LanguageId::Rust
            && let Some((prefix_len, hashes)) = parse_rust_raw_string_start(bytes, i)
        {
            let start = i;
            i += prefix_len;
            let mut closed = false;
            while i < len {
                if bytes[i] == b'"' && count_hashes(bytes, i + 1) >= hashes as usize {
                    i += 1 + hashes as usize;
                    closed = true;
                    break;
                }
                i = next_utf8(line, i);
            }
            push_span(&mut spans, emit, start, i, TokenKind::String);
            if !closed {
                state = LineState::RustRawString { hashes };
                break;
            }
            continue;
        }

        // JS/TS regex literals (`/pattern/flags`) when `/` follows an operator/keyword (not division)
        if matches!(lang, LanguageId::JavaScript | LanguageId::TypeScript)
            && b == b'/'
            && regex_allowed
            && !(i + 1 < len && matches!(bytes[i + 1], b'/' | b'*'))
        {
            let start = i;
            i += 1;
            let mut in_class = false;
            while i < len {
                if bytes[i] == b'\\' && i + 1 < len {
                    i = next_utf8(line, i + 1);
                    continue;
                }
                if bytes[i] == b'[' {
                    in_class = true;
                } else if bytes[i] == b']' {
                    in_class = false;
                } else if bytes[i] == b'/' && !in_class {
                    i += 1;
                    while i < len && bytes[i].is_ascii_alphabetic() {
                        i += 1;
                    }
                    break;
                }
                i = next_utf8(line, i);
            }
            push_span(&mut spans, emit, start, i, TokenKind::String);
            regex_allowed = false;
            continue;
        }

        // Python / TOML triple-quoted strings (`"""..."""` or `'''...'''`, including raw `r"""`)
        if matches!(lang, LanguageId::Python | LanguageId::Toml) {
            let (raw, prefix_len, q_pos) = if lang == LanguageId::Python
                && matches!(b, b'r' | b'R' | b'f' | b'F' | b'b' | b'B')
                && i + 3 < len
                && matches!(bytes[i + 1], b'"' | b'\'')
                && bytes[i + 2] == bytes[i + 1]
                && bytes[i + 3] == bytes[i + 1]
            {
                (matches!(b, b'r' | b'R'), 1usize, i + 1)
            } else if matches!(b, b'"' | b'\'')
                && i + 2 < len
                && bytes[i + 1] == b
                && bytes[i + 2] == b
            {
                (false, 0usize, i)
            } else {
                (false, 0usize, usize::MAX)
            };
            if q_pos != usize::MAX {
                let quote = bytes[q_pos];
                let start = i;
                i += prefix_len + 3;
                let mut closed = false;
                while i < len {
                    if !raw && bytes[i] == b'\\' && i + 1 < len {
                        i = next_utf8(line, i + 1);
                        continue;
                    }
                    if i + 2 < len
                        && bytes[i] == quote
                        && bytes[i + 1] == quote
                        && bytes[i + 2] == quote
                    {
                        i += 3;
                        closed = true;
                        break;
                    }
                    i = next_utf8(line, i);
                }
                push_span(&mut spans, emit, start, i, TokenKind::String);
                if !closed {
                    state = LineState::TripleQuote { quote, raw };
                    break;
                }
                continue;
            }
        }

        // JS/TS/Go backtick multi-line template / raw strings (tracks nested `${ ... }`)
        if matches!(
            lang,
            LanguageId::JavaScript | LanguageId::TypeScript | LanguageId::Go
        ) && b == b'`'
        {
            let start = i;
            i += 1;
            let escape_bs = matches!(lang, LanguageId::JavaScript | LanguageId::TypeScript);
            let mut closed = false;
            let mut interp_depth = 0usize;
            while i < len {
                if escape_bs && bytes[i] == b'\\' && i + 1 < len {
                    i = next_utf8(line, i + 1);
                    continue;
                }
                if escape_bs && i + 1 < len && bytes[i] == b'$' && bytes[i + 1] == b'{' {
                    interp_depth += 1;
                    i += 2;
                    continue;
                }
                if interp_depth > 0 && bytes[i] == b'}' {
                    interp_depth -= 1;
                    i += 1;
                    continue;
                }
                if interp_depth == 0 && bytes[i] == b'`' {
                    i += 1;
                    closed = true;
                    break;
                }
                i = next_utf8(line, i);
            }
            push_span(&mut spans, emit, start, i, TokenKind::String);
            regex_allowed = false;
            if !closed {
                state = LineState::BacktickString { depth: 1 };
                break;
            }
            continue;
        }

        // Double-quoted strings (`"..."`), plus JSON key detection (`"key":`)
        if b == b'"' {
            let start = i;
            i += 1;
            while i < len {
                if bytes[i] == b'\\' && i + 1 < len {
                    i = next_utf8(line, i + 1);
                    continue;
                }
                if bytes[i] == b'"' {
                    i += 1;
                    break;
                }
                i = next_utf8(line, i);
            }
            let kind = if lang == LanguageId::Json && next_non_ws_byte(bytes, i) == Some(b':') {
                TokenKind::Attribute
            } else {
                TokenKind::String
            };
            push_span(&mut spans, emit, start, i, kind);
            regex_allowed = false;
            continue;
        }

        // Single-quoted strings / char literals / Rust lifetimes
        if b == b'\'' {
            let start = i;
            if lang == LanguageId::Rust {
                // Distinguish `'a` lifetime vs `'x'` / `'\n'` char literal
                if i + 1 < len && (bytes[i + 1].is_ascii_alphabetic() || bytes[i + 1] == b'_') {
                    let mut j = i + 1;
                    while j < len && (bytes[j].is_ascii_alphanumeric() || bytes[j] == b'_') {
                        j += 1;
                    }
                    if j < len && bytes[j] == b'\'' {
                        i = j + 1;
                        push_span(&mut spans, emit, start, i, TokenKind::String);
                    } else {
                        i = j;
                        push_span(&mut spans, emit, start, i, TokenKind::Attribute);
                    }
                    continue;
                }
            }
            i += 1;
            while i < len {
                if bytes[i] == b'\\' && i + 1 < len {
                    i = next_utf8(line, i + 1);
                    continue;
                }
                if bytes[i] == b'\'' {
                    i += 1;
                    break;
                }
                i = next_utf8(line, i);
            }
            push_span(&mut spans, emit, start, i, TokenKind::String);
            regex_allowed = false;
            continue;
        }

        // Numbers (decimal, hex, binary, octal, floats, Rust type suffixes)
        if b.is_ascii_digit() {
            let start = i;
            i += 1;
            while i < len
                && (bytes[i].is_ascii_alphanumeric()
                    || bytes[i] == b'_'
                    || (bytes[i] == b'.'
                        && i + 1 < len
                        && bytes[i + 1].is_ascii_digit()))
            {
                i += 1;
            }
            push_span(&mut spans, emit, start, i, TokenKind::Number);
            regex_allowed = false;
            continue;
        }

        // Identifiers, keywords, types, functions, macros, TOML/CSS keys
        if b.is_ascii_alphabetic() || b == b'_' {
            let start = i;
            i += 1;
            while i < len
                && (bytes[i].is_ascii_alphanumeric()
                    || bytes[i] == b'_'
                    || (matches!(lang, LanguageId::Css | LanguageId::Toml) && bytes[i] == b'-'))
            {
                i += 1;
            }
            let word = &line[start..i];
            let next_b = bytes.get(i).copied();
            let kind = classify_identifier(lang, word, next_b, next_non_ws_byte(bytes, i));
            if lang == LanguageId::Rust && kind == TokenKind::Macro && next_b == Some(b'!') {
                i += 1;
            }
            push_span(&mut spans, emit, start, i, kind);
            regex_allowed = matches!(
                word,
                "return" | "throw" | "case" | "typeof" | "void" | "delete" | "in" | "of" | "new" | "await" | "yield"
            );
            continue;
        }

        // Plain punctuation / whitespace / non-ASCII
        let start = i;
        if !matches!(b, b' ' | b'\t') {
            regex_allowed = !matches!(b, b')' | b']');
        }
        i = next_utf8(line, i);
        push_span(&mut spans, emit, start, i, TokenKind::Plain);
    }

    (spans, state)
}

fn tokenize_markdown_line(
    line: &str,
    entry_state: LineState,
    emit: bool,
) -> (Vec<HighlightSpan>, LineState) {
    let mut spans = if emit {
        Vec::with_capacity(8)
    } else {
        Vec::new()
    };
    let trimmed = line.trim_start();
    if let Some(first_b) = trimmed.as_bytes().first().copied()
        && matches!(first_b, b'`' | b'~')
    {
        let run_len = trimmed
            .as_bytes()
            .iter()
            .take_while(|&&ch| ch == first_b)
            .count();
        if run_len >= 3 {
            match entry_state {
                LineState::MarkdownCodeFence {
                    fence_char,
                    fence_len,
                } => {
                    if first_b == fence_char
                        && run_len >= fence_len as usize
                        && trimmed[run_len..].trim().is_empty()
                    {
                        push_span(&mut spans, emit, 0, line.len(), TokenKind::Comment);
                        return (spans, LineState::Normal);
                    }
                    // Shorter or mismatched fence inside an open fence stays code
                    push_span(&mut spans, emit, 0, line.len(), TokenKind::String);
                    return (spans, entry_state);
                }
                _ => {
                    push_span(&mut spans, emit, 0, line.len(), TokenKind::Comment);
                    return (
                        spans,
                        LineState::MarkdownCodeFence {
                            fence_char: first_b,
                            fence_len: run_len.min(u8::MAX as usize) as u8,
                        },
                    );
                }
            }
        }
    }
    if matches!(entry_state, LineState::MarkdownCodeFence { .. }) {
        push_span(&mut spans, emit, 0, line.len(), TokenKind::String);
        return (spans, entry_state);
    }
    if trimmed.starts_with('#') {
        push_span(&mut spans, emit, 0, line.len(), TokenKind::Keyword);
        return (spans, LineState::Normal);
    }
    if trimmed.starts_with('>') {
        push_span(&mut spans, emit, 0, line.len(), TokenKind::Comment);
        return (spans, LineState::Normal);
    }
    // Inline code spans `` `...` ``
    let bytes = line.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    while i < len {
        if bytes[i] == b'`' {
            let start = i;
            i += 1;
            while i < len && bytes[i] != b'`' {
                i = next_utf8(line, i);
            }
            if i < len {
                i += 1;
            }
            push_span(&mut spans, emit, start, i, TokenKind::String);
        } else {
            let start = i;
            i = next_utf8(line, i);
            push_span(&mut spans, emit, start, i, TokenKind::Plain);
        }
    }
    (spans, LineState::Normal)
}

fn tokenize_html_line(
    line: &str,
    entry_state: LineState,
    emit: bool,
) -> (Vec<HighlightSpan>, LineState) {
    let mut spans = if emit {
        Vec::with_capacity(12)
    } else {
        Vec::new()
    };
    let bytes = line.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut state = entry_state;

    if state == LineState::HtmlComment {
        let start = i;
        while i < len {
            if i + 2 < len && &bytes[i..i + 3] == b"-->" {
                i += 3;
                state = LineState::Normal;
                break;
            }
            i = next_utf8(line, i);
        }
        push_span(&mut spans, emit, start, i, TokenKind::Comment);
    }

    while i < len {
        if i + 3 < len && &bytes[i..i + 4] == b"<!--" {
            let start = i;
            i += 4;
            let mut closed = false;
            while i < len {
                if i + 2 < len && &bytes[i..i + 3] == b"-->" {
                    i += 3;
                    closed = true;
                    break;
                }
                i = next_utf8(line, i);
            }
            push_span(&mut spans, emit, start, i, TokenKind::Comment);
            if !closed {
                state = LineState::HtmlComment;
                break;
            }
            continue;
        }
        if bytes[i] == b'<' {
            let start = i;
            i += 1;
            if i < len && (bytes[i] == b'/' || bytes[i] == b'!') {
                i += 1;
            }
            while i < len
                && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'-' || bytes[i] == b':')
            {
                i += 1;
            }
            push_span(&mut spans, emit, start, i, TokenKind::Keyword);
            continue;
        }
        if bytes[i] == b'"' || bytes[i] == b'\'' {
            let quote = bytes[i];
            let start = i;
            i += 1;
            while i < len && bytes[i] != quote {
                i = next_utf8(line, i);
            }
            if i < len {
                i += 1;
            }
            push_span(&mut spans, emit, start, i, TokenKind::String);
            continue;
        }
        if bytes[i].is_ascii_alphabetic() {
            let start = i;
            while i < len && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'-') {
                i += 1;
            }
            let kind = if next_non_ws_byte(bytes, i) == Some(b'=') {
                TokenKind::Attribute
            } else {
                TokenKind::Plain
            };
            push_span(&mut spans, emit, start, i, kind);
            continue;
        }
        let start = i;
        i = next_utf8(line, i);
        push_span(&mut spans, emit, start, i, TokenKind::Plain);
    }

    (spans, state)
}

#[inline]
fn next_utf8(s: &str, idx: usize) -> usize {
    let mut j = idx + 1;
    while j < s.len() && !s.is_char_boundary(j) {
        j += 1;
    }
    j.min(s.len())
}

#[inline]
fn next_non_ws_byte(bytes: &[u8], mut i: usize) -> Option<u8> {
    while i < bytes.len() && matches!(bytes[i], b' ' | b'\t') {
        i += 1;
    }
    bytes.get(i).copied()
}

#[inline]
fn count_hashes(bytes: &[u8], mut i: usize) -> usize {
    let start = i;
    while i < bytes.len() && bytes[i] == b'#' {
        i += 1;
    }
    i - start
}

/// Checks if `bytes[i..]` starts a Rust raw string (`r"..."`, `r#"..."#`, `br#"..."#`, `cr#"..."#`),
/// returning `Some((prefix_len_including_open_quote, hash_count))`.
fn parse_rust_raw_string_start(bytes: &[u8], i: usize) -> Option<(usize, u8)> {
    let r_pos = if bytes[i] == b'r' {
        i
    } else if matches!(bytes[i], b'b' | b'c') && i + 1 < bytes.len() && bytes[i + 1] == b'r' {
        i + 1
    } else {
        return None;
    };
    let hashes = count_hashes(bytes, r_pos + 1);
    let quote_pos = r_pos + 1 + hashes;
    if quote_pos < bytes.len() && bytes[quote_pos] == b'"' {
        Some((quote_pos - i + 1, hashes.min(u8::MAX as usize) as u8))
    } else {
        None
    }
}

fn classify_identifier(
    lang: LanguageId,
    word: &str,
    next_byte: Option<u8>,
    next_non_ws: Option<u8>,
) -> TokenKind {
    match lang {
        LanguageId::Rust => {
            if next_byte == Some(b'!') {
                return TokenKind::Macro;
            }
            if matches!(
                word,
                "if" | "else"
                    | "match"
                    | "for"
                    | "while"
                    | "loop"
                    | "in"
                    | "return"
                    | "break"
                    | "continue"
                    | "yield"
                    | "await"
                    | "try"
            ) {
                return TokenKind::Control;
            }
            if matches!(
                word,
                "fn" | "let"
                    | "mut"
                    | "const"
                    | "static"
                    | "pub"
                    | "struct"
                    | "enum"
                    | "trait"
                    | "impl"
                    | "type"
                    | "mod"
                    | "use"
                    | "as"
                    | "where"
                    | "ref"
                    | "move"
                    | "async"
                    | "unsafe"
                    | "extern"
                    | "crate"
                    | "super"
                    | "self"
                    | "Self"
                    | "dyn"
                    | "true"
                    | "false"
            ) {
                return TokenKind::Keyword;
            }
            if matches!(
                word,
                "bool"
                    | "char"
                    | "str"
                    | "u8"
                    | "u16"
                    | "u32"
                    | "u64"
                    | "u128"
                    | "usize"
                    | "i8"
                    | "i16"
                    | "i32"
                    | "i64"
                    | "i128"
                    | "isize"
                    | "f32"
                    | "f64"
                    | "String"
                    | "Vec"
                    | "Option"
                    | "Result"
                    | "Box"
                    | "Arc"
                    | "Rc"
                    | "Path"
                    | "PathBuf"
                    | "Some"
                    | "None"
                    | "Ok"
                    | "Err"
            ) {
                return TokenKind::Type;
            }
        }
        LanguageId::JavaScript | LanguageId::TypeScript => {
            if matches!(
                word,
                "if" | "else"
                    | "switch"
                    | "case"
                    | "default"
                    | "for"
                    | "while"
                    | "do"
                    | "break"
                    | "continue"
                    | "return"
                    | "throw"
                    | "try"
                    | "catch"
                    | "finally"
                    | "await"
                    | "yield"
                    | "import"
                    | "export"
                    | "from"
                    | "as"
            ) {
                return TokenKind::Control;
            }
            if matches!(
                word,
                "function"
                    | "const"
                    | "let"
                    | "var"
                    | "class"
                    | "extends"
                    | "implements"
                    | "interface"
                    | "type"
                    | "enum"
                    | "new"
                    | "this"
                    | "super"
                    | "async"
                    | "typeof"
                    | "instanceof"
                    | "in"
                    | "of"
                    | "void"
                    | "delete"
                    | "true"
                    | "false"
                    | "null"
                    | "undefined"
                    | "public"
                    | "private"
                    | "protected"
                    | "readonly"
                    | "static"
                    | "abstract"
            ) {
                return TokenKind::Keyword;
            }
            if matches!(
                word,
                "string"
                    | "number"
                    | "boolean"
                    | "any"
                    | "unknown"
                    | "never"
                    | "object"
                    | "symbol"
                    | "bigint"
                    | "Promise"
                    | "Array"
                    | "Record"
                    | "Map"
                    | "Set"
            ) {
                return TokenKind::Type;
            }
        }
        LanguageId::Python => {
            if matches!(
                word,
                "if" | "elif"
                    | "else"
                    | "for"
                    | "while"
                    | "break"
                    | "continue"
                    | "return"
                    | "yield"
                    | "try"
                    | "except"
                    | "finally"
                    | "raise"
                    | "with"
                    | "as"
                    | "import"
                    | "from"
                    | "pass"
                    | "match"
                    | "case"
                    | "await"
            ) {
                return TokenKind::Control;
            }
            if matches!(
                word,
                "def"
                    | "class"
                    | "lambda"
                    | "async"
                    | "in"
                    | "not"
                    | "and"
                    | "or"
                    | "is"
                    | "del"
                    | "global"
                    | "nonlocal"
                    | "assert"
                    | "True"
                    | "False"
                    | "None"
                    | "self"
            ) {
                return TokenKind::Keyword;
            }
            if matches!(
                word,
                "int" | "float" | "str" | "bool" | "bytes" | "list" | "dict" | "set" | "tuple"
            ) {
                return TokenKind::Type;
            }
        }
        LanguageId::C | LanguageId::Cpp => {
            if matches!(
                word,
                "if" | "else"
                    | "switch"
                    | "case"
                    | "default"
                    | "for"
                    | "while"
                    | "do"
                    | "break"
                    | "continue"
                    | "return"
                    | "goto"
                    | "try"
                    | "catch"
                    | "throw"
            ) {
                return TokenKind::Control;
            }
            if matches!(
                word,
                "struct"
                    | "enum"
                    | "union"
                    | "class"
                    | "namespace"
                    | "template"
                    | "typename"
                    | "typedef"
                    | "using"
                    | "const"
                    | "constexpr"
                    | "static"
                    | "extern"
                    | "inline"
                    | "virtual"
                    | "override"
                    | "public"
                    | "private"
                    | "protected"
                    | "new"
                    | "delete"
                    | "sizeof"
                    | "auto"
                    | "true"
                    | "false"
                    | "nullptr"
                    | "NULL"
            ) {
                return TokenKind::Keyword;
            }
            if matches!(
                word,
                "void"
                    | "bool"
                    | "char"
                    | "short"
                    | "int"
                    | "long"
                    | "float"
                    | "double"
                    | "signed"
                    | "unsigned"
                    | "size_t"
                    | "uint8_t"
                    | "uint16_t"
                    | "uint32_t"
                    | "uint64_t"
                    | "int32_t"
                    | "int64_t"
            ) {
                return TokenKind::Type;
            }
        }
        LanguageId::Go => {
            if matches!(
                word,
                "if" | "else"
                    | "switch"
                    | "case"
                    | "default"
                    | "for"
                    | "range"
                    | "break"
                    | "continue"
                    | "return"
                    | "goto"
                    | "defer"
                    | "go"
                    | "select"
                    | "fallthrough"
            ) {
                return TokenKind::Control;
            }
            if matches!(
                word,
                "func"
                    | "package"
                    | "import"
                    | "var"
                    | "const"
                    | "type"
                    | "struct"
                    | "interface"
                    | "map"
                    | "chan"
                    | "true"
                    | "false"
                    | "nil"
                    | "iota"
            ) {
                return TokenKind::Keyword;
            }
            if matches!(
                word,
                "bool"
                    | "string"
                    | "byte"
                    | "rune"
                    | "error"
                    | "any"
                    | "int"
                    | "int8"
                    | "int16"
                    | "int32"
                    | "int64"
                    | "uint"
                    | "uint8"
                    | "uint16"
                    | "uint32"
                    | "uint64"
                    | "uintptr"
                    | "float32"
                    | "float64"
            ) {
                return TokenKind::Type;
            }
        }
        LanguageId::Shell => {
            if matches!(
                word,
                "if" | "then"
                    | "else"
                    | "elif"
                    | "fi"
                    | "for"
                    | "in"
                    | "do"
                    | "done"
                    | "while"
                    | "until"
                    | "case"
                    | "esac"
                    | "return"
                    | "exit"
                    | "break"
                    | "continue"
            ) {
                return TokenKind::Control;
            }
            if matches!(
                word,
                "function" | "local" | "export" | "readonly" | "unset" | "set" | "true" | "false"
            ) {
                return TokenKind::Keyword;
            }
        }
        LanguageId::Json => {
            if matches!(word, "true" | "false" | "null") {
                return TokenKind::Keyword;
            }
        }
        LanguageId::Toml => {
            if matches!(word, "true" | "false") {
                return TokenKind::Keyword;
            }
            if next_non_ws == Some(b'=') {
                return TokenKind::Attribute;
            }
        }
        LanguageId::Css => {
            if next_non_ws == Some(b':') {
                return TokenKind::Attribute;
            }
        }
        LanguageId::Plain | LanguageId::Markdown | LanguageId::Html => {}
    }

    if next_non_ws == Some(b'(') {
        return TokenKind::Function;
    }
    if word
        .as_bytes()
        .first()
        .is_some_and(u8::is_ascii_uppercase)
        && word.as_bytes().iter().any(u8::is_ascii_lowercase)
    {
        return TokenKind::Type;
    }
    TokenKind::Plain
}

#[cfg(test)]
mod tests {
    use super::*;
    use dream_sdk::kernel::{BufferSource, EditOp, Kernel};

    #[test]
    fn test_nested_rust_block_comments_and_raw_strings_across_lines() {
        // Nested Rust block comment: `/* outer /* inner */ still comment */ fn real() {}`
        let (s1, st1) = tokenize_line(LanguageId::Rust, "/* outer /* inner", LineState::Normal);
        assert_eq!(st1, LineState::BlockComment { depth: 2 });
        assert_eq!(s1, vec![HighlightSpan { start: 0, end: 17, kind: TokenKind::Comment }]);

        let (s2, st2) = tokenize_line(LanguageId::Rust, "end inner */ still comment", st1);
        assert_eq!(st2, LineState::BlockComment { depth: 1 });
        assert_eq!(s2, vec![HighlightSpan { start: 0, end: 26, kind: TokenKind::Comment }]);

        let (s3, st3) = tokenize_line(LanguageId::Rust, "end outer */ fn real() {}", st2);
        assert_eq!(st3, LineState::Normal);
        assert_eq!(s3[0], HighlightSpan { start: 0, end: 12, kind: TokenKind::Comment });
        assert!(s3.iter().any(|sp| sp.kind == TokenKind::Keyword && &("end outer */ fn real() {}")[sp.start..sp.end] == "fn"));
        assert!(s3.iter().any(|sp| sp.kind == TokenKind::Function && &("end outer */ fn real() {}")[sp.start..sp.end] == "real"));

        // Rust multi-line raw string `r##" ... "# not closed ... "##`
        let (_, rst1) = tokenize_line(LanguageId::Rust, r###"let s = r##"hello"###, LineState::Normal);
        assert_eq!(rst1, LineState::RustRawString { hashes: 2 });
        let (_, rst2) = tokenize_line(LanguageId::Rust, r###"still raw "# inside"###, rst1);
        assert_eq!(rst2, LineState::RustRawString { hashes: 2 });
        let (rs3, rst3) = tokenize_line(LanguageId::Rust, r###"done"##; let x = 42;"###, rst2);
        assert_eq!(rst3, LineState::Normal);
        assert_eq!(rs3[0], HighlightSpan { start: 0, end: 7, kind: TokenKind::String });
        assert!(rs3.iter().any(|sp| sp.kind == TokenKind::Number));
    }

    #[test]
    fn test_python_triple_quotes_and_utf8_safety() {
        let (_, st1) = tokenize_line(LanguageId::Python, r#"doc = """🦀 café 日本語"#, LineState::Normal);
        assert_eq!(st1, LineState::TripleQuote { quote: b'"', raw: false });
        let (s2, st2) = tokenize_line(LanguageId::Python, r#"line 2 """ + str(1)"#, st1);
        assert_eq!(st2, LineState::Normal);
        assert_eq!(s2[0], HighlightSpan { start: 0, end: 10, kind: TokenKind::String });
        assert!(s2.iter().any(|sp| sp.kind == TokenKind::Type));

        // Raw Python triple-quote: `r"""a \" b"""` closes at `"""`, backslash does NOT escape
        let (_, rst) = tokenize_line(LanguageId::Python, r#"s = r"""a \" b""""#, LineState::Normal);
        assert_eq!(rst, LineState::Normal);
    }

    #[test]
    fn test_dec21_syntax_fixtures_js_regex_c_non_nested_md_fence_and_html() {
        // JS regex vs division: `//` inside regex must NOT open a comment
        let js_line = r#"const r = /https?:\/\//; const q = a / b / c;"#;
        let (js_spans, js_st) = tokenize_line(LanguageId::JavaScript, js_line, LineState::Normal);
        assert_eq!(js_st, LineState::Normal);
        assert!(
            !js_spans.iter().any(|sp| sp.kind == TokenKind::Comment),
            "regex literal must not trigger fake // comment: {js_spans:?}"
        );

        // C/C++/Go block comments are NON-nested: first `*/` closes
        let c_line = "/* a /* b */ int x;";
        let (c_spans, c_st) = tokenize_line(LanguageId::C, c_line, LineState::Normal);
        assert_eq!(c_st, LineState::Normal);
        assert!(c_spans.iter().any(|sp| sp.kind == TokenKind::Type && &c_line[sp.start..sp.end] == "int"));

        // Markdown 4-backtick fence containing 3-backtick fence closes ONLY at 4
        let (_, m1) = tokenize_line(LanguageId::Markdown, "````md", LineState::Normal);
        assert_eq!(m1, LineState::MarkdownCodeFence { fence_char: b'`', fence_len: 4 });
        let (_, m2) = tokenize_line(LanguageId::Markdown, "```", m1);
        assert_eq!(m2, LineState::MarkdownCodeFence { fence_char: b'`', fence_len: 4 });
        let (_, m3) = tokenize_line(LanguageId::Markdown, "````", m2);
        assert_eq!(m3, LineState::Normal);

        // HTML comment: `--` alone does not close `<!-- a -- b -->`
        let (h_spans, h_st) = tokenize_line(LanguageId::Html, "<!-- a -- b -->", LineState::Normal);
        assert_eq!(h_st, LineState::Normal);
        assert_eq!(h_spans, vec![HighlightSpan { start: 0, end: 15, kind: TokenKind::Comment }]);
    }

    #[test]
    fn test_64_line_checkpoint_invalidation_changes_style_hash_on_edit() {
        let mut src = String::new();
        for i in 0..90 {
            src.push_str(&format!("let v{i}: usize = {i};\n"));
        }
        let mut k = Kernel::new();
        let id = k
            .open_buffer(BufferSource::from_bytes("test.rs", src.as_bytes()))
            .unwrap();
        let mut cache = SyntaxStateCache::new();
        let rev0 = k.buffer_info(id).unwrap().rev;

        // Prime checkpoints past line 64 up to line 75
        let st_before = cache.entry_state_for_line(&k, id, rev0, LanguageId::Rust, 75, false);
        assert_eq!(st_before, LineState::Normal);
        let line75 = match &k.read_lines(id, None, 75, 1).unwrap()[0] {
            LineText::Utf8(s) => s.trim_end_matches('\n').to_owned(),
            _ => unreachable!(),
        };
        let (spans_before, _) = tokenize_line(LanguageId::Rust, &line75, st_before);
        let hash_before = hash_highlight_spans(ThemeKind::DarkModern, LanguageId::Rust, &spans_before);

        // Insert `/* ` at start of line 70 -> invalidates checkpoints >= 70
        let byte70 = k
            .pos_to_byte(
                id,
                TextPosition { line: 70, col: 0 },
                PositionEncoding::Utf8Bytes,
            )
            .unwrap();
        k.apply_edit(
            id,
            EditOp::ReplaceBytes {
                range: byte70..byte70,
                bytes: b"/* ".to_vec(),
            },
        )
        .unwrap();
        cache.invalidate_from_line(70);
        let rev1 = k.buffer_info(id).unwrap().rev;

        let st_after = cache.entry_state_for_line(&k, id, rev1, LanguageId::Rust, 75, false);
        assert_eq!(st_after, LineState::BlockComment { depth: 1 });
        let (spans_after, _) = tokenize_line(LanguageId::Rust, &line75, st_after);
        assert_eq!(spans_after, vec![HighlightSpan { start: 0, end: line75.len(), kind: TokenKind::Comment }]);
        let hash_after = hash_highlight_spans(ThemeKind::DarkModern, LanguageId::Rust, &spans_after);
        assert_ne!(
            hash_before, hash_after,
            "checkpoint invalidation must produce a different style_hash so ShapeCacheKey misses cleanly"
        );
    }
}
