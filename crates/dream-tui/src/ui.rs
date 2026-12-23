use crate::app::{FocusPane, PromptState, TuiApp, ViewMode};
use dream_kernel::{FsEntryKind, LineEnding, LineText};
use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph};

/// Sanitizes arbitrary untrusted text (buffer content, filenames, banners, status)
/// so C0/C1/ESC/OSC/CSI/DCS/APC terminal escape sequences can never be injected
/// into the host terminal emulator.
#[must_use]
pub fn sanitize_for_terminal(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '\t' => out.push_str("    "),
            '\x1b' => out.push_str("^["),
            '\x00'..='\x1f' => {
                out.push('^');
                out.push(char::from(ch as u8 + b'@'));
            }
            '\x7f' => out.push_str("^?"),
            '\u{0080}'..='\u{009f}' => out.push('\u{FFFD}'),
            other => out.push(other),
        }
    }
    out
}

/// Truncates `s` to at most `max_chars` Unicode scalar values, appending `…` when
/// truncated so TUI sidebar rows, banners, and status bars never hard-clip mid-word
/// into borders.
#[must_use]
fn truncate_with_ellipsis(s: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    let count = s.chars().count();
    if count <= max_chars {
        return s.to_owned();
    }
    if max_chars == 1 {
        return "…".to_owned();
    }
    let mut out: String = s.chars().take(max_chars - 1).collect();
    out.push('…');
    out
}

/// Renders the active `TuiApp` state (optional banner, folder explorer sidebar,
/// text/hex editor viewport, and status bar) into a `ratatui::Frame`.
pub fn render(app: &mut TuiApp, frame: &mut Frame<'_>) {
    let area = frame.area();
    let has_banner = !matches!(app.prompt, PromptState::None) || app.available_update.is_some();

    let vertical = if has_banner {
        Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(1),
                Constraint::Min(1),
                Constraint::Length(1),
            ])
            .split(area)
    } else {
        Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Min(1), Constraint::Length(1)])
            .split(area)
    };

    let (banner_area, body_area, status_area) = if has_banner {
        (Some(vertical[0]), vertical[1], vertical[2])
    } else {
        (None, vertical[0], vertical[1])
    };

    if let Some(b_area) = banner_area {
        let banner_text = match &app.prompt {
            PromptState::PendingRecovery(rec) => {
                let target_label = rec
                    .original_path
                    .as_ref()
                    .map(|p| p.display().to_string())
                    .unwrap_or_else(|| rec.doc_id.clone());
                let partial_tag = if rec.partial_recovery {
                    format!(
                        " [PARTIAL: {} tail bytes discarded]",
                        rec.discarded_tail_bytes
                    )
                } else {
                    String::new()
                };
                if let Some(ref deltas) = rec.replayed_deltas {
                    format!(
                        " RECOVERY{}: Unsaved edits for '{}' ({} delta(s)) — [R]ecover / [D]iscard ",
                        partial_tag,
                        sanitize_for_terminal(&target_label),
                        deltas.len()
                    )
                } else {
                    format!(
                        " RECOVERY{}: Unsaved snapshot for '{}' ({} bytes) — [R]ecover / [D]iscard ",
                        partial_tag,
                        sanitize_for_terminal(&target_label),
                        rec.bytes.len()
                    )
                }
            }
            PromptState::DiskConflict => {
                if let Ok(info) = app.buffer_info()
                    && let Some(ref orig_path) = info.path
                    && std::fs::symlink_metadata(orig_path)
                        .map(|m| m.file_type().is_symlink())
                        .unwrap_or(false)
                    && let Ok(live_target) = std::fs::canonicalize(orig_path)
                {
                    format!(
                        " CONFLICT: File replaced by symlink -> '{}' — [R]eload from disk / [K]eep edits ",
                        sanitize_for_terminal(&live_target.display().to_string())
                    )
                } else {
                    " CONFLICT: File changed on disk while dirty — [R]eload from disk / [K]eep edits "
                        .to_owned()
                }
            }
            PromptState::ConfirmDiscardAndOpen { path } => format!(
                " UNSAVED CHANGES: Discard edits and open '{}'? [y]es / [n]o ",
                sanitize_for_terminal(&path.display().to_string())
            ),
            PromptState::ConfirmCreateNewFile { target, .. } => format!(
                " UNSAVED CHANGES: Create '{}' and discard edits? [y]es / [n]o ",
                sanitize_for_terminal(&target.display().to_string())
            ),
            PromptState::ConfirmOverwriteSaveAs { path } => format!(
                " OVERWRITE '{}'? File already exists — [y]es / [n]o ",
                sanitize_for_terminal(&path.display().to_string())
            ),
            PromptState::NewFile { base_dir, input } => format!(
                " NEW FILE in {}: {}_ (Enter/Esc) ",
                sanitize_for_terminal(&base_dir.display().to_string()),
                sanitize_for_terminal(input)
            ),
            PromptState::NewFolder { base_dir, input } => format!(
                " NEW FOLDER in {}: {}_ (Enter/Esc) ",
                sanitize_for_terminal(&base_dir.display().to_string()),
                sanitize_for_terminal(input)
            ),
            PromptState::Rename { input, .. } => {
                format!(" RENAME TO: {}_ (Enter/Esc) ", sanitize_for_terminal(input))
            }
            PromptState::ConfirmDelete {
                name,
                is_dir,
                item_count,
                count_truncated,
                ..
            } => {
                let safe = sanitize_for_terminal(name);
                if *is_dir {
                    let count_str = if *count_truncated {
                        format!("{item_count}+")
                    } else {
                        item_count.to_string()
                    };
                    format!(
                        " DELETE DIRECTORY RECURSIVELY '{safe}' ({count_str} items)? Press [y] to confirm or [n]/Esc "
                    )
                } else {
                    format!(" DELETE '{safe}'? Press [y] to confirm or [n]/Esc to cancel ")
                }
            }
            PromptState::Find { input } => format!(
                " FIND: {}_ (Enter next match, Esc done) ",
                sanitize_for_terminal(input)
            ),
            PromptState::GotoLine { input } => format!(
                " GOTO LINE: {}_ (Enter to jump, Esc to cancel) ",
                sanitize_for_terminal(input)
            ),
            PromptState::SaveAs { input } => format!(
                " SAVE AS: {}_ (Enter to save, Esc to cancel) ",
                sanitize_for_terminal(input)
            ),
            PromptState::UpdateAvailable { latest_tag } => format!(
                " UPDATE AVAILABLE ({}): [U]pdate now | [I]gnore {} | [D]isable checks | [Esc] later ",
                sanitize_for_terminal(latest_tag),
                sanitize_for_terminal(latest_tag)
            ),
            PromptState::None => match app.available_update {
                Some(ref tag) => format!(
                    " UPDATE AVAILABLE ({}) — press F8 for update options (typing unaffected) ",
                    sanitize_for_terminal(tag)
                ),
                None => String::new(),
            },
        };
        let banner_text = truncate_with_ellipsis(&banner_text, usize::from(b_area.width));
        let banner = Paragraph::new(banner_text).style(
            Style::default()
                .fg(Color::Black)
                .bg(Color::Yellow)
                .add_modifier(Modifier::BOLD),
        );
        frame.render_widget(banner, b_area);
    }

    let (explorer_area, editor_area) = if app.show_explorer && body_area.width >= 40 {
        let sidebar_width = (body_area.width / 4).clamp(22, 34);
        let horiz = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Length(sidebar_width), Constraint::Min(10)])
            .split(body_area);
        (Some(horiz[0]), horiz[1])
    } else {
        (None, body_area)
    };

    if let Some(exp_area) = explorer_area {
        render_explorer(app, frame, exp_area);
    }

    let info = app.buffer_info().ok();
    if let Some(ref info) = info {
        render_editor(app, info, frame, editor_area);
        render_status_bar(app, info, frame, status_area);
    }

    if app.show_help {
        render_help_overlay(frame, area);
    }
}

fn render_help_overlay(frame: &mut Frame<'_>, area: Rect) {
    let popup_w = area.width.saturating_sub(6).min(74);
    let popup_h = area.height.saturating_sub(4).min(24);
    let x = area.x + area.width.saturating_sub(popup_w) / 2;
    let y = area.y + area.height.saturating_sub(popup_h) / 2;
    let rect = Rect::new(x, y, popup_w, popup_h);

    let help_lines = vec![
        Line::from(Span::styled(
            " GLOBAL",
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        )),
        Line::from("  F1 / ? (Explorer)   Toggle this Help & Keybindings panel"),
        Line::from("  Ctrl+B              Toggle Folder Explorer sidebar"),
        Line::from("  F6 / Ctrl+W         Switch focus between Explorer and Editor"),
        Line::from("  Ctrl+S / F2         Save / Save As (atomic write)"),
        Line::from("  F4                  Toggle Text / Hex view (binary auto-Hex)"),
        Line::from("  F5                  Enable editing on >64 MiB read-only files"),
        Line::from("  Ctrl+Q              Quit (press twice if unsaved changes)"),
        Line::from(""),
        Line::from(Span::styled(
            " EDITOR (Modern + QEmacs-style)",
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        )),
        Line::from("  Arrows / PgUp / PgDn   Move cursor & scroll viewport"),
        Line::from("  Home / Ctrl+A          Start of line"),
        Line::from("  End  / Ctrl+E          End of line (before CRLF/LF)"),
        Line::from("  Ctrl+K / Ctrl+U        Kill to end of line / Yank (paste)"),
        Line::from("  Ctrl+Z / Ctrl+Y        Undo / Redo"),
        Line::from("  Ctrl+F / F3            Find / Find Next"),
        Line::from("  Ctrl+G / Ctrl+L        Go to Line / Recenter viewport"),
        Line::from(""),
        Line::from(Span::styled(
            " FOLDER EXPLORER",
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        )),
        Line::from("  Up/Down (j/k)       Select item    | Enter/Right (l) Open / Expand"),
        Line::from("  Left (h)            Collapse/Parent| Backspace       Go up folder"),
        Line::from("  n / m               New file / dir | r / d           Rename / Delete"),
        Line::from("  .                   Toggle hidden dotfiles"),
    ];

    let block = Block::default()
        .title(" Dream TUI — How to Use & Keybindings (Esc or F1 to close) ")
        .borders(Borders::ALL)
        .border_style(Style::default().fg(Color::Cyan))
        .style(Style::default().bg(Color::Black).fg(Color::White));

    frame.render_widget(Clear, rect);
    frame.render_widget(Paragraph::new(help_lines).block(block), rect);
}

fn render_explorer(app: &mut TuiApp, frame: &mut Frame<'_>, area: Rect) {
    let focused = app.focus == FocusPane::Explorer;
    let border_style = if focused {
        Style::default().fg(Color::Cyan)
    } else {
        Style::default().fg(Color::DarkGray)
    };

    let root_label = sanitize_for_terminal(
        &app.explorer
            .root
            .file_name()
            .and_then(|n| n.to_str())
            .map(str::to_owned)
            .unwrap_or_else(|| app.explorer.root.display().to_string()),
    );

    let max_title = usize::from(area.width).saturating_sub(3).max(1);
    let root_label = truncate_with_ellipsis(&root_label, max_title);

    let block = Block::default()
        .title(format!(" {root_label} "))
        .borders(Borders::RIGHT)
        .border_style(border_style);
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let visible_height = usize::from(inner.height).max(1);
    let inner_width = usize::from(inner.width);
    // Keep 1 column of breathing room before the vertical divider `│`.
    let text_max_cols = inner_width.saturating_sub(1);
    app.explorer.ensure_visible(visible_height);

    let mut lines = Vec::with_capacity(visible_height);
    let end = (app.explorer.scroll_top + visible_height).min(app.explorer.rows.len());
    for idx in app.explorer.scroll_top..end {
        let row = &app.explorer.rows[idx];
        let indent = "  ".repeat(row.depth);
        let icon = match row.entry.kind {
            FsEntryKind::Directory if row.expanded => "▾ ",
            FsEntryKind::Directory => "▸ ",
            FsEntryKind::Symlink => "@ ",
            _ => "  ",
        };
        let suffix = if row.entry.kind == FsEntryKind::Directory {
            "/"
        } else {
            ""
        };
        let safe_name = sanitize_for_terminal(&row.entry.name);
        let raw_text = format!("{indent}{icon}{safe_name}{suffix}");
        let mut text = truncate_with_ellipsis(&raw_text, text_max_cols);
        if idx == app.explorer.selected {
            // Pad selected row cleanly to full sidebar width (still leaving 1 col before `│`)
            let char_len = text.chars().count();
            if char_len < text_max_cols {
                text.push_str(&" ".repeat(text_max_cols - char_len));
            }
        }

        let style = if idx == app.explorer.selected {
            if focused {
                Style::default()
                    .fg(Color::Black)
                    .bg(Color::Cyan)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(Color::White).bg(Color::DarkGray)
            }
        } else if row.entry.kind == FsEntryKind::Directory {
            Style::default()
                .fg(Color::Blue)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default()
        };

        lines.push(Line::from(Span::styled(text, style)));
    }

    if lines.is_empty() {
        lines.push(Line::from(Span::styled(
            "  (empty folder)",
            Style::default().fg(Color::DarkGray),
        )));
    }

    frame.render_widget(Paragraph::new(lines), inner);
}

fn render_editor(
    app: &mut TuiApp,
    info: &dream_kernel::BufferInfo,
    frame: &mut Frame<'_>,
    editor_area: Rect,
) {
    app.viewport_height = usize::from(editor_area.height).max(1);

    match app.view_mode {
        ViewMode::Text => {
            let lines = app
                .kernel
                .read_lines(
                    app.buffer_id,
                    Some(info.rev),
                    app.scroll_top,
                    app.viewport_height,
                )
                .unwrap_or_default();

            let gutter_width = info.line_count.to_string().len().max(3);
            let mut rendered = Vec::with_capacity(lines.len());
            for (idx, line) in lines.into_iter().enumerate() {
                let line_no = app.scroll_top + idx + 1;
                let text = match line {
                    LineText::Utf8(s) => sanitize_for_terminal(&s),
                    LineText::Raw(b) => sanitize_for_terminal(&String::from_utf8_lossy(&b)),
                    _ => String::new(),
                };
                rendered.push(Line::from(vec![
                    Span::styled(
                        format!("{line_no:>gutter_width$} "),
                        Style::default().fg(Color::DarkGray),
                    ),
                    Span::raw(text),
                ]));
            }

            frame.render_widget(Paragraph::new(rendered), editor_area);

            if app.focus == FocusPane::Editor {
                let (cur_line, cur_col_bytes) = app.cursor_line_col();
                if cur_line >= app.scroll_top && cur_line < app.scroll_top + app.viewport_height {
                    let rel_y = (cur_line - app.scroll_top) as u16;
                    let col_chars = app
                        .kernel
                        .line_content_range(app.buffer_id, cur_line)
                        .ok()
                        .and_then(|r| {
                            let slice_end = (r.start + cur_col_bytes).min(r.end);
                            let bytes = app
                                .kernel
                                .read_bytes(app.buffer_id, Some(info.rev), r.start..slice_end)
                                .ok()?;
                            let safe = sanitize_for_terminal(&String::from_utf8_lossy(&bytes));
                            Some(safe.chars().count())
                        })
                        .unwrap_or(0);
                    let x = editor_area
                        .x
                        .saturating_add((gutter_width + 1 + col_chars) as u16)
                        .min(editor_area.x + editor_area.width.saturating_sub(1));
                    let y = editor_area.y.saturating_add(rel_y);
                    frame.set_cursor_position((x, y));
                }
            }
        }
        ViewMode::Hex => {
            const BYTES_PER_ROW: usize = 16;
            let start_byte = app.hex_scroll_row.saturating_mul(BYTES_PER_ROW);
            let end_byte = start_byte
                .saturating_add(app.viewport_height.saturating_mul(BYTES_PER_ROW))
                .min(info.byte_len);
            let bytes = if start_byte < end_byte {
                app.kernel
                    .read_bytes(app.buffer_id, Some(info.rev), start_byte..end_byte)
                    .unwrap_or_default()
            } else {
                Vec::new()
            };

            let mut rendered = Vec::new();
            for (row_idx, chunk) in bytes.chunks(BYTES_PER_ROW).enumerate() {
                let offset = start_byte + row_idx * BYTES_PER_ROW;
                let mut hex_part = String::with_capacity(BYTES_PER_ROW * 3);
                let mut ascii_part = String::with_capacity(BYTES_PER_ROW);
                for i in 0..BYTES_PER_ROW {
                    if let Some(&b) = chunk.get(i) {
                        hex_part.push_str(&format!("{b:02x} "));
                        ascii_part.push(if b.is_ascii_graphic() || b == b' ' {
                            char::from(b)
                        } else {
                            '.'
                        });
                    } else {
                        hex_part.push_str("   ");
                        ascii_part.push(' ');
                    }
                }
                rendered.push(Line::from(vec![
                    Span::styled(format!("{offset:08x}: "), Style::default().fg(Color::Cyan)),
                    Span::raw(hex_part),
                    Span::styled(format!("|{ascii_part}|"), Style::default().fg(Color::Green)),
                ]));
            }
            if rendered.is_empty() {
                rendered.push(Line::from(Span::styled(
                    "(empty buffer)",
                    Style::default().fg(Color::DarkGray),
                )));
            }
            frame.render_widget(Paragraph::new(rendered), editor_area);
        }
    }
}

fn render_status_bar(
    app: &TuiApp,
    info: &dream_kernel::BufferInfo,
    frame: &mut Frame<'_>,
    status_area: Rect,
) {
    let dirty_mark = if info.is_dirty { "*" } else { "" };
    let eol = match info.line_ending {
        LineEnding::Lf => "LF",
        LineEnding::CrLf => "CRLF",
        LineEnding::Mixed => "Mixed",
    };
    let mode = match app.view_mode {
        ViewMode::Text => "TEXT",
        ViewMode::Hex => "HEX",
    };
    let pane = match app.focus {
        FocusPane::Explorer => "EXPLORER (n:file m:dir r:rename d:del .:hidden)",
        FocusPane::Editor => "EDITOR",
    };
    let diag_str = if let Ok(decs) = app.kernel.decorations_for(app.buffer_id) {
        let errs = decs
            .iter()
            .filter(|d| d.kind == dream_kernel::DecorationKind::Error)
            .count();
        let warns = decs
            .iter()
            .filter(|d| d.kind == dream_kernel::DecorationKind::Warning)
            .count();
        if errs > 0 || warns > 0 {
            format!(" | E:{errs} W:{warns}")
        } else {
            String::new()
        }
    } else {
        String::new()
    };
    let (ln, col) = app.cursor_line_col();
    let status = format!(
        " {}{} | Ln {}, Col {} | {:?} {} | {}{} | {} | {} ",
        sanitize_for_terminal(&info.name),
        dirty_mark,
        ln + 1,
        col + 1,
        info.charset,
        eol,
        mode,
        diag_str,
        pane,
        sanitize_for_terminal(&app.status_message)
    );
    let status = truncate_with_ellipsis(&status, usize::from(status_area.width));
    let bar = Paragraph::new(status).style(Style::default().fg(Color::Black).bg(Color::Gray));
    frame.render_widget(bar, status_area);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn truncate_with_ellipsis_respects_column_budget_and_utf8() {
        assert_eq!(truncate_with_ellipsis("short.rs", 12), "short.rs");
        assert_eq!(
            truncate_with_ellipsis("  cuda-keyring_1.1-1_all.deb", 22),
            "  cuda-keyring_1.1-1_…"
        );
        assert_eq!(truncate_with_ellipsis("abcdef", 1), "…");
        assert_eq!(truncate_with_ellipsis("abcdef", 0), "");
    }
}
