use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use dream_kernel::ExternalChangeOutcome;
use dream_tui::{FocusPane, PromptState, TuiApp, ViewMode, ui};
use ratatui::Terminal;
use ratatui::backend::TestBackend;

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

fn ctrl(c: char) -> KeyEvent {
    KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL)
}

fn render_to_string(app: &mut TuiApp, width: u16, height: u16) -> String {
    let backend = TestBackend::new(width, height);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|f| ui::render(app, f)).unwrap();
    let buf = terminal.backend().buffer();
    let mut out = String::new();
    for y in 0..height {
        for x in 0..width {
            out.push_str(buf[(x, y)].symbol());
        }
        out.push('\n');
    }
    out
}

#[test]
fn test_tui_edit_undo_redo_and_save() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("notes.txt");
    let rec_dir = dir.path().join("rec");
    std::fs::write(&file, b"hello").unwrap();

    let mut app = TuiApp::open(Some(file.clone()), rec_dir).unwrap();
    app.handle_key(key(KeyCode::End));
    for ch in " dream".chars() {
        app.handle_key(key(KeyCode::Char(ch)));
    }
    assert!(app.buffer_info().unwrap().is_dirty);

    // Undo 'm', redo 'm', then save
    app.handle_key(ctrl('z'));
    assert_eq!(
        &*app.kernel.snapshot_buffer(app.buffer_id).unwrap().bytes,
        b"hello drea"
    );
    app.handle_key(ctrl('y'));
    assert_eq!(
        &*app.kernel.snapshot_buffer(app.buffer_id).unwrap().bytes,
        b"hello dream"
    );
    app.handle_key(ctrl('s'));
    assert!(!app.buffer_info().unwrap().is_dirty);
    assert_eq!(std::fs::read(&file).unwrap(), b"hello dream");
}

#[test]
fn test_tui_awkward_crlf_and_mixed_line_endings() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("mixed.txt");
    let rec_dir = dir.path().join("rec");
    std::fs::write(&file, b"first\r\nsecond\n").unwrap();

    let mut app = TuiApp::open(Some(file.clone()), rec_dir).unwrap();
    // Move to end of line 0 ("first", which has \r\n) and press Enter + type "mid"
    app.handle_key(key(KeyCode::End));
    app.handle_key(key(KeyCode::Enter));
    for ch in "mid".chars() {
        app.handle_key(key(KeyCode::Char(ch)));
    }
    app.handle_key(ctrl('s'));

    // Line 0's CRLF is preserved, new line inherits CRLF, and line 2's LF stays untouched
    assert_eq!(std::fs::read(&file).unwrap(), b"first\r\nmid\r\nsecond\n");
}

#[test]
fn test_tui_awkward_invalid_utf8_opens_in_hex_without_corruption() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("blob.bin");
    let rec_dir = dir.path().join("rec");
    let raw = b"\x7fELF\x00\xff\xfe\nhello\n";
    std::fs::write(&file, raw).unwrap();

    let mut app = TuiApp::open(Some(file.clone()), rec_dir).unwrap();
    assert_eq!(app.view_mode, ViewMode::Hex);

    let frame = render_to_string(&mut app, 80, 8);
    assert!(frame.contains("00000000: 7f 45 4c 46 00 ff fe"));
    assert!(frame.contains("HEX"));

    // Raw bytes remain completely untouched
    assert_eq!(&*app.kernel.snapshot_buffer(app.buffer_id).unwrap().bytes, raw);
}

#[test]
fn test_tui_awkward_huge_10mib_file_viewport_render() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("huge.log");
    let rec_dir = dir.path().join("rec");

    // 10 MiB file (~300,000 lines)
    let line = b"2026-12-12 INFO dream log entry 00\n";
    let mut raw = Vec::with_capacity(10 * 1024 * 1024 + line.len());
    while raw.len() < 10 * 1024 * 1024 {
        raw.extend_from_slice(line);
    }
    std::fs::write(&file, &raw).unwrap();

    let mut app = TuiApp::open(Some(file), rec_dir).unwrap();
    let info = app.buffer_info().unwrap();
    assert!(info.byte_len >= 10 * 1024 * 1024);

    // Jump deep into the file and render only the visible viewport rows
    app.scroll_top = 150_000;
    let frame = render_to_string(&mut app, 80, 10);
    assert!(frame.contains("150001 2026-12-12 INFO dream log entry 00"));

    // 10 MiB UTF-8 file is now directly editable (under 64 MiB streaming cutoff) + coalesced typing works
    assert_eq!(info.editability, dream_kernel::Editability::EditableText);
    assert!(app.can_coalesce_plain_char());
    app.insert_coalesced_chars("COALESCED ");
    let head = app.kernel.read_bytes(app.buffer_id, None, 0..16).unwrap();
    assert!(head.starts_with(b"COALESCED "));
}

#[test]
fn test_tui_awkward_disk_change_clean_reload_and_dirty_conflict() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("watched.txt");
    let rec_dir = dir.path().join("rec");
    std::fs::write(&file, b"v1\n").unwrap();

    let mut app = TuiApp::open(Some(file.clone()), rec_dir).unwrap();

    // 1. Clean buffer + external write -> auto-reload
    std::fs::write(&file, b"v2 from git\n").unwrap();
    assert_eq!(app.poll_disk_change().unwrap(), ExternalChangeOutcome::Reloaded);
    assert_eq!(
        &*app.kernel.snapshot_buffer(app.buffer_id).unwrap().bytes,
        b"v2 from git\n"
    );

    // 2. Dirty buffer + external write -> Conflict prompt banner
    app.handle_key(key(KeyCode::Char('!')));
    std::fs::write(&file, b"v3 external\n").unwrap();
    assert_eq!(
        app.poll_disk_change().unwrap(),
        ExternalChangeOutcome::ConflictFlagged
    );
    assert_eq!(app.prompt, PromptState::DiskConflict);
    let frame = render_to_string(&mut app, 90, 6);
    assert!(frame.contains("CONFLICT"));

    // Press 'k' to keep in-memory edits
    app.handle_key(key(KeyCode::Char('k')));
    assert_eq!(app.prompt, PromptState::None);
    assert_eq!(
        &*app.kernel.snapshot_buffer(app.buffer_id).unwrap().bytes,
        b"!v2 from git\n"
    );
}

#[test]
fn test_tui_simulated_crash_shows_recovery_prompt_and_restores_edits() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("crash.txt");
    let rec_dir = dir.path().join("rec");
    std::fs::write(&file, b"original").unwrap();

    // Session 1: edit without saving, then drop (simulated crash)
    {
        let mut app = TuiApp::open(Some(file.clone()), rec_dir.clone()).unwrap();
        app.handle_key(key(KeyCode::End));
        for ch in " + unsaved".chars() {
            app.handle_key(key(KeyCode::Char(ch)));
        }
        assert!(app.buffer_info().unwrap().is_dirty);
        app.flush_recovery_if_needed();
        // Crash before Ctrl+S!
    }

    // Session 2: reopen same file -> recovery prompt appears
    let mut reopened = TuiApp::open(Some(file.clone()), rec_dir).unwrap();
    assert!(matches!(reopened.prompt, PromptState::PendingRecovery(_)));
    let frame = render_to_string(&mut reopened, 90, 6);
    assert!(frame.contains("RECOVERY"));

    // Press 'r' to recover unsaved edits -> restored buffer MUST be marked dirty
    reopened.handle_key(key(KeyCode::Char('r')));
    assert_eq!(reopened.prompt, PromptState::None);
    assert!(reopened.buffer_info().unwrap().is_dirty);
    assert_eq!(
        &*reopened.kernel.snapshot_buffer(reopened.buffer_id).unwrap().bytes,
        b"original + unsaved"
    );
}

#[test]
fn test_tui_folder_explorer_expand_open_create_rename_delete() {
    let dir = tempfile::tempdir().unwrap();
    let rec_dir = dir.path().join("rec");
    std::fs::create_dir_all(dir.path().join("src")).unwrap();
    std::fs::write(dir.path().join("src/main.rs"), b"fn main() {}\n").unwrap();
    std::fs::write(dir.path().join("README.md"), b"# Dream\n").unwrap();

    // Open directory directly -> Explorer is focused, dirs sorted before files
    let mut app = TuiApp::open(Some(dir.path().to_path_buf()), rec_dir).unwrap();
    assert_eq!(app.focus, FocusPane::Explorer);
    assert_eq!(app.explorer.rows[0].entry.name, "src");
    assert_eq!(app.explorer.rows[1].entry.name, "README.md");

    // Expand 'src/', move down to 'main.rs', and press Enter to open it in Editor
    app.handle_key(key(KeyCode::Enter));
    assert_eq!(app.explorer.rows[1].entry.name, "main.rs");
    app.handle_key(key(KeyCode::Down));
    app.handle_key(key(KeyCode::Enter));
    assert_eq!(app.focus, FocusPane::Editor);
    assert_eq!(app.buffer_info().unwrap().name, "main.rs");
    assert_eq!(
        &*app.kernel.snapshot_buffer(app.buffer_id).unwrap().bytes,
        b"fn main() {}\n"
    );

    let frame = render_to_string(&mut app, 100, 12);
    assert!(frame.contains("src/"));
    assert!(frame.contains("fn main() {}"));

    // Switch back to Explorer with F6, create a new file 'hello.txt' via 'n'
    app.handle_key(key(KeyCode::F(6)));
    assert_eq!(app.focus, FocusPane::Explorer);
    app.handle_key(key(KeyCode::Char('n')));
    for ch in "hello.txt".chars() {
        app.handle_key(key(KeyCode::Char(ch)));
    }
    app.handle_key(key(KeyCode::Enter));
    assert!(dir.path().join("src/hello.txt").exists());
    assert_eq!(app.buffer_info().unwrap().name, "hello.txt");

    // Switch to Explorer, create a new folder 'utils' via 'm'
    app.handle_key(key(KeyCode::F(6)));
    app.handle_key(key(KeyCode::Char('m')));
    for ch in "utils".chars() {
        app.handle_key(key(KeyCode::Char(ch)));
    }
    app.handle_key(key(KeyCode::Enter));
    assert!(dir.path().join("src/utils").is_dir());

    // Rename 'utils' -> 'helpers' via 'r'
    app.handle_key(key(KeyCode::Char('r')));
    for _ in 0..5 {
        app.handle_key(key(KeyCode::Backspace));
    }
    for ch in "helpers".chars() {
        app.handle_key(key(KeyCode::Char(ch)));
    }
    app.handle_key(key(KeyCode::Enter));
    assert!(dir.path().join("src/helpers").is_dir());
    assert!(!dir.path().join("src/utils").exists());

    // Delete 'helpers' via 'd': Ctrl+Y must NOT confirm, plain 'y' confirms
    app.handle_key(key(KeyCode::Char('d')));
    assert!(matches!(
        app.prompt,
        PromptState::ConfirmDelete { is_dir: true, .. }
    ));
    let del_frame = render_to_string(&mut app, 100, 8);
    assert!(del_frame.contains("DELETE DIRECTORY RECURSIVELY"));
    app.handle_key(ctrl('y'));
    assert!(dir.path().join("src/helpers").is_dir(), "Ctrl+Y must not confirm delete");
    app.handle_key(key(KeyCode::Char('y')));
    assert!(!dir.path().join("src/helpers").exists());

    // Toggle Explorer visibility with Ctrl+B
    app.handle_key(ctrl('b'));
    assert!(!app.show_explorer);
    assert_eq!(app.focus, FocusPane::Editor);
}

#[test]
fn test_tui_adversarial_p0_modifiers_paste_escape_sanitization_and_traversal() {
    let dir = tempfile::tempdir().unwrap();
    let rec_dir = dir.path().join("rec");
    let file_a = dir.path().join("aaa.txt");
    let file_b = dir.path().join("bbb.txt");
    std::fs::write(&file_a, b"orig\n").unwrap();
    std::fs::write(&file_b, b"other\n").unwrap();

    let mut app = TuiApp::open(Some(file_a.clone()), rec_dir).unwrap();

    // 1. Unhandled Ctrl/Alt keys must NEVER type letters into the document
    for c in ['c', 'd', 'v', 'x'] {
        app.handle_key(ctrl(c));
    }
    app.handle_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::ALT));
    assert_eq!(
        &*app.kernel.snapshot_buffer(app.buffer_id).unwrap().bytes,
        b"orig\n"
    );

    // 1b. Ctrl+J acts as Enter (for unbracketed LF paste)
    app.handle_key(key(KeyCode::End));
    app.handle_key(ctrl('j'));
    assert_eq!(
        &*app.kernel.snapshot_buffer(app.buffer_id).unwrap().bytes,
        b"orig\n\n"
    );
    app.handle_key(ctrl('z'));

    // 1c. UTF-8 BOM cursor floor prevents typing before the BOM
    let bom_file = dir.path().join("bom.txt");
    std::fs::write(&bom_file, b"\xef\xbb\xbfhello\n").unwrap();
    let mut bom_app = TuiApp::open(Some(bom_file), dir.path().join("rec_bom")).unwrap();
    assert_eq!(bom_app.cursor_byte, 3);
    bom_app.handle_key(key(KeyCode::Char('X')));
    assert_eq!(
        &*bom_app.kernel.snapshot_buffer(bom_app.buffer_id).unwrap().bytes,
        b"\xef\xbb\xbfXhello\n"
    );

    // 2. Bracketed paste inserts atomically without corrupting newlines, and Tab inserts '\t'
    app.handle_key(key(KeyCode::End));
    app.handle_key(key(KeyCode::Tab));
    app.handle_paste("line1\nline2\r\nline3");
    assert_eq!(
        &*app.kernel.snapshot_buffer(app.buffer_id).unwrap().bytes,
        b"orig\tline1\nline2\nline3\n"
    );

    // 3. Opening another file while dirty prompts instead of silently discarding edits
    app.request_open_file(&file_b).unwrap();
    assert!(matches!(app.prompt, PromptState::ConfirmDiscardAndOpen { .. }));
    app.handle_key(key(KeyCode::Char('n')));
    assert_eq!(app.buffer_info().unwrap().name, "aaa.txt");

    // 4. Terminal escape sequences (OSC 52 / CSI) are sanitized in rendered frames
    let esc_file = dir.path().join("esc.txt");
    std::fs::write(&esc_file, b"\x1b]52;c;AAAA\x07\x1b[31mred\n").unwrap();
    app.open_file_in_editor(&esc_file).unwrap();
    let frame = render_to_string(&mut app, 90, 8);
    assert!(!frame.contains('\x1b'), "raw ESC must never reach terminal buffer");
    assert!(frame.contains("^[]52;c;AAAA^G^[[31mred"));

    // 5. Explorer path traversal is blocked
    app.handle_key(key(KeyCode::F(6)));
    app.handle_key(key(KeyCode::Char('n')));
    for ch in "../escape.txt".chars() {
        app.handle_key(key(KeyCode::Char(ch)));
    }
    app.handle_key(key(KeyCode::Enter));
    assert!(!dir.path().parent().unwrap().join("escape.txt").exists());
    assert!(app.status_message.contains("Blocked"));

    // 6. Ctrl+Q quits even from inside a prompt
    app.handle_key(ctrl('f'));
    assert!(matches!(app.prompt, PromptState::Find { .. }));
    assert!(app.handle_key(ctrl('q')));
}

#[test]
fn test_tui_help_panel_find_goto_kill_yank_and_save_as() {
    let dir = tempfile::tempdir().unwrap();
    let rec_dir = dir.path().join("rec");
    let file = dir.path().join("sample.txt");
    std::fs::write(&file, b"alpha one\nbeta two\ngamma one\n").unwrap();

    let mut app = TuiApp::open(Some(file), rec_dir).unwrap();

    // F1 toggles in-app Help & Keybindings overlay
    app.handle_key(key(KeyCode::F(1)));
    assert!(app.show_help);
    let help_frame = render_to_string(&mut app, 90, 28);
    assert!(help_frame.contains("How to Use & Keybindings"));
    assert!(help_frame.contains("Ctrl+K / Ctrl+U"));
    app.handle_key(key(KeyCode::Esc));
    assert!(!app.show_help);

    // Ctrl+G -> Go to Line 3
    app.handle_key(ctrl('g'));
    app.handle_key(key(KeyCode::Char('3')));
    app.handle_key(key(KeyCode::Enter));
    assert_eq!(app.cursor_line_col(), (2, 0));

    // Ctrl+F -> Find "one" -> Enter stays in Find mode and steps matches without editing; Esc closes
    app.handle_key(ctrl('f'));
    for ch in "one".chars() {
        app.handle_key(key(KeyCode::Char(ch)));
    }
    app.handle_key(key(KeyCode::Enter));
    assert_eq!(app.cursor_line_col().0, 2); // "gamma one"
    app.handle_key(key(KeyCode::Enter));
    assert_eq!(app.cursor_line_col().0, 0); // wrapped to "alpha one" on repeated Enter
    assert!(!app.buffer_info().unwrap().is_dirty, "repeated Find Enter must not edit buffer");
    app.handle_key(key(KeyCode::Esc));
    app.handle_key(key(KeyCode::F(3)));
    assert_eq!(app.cursor_line_col().0, 2); // F3 jumps back to "gamma one"
    app.handle_key(key(KeyCode::F(3)));
    assert_eq!(app.cursor_line_col().0, 0); // wrapped back to "alpha one"

    // Ctrl+A, Ctrl+K (kill line), Ctrl+U (yank back)
    app.handle_key(ctrl('a'));
    app.handle_key(ctrl('k'));
    assert_eq!(app.kill_ring, b"alpha one");
    app.handle_key(ctrl('u'));
    assert_eq!(
        &*app.kernel.snapshot_buffer(app.buffer_id).unwrap().bytes,
        b"alpha one\nbeta two\ngamma one\n"
    );

    // F2 Save As to a new path
    let copy_path = dir.path().join("copy.txt");
    app.handle_key(key(KeyCode::F(2)));
    // Clear prefilled path and type new path
    if let PromptState::SaveAs { input } = &app.prompt {
        let n = input.len();
        for _ in 0..n {
            app.handle_key(key(KeyCode::Backspace));
        }
    }
    for ch in copy_path.to_string_lossy().chars() {
        app.handle_key(key(KeyCode::Char(ch)));
    }
    app.handle_key(key(KeyCode::Enter));
    assert_eq!(
        std::fs::read(&copy_path).unwrap(),
        b"alpha one\nbeta two\ngamma one\n"
    );
}

#[test]
fn test_tui_unbracketed_crlf_coalescing_and_save_as_confinement_toctou() {
    let dir = tempfile::tempdir().unwrap();
    let rec_dir = dir.path().join("rec");
    let file = dir.path().join("work.txt");
    std::fs::write(&file, b"ab").unwrap();

    let mut app = TuiApp::open(Some(file.clone()), rec_dir).unwrap();
    // Move between 'a' and 'b', send Enter (\r) immediately followed by Ctrl+J (\n):
    // must coalesce into ONE newline instead of doubling.
    app.handle_key(key(KeyCode::Right));
    app.handle_key(key(KeyCode::Enter));
    app.handle_key(ctrl('j'));
    assert_eq!(
        &*app.kernel.snapshot_buffer(app.buffer_id).unwrap().bytes,
        b"a\nb"
    );

    // Save As outside workspace root via '../' must be blocked
    app.handle_key(key(KeyCode::F(2)));
    if let PromptState::SaveAs { input } = &app.prompt {
        for _ in 0..input.len() {
            app.handle_key(key(KeyCode::Backspace));
        }
    }
    for ch in "../escape.txt".chars() {
        app.handle_key(key(KeyCode::Char(ch)));
    }
    app.handle_key(key(KeyCode::Enter));
    assert!(app.status_message.contains("blocked"));

    // Save As TOCTOU symlink swap during overwrite confirmation must be refused
    #[cfg(unix)]
    {
        let outside = tempfile::tempdir().unwrap();
        let existing = dir.path().join("existing.txt");
        let precious = outside.path().join("precious.txt");
        std::fs::write(&existing, b"old\n").unwrap();
        std::fs::write(&precious, b"PRECIOUS\n").unwrap();

        app.handle_key(key(KeyCode::F(2)));
        if let PromptState::SaveAs { input } = &app.prompt {
            for _ in 0..input.len() {
                app.handle_key(key(KeyCode::Backspace));
            }
        }
        for ch in "existing.txt".chars() {
            app.handle_key(key(KeyCode::Char(ch)));
        }
        app.handle_key(key(KeyCode::Enter));
        assert!(matches!(
            app.prompt,
            PromptState::ConfirmOverwriteSaveAs { .. }
        ));

        // Externally swap existing.txt with a symlink pointing outside root
        std::fs::remove_file(&existing).unwrap();
        std::os::unix::fs::symlink(&precious, &existing).unwrap();

        // Confirm overwrite -> must refuse symlink target, leaving precious.txt intact
        app.handle_key(key(KeyCode::Char('y')));
        assert!(app.status_message.contains("refused") || app.status_message.contains("blocked"));
        assert_eq!(std::fs::read(&precious).unwrap(), b"PRECIOUS\n");

        // Opening a legit symlinked file resolves truename on open (Emacs behavior) and saves cleanly
        let real_file = dir.path().join("real.txt");
        let link_file = dir.path().join("link.txt");
        std::fs::write(&real_file, b"hello\n").unwrap();
        std::os::unix::fs::symlink(&real_file, &link_file).unwrap();
        let mut link_app = TuiApp::open(Some(link_file), dir.path().join("rec2")).unwrap();
        assert!(link_app.status_message.contains("symlink target"));
        link_app.handle_key(key(KeyCode::Char('!')));
        link_app.handle_key(ctrl('s'));
        assert_eq!(link_app.status_message, "Saved");
        assert_eq!(std::fs::read(&real_file).unwrap(), b"!hello\n");

        // Parent-directory symlink swap TOCTOU on Ctrl+S must be refused
        let sub = dir.path().join("sub");
        let outside_dir = outside.path().join("out_dir");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::create_dir_all(&outside_dir).unwrap();
        let sub_file = sub.join("target.txt");
        let out_precious = outside_dir.join("target.txt");
        std::fs::write(&sub_file, b"inside\n").unwrap();
        std::fs::write(&out_precious, b"OUTSIDE_PRECIOUS\n").unwrap();
        let mut sub_app = TuiApp::open(Some(sub_file), dir.path().join("rec3")).unwrap();
        sub_app.handle_key(key(KeyCode::Char('X')));
        // Attacker swaps sub/ with symlink to outside_dir
        std::fs::remove_dir_all(&sub).unwrap();
        std::os::unix::fs::symlink(&outside_dir, &sub).unwrap();
        sub_app.handle_key(ctrl('s'));
        assert!(sub_app.status_message.contains("parent directory"));
        assert_eq!(std::fs::read(&out_precious).unwrap(), b"OUTSIDE_PRECIOUS\n");
    }
}

#[test]
fn test_tui_v023_dirty_new_file_prompt_and_lsp_diagnostic_counts() {
    let dir = tempfile::tempdir().unwrap();
    let rec_dir = dir.path().join("rec");
    let file = dir.path().join("main.rs");
    std::fs::write(&file, "fn main() {}\n").unwrap();

    let mut app = TuiApp::open(Some(file.clone()), rec_dir).unwrap();
    // Make buffer dirty
    app.handle_key(key(KeyCode::Char(' ')));
    assert!(app.kernel.buffer_info(app.buffer_id).unwrap().is_dirty);

    // Focus explorer and press 'n' -> type "brand_new.rs" -> Enter
    app.handle_key(key(KeyCode::F(6)));
    app.handle_key(key(KeyCode::Char('n')));
    for ch in "brand_new.rs".chars() {
        app.handle_key(key(KeyCode::Char(ch)));
    }
    app.handle_key(key(KeyCode::Enter));

    // Must prompt BEFORE creating the file on disk!
    let target = dir.path().join("brand_new.rs");
    assert!(matches!(
        app.prompt,
        PromptState::ConfirmCreateNewFile { .. }
    ));
    assert!(
        !target.exists(),
        "new file must NOT be created on disk before user confirms discard"
    );

    // Cancel with 'n' -> file still must not exist and dirty buffer stays intact
    app.handle_key(key(KeyCode::Char('n')));
    assert!(!target.exists());
    assert!(app.kernel.buffer_info(app.buffer_id).unwrap().is_dirty);

    // Repeat and confirm with 'y' -> file is created and opened
    app.handle_key(key(KeyCode::Char('n')));
    for ch in "brand_new.rs".chars() {
        app.handle_key(key(KeyCode::Char(ch)));
    }
    app.handle_key(key(KeyCode::Enter));
    app.handle_key(key(KeyCode::Char('y')));
    assert!(target.exists());
    assert!(!app.kernel.buffer_info(app.buffer_id).unwrap().is_dirty);

    // Deliver LSP decorations via KernelInbox and verify status bar renders E:1 W:1
    let rev = app.kernel.buffer_info(app.buffer_id).unwrap().rev;
    app.kernel.inbox().send(dream_kernel::InboxMessage::SetDecorations {
        component_id: app.lsp_component_id,
        buffer_id: app.buffer_id,
        rev,
        items: vec![
            dream_kernel::DecorationItem {
                range: 0..0,
                kind: dream_kernel::DecorationKind::Error,
                message: Some("err".into()),
            },
            dream_kernel::DecorationItem {
                range: 0..0,
                kind: dream_kernel::DecorationKind::Warning,
                message: Some("warn".into()),
            },
        ],
    }).unwrap();
    assert_eq!(app.kernel.pump_inbox(), 1);
    let backend = TestBackend::new(100, 20);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|f| dream_tui::ui::render(&mut app, f)).unwrap();
    let rendered = format!("{:?}", terminal.backend().buffer());
    assert!(rendered.contains("E:1 W:1"), "status bar should show E:1 W:1");
}

#[test]
fn test_tui_v023_f5_enables_large_file_editing() {
    let dir = tempfile::tempdir().unwrap();
    let rec_dir = dir.path().join("rec");
    let big = dir.path().join("big65m.txt");
    // 65 MiB sparse/zero-filled ASCII file -> opens as LargeFileReadOnly
    let chunk = vec![b'a'; 1024 * 1024];
    {
        use std::io::Write;
        let mut f = std::fs::File::create(&big).unwrap();
        for _ in 0..65 {
            f.write_all(&chunk).unwrap();
        }
    }
    let mut app = TuiApp::open(Some(big), rec_dir).unwrap();
    assert_eq!(
        app.kernel.buffer_info(app.buffer_id).unwrap().editability,
        dream_kernel::Editability::LargeFileReadOnly
    );
    // Typing before F5 is refused
    app.handle_key(key(KeyCode::Char('Z')));
    assert!(app.status_message.contains("F5"));
    assert!(!app.kernel.buffer_info(app.buffer_id).unwrap().is_dirty);

    // Pressing F5 enables editing
    app.handle_key(key(KeyCode::F(5)));
    assert_eq!(
        app.kernel.buffer_info(app.buffer_id).unwrap().editability,
        dream_kernel::Editability::EditableText
    );
    app.handle_key(key(KeyCode::Char('Z')));
    assert!(app.kernel.buffer_info(app.buffer_id).unwrap().is_dirty);
}

#[cfg(unix)]
#[test]
fn test_tui_v024_lsp_args_and_live_did_change_on_edit() {
    let dir = tempfile::tempdir().unwrap();
    let rec_dir = dir.path().join("rec");
    let file = dir.path().join("hello.rs");
    let log_file = dir.path().join("lsp.log");
    std::fs::write(&file, "fn a() {}\n").unwrap();

    // Small sh script passed as an argument to `sh` (proving --lsp-arg works without a shebang)
    let script = format!("cat > {}", log_file.display());
    let mut app = TuiApp::open(Some(file), rec_dir).unwrap();
    app.attach_lsp("sh", &["-c".to_owned(), script]).unwrap();

    // Edit and undo -> must send live textDocument/didChange notifications
    app.handle_key(key(KeyCode::Char('X')));
    app.handle_key(ctrl('z'));
    // Drop app to trigger shutdown/exit and close stdin so `cat` exits cleanly
    drop(app);

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    let mut logged = String::new();
    while std::time::Instant::now() < deadline {
        if let Ok(s) = std::fs::read_to_string(&log_file)
            && s.contains("textDocument/didChange")
        {
            logged = s;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert!(
        logged.contains("textDocument/didOpen"),
        "expected didOpen in LSP wire log"
    );
    assert!(
        logged.contains("textDocument/didChange"),
        "expected live didChange in LSP wire log"
    );
    assert!(
        logged.contains("Xfn a() {}"),
        "expected edited text in didChange payload"
    );
}

#[test]
fn test_tui_v031_background_update_prompt_controls() {
    let dir = tempfile::tempdir().unwrap();
    let rec_dir = dir.path().join("rec");
    let file = dir.path().join("note.txt");
    std::fs::write(&file, "hello\n").unwrap();

    let mut app = TuiApp::open(Some(file), rec_dir).unwrap();
    let prefs_path = dir.path().join("update-prefs");
    app.update_prefs_path = prefs_path.clone();

    // 0. Non-modal notification: notify_update_available MUST NOT hijack typing or coalescing!
    app.notify_update_available("v0.3.2".to_owned());
    assert_eq!(app.available_update.as_deref(), Some("v0.3.2"));
    assert!(matches!(app.prompt, dream_tui::PromptState::None));
    assert!(app.can_coalesce_plain_char());
    app.insert_coalesced_chars("uid");
    assert_eq!(
        app.kernel.read_bytes(app.buffer_id, None, 0..9).unwrap(),
        b"uidhello\n"
    );
    app.handle_key(ctrl('z'));
    assert!(!app.kernel.buffer_info(app.buffer_id).unwrap().is_dirty);

    // 1. Press F8 to explicitly open update prompt -> [I] ignores this release
    app.handle_key(key(KeyCode::F(8)));
    assert!(matches!(
        app.prompt,
        dream_tui::PromptState::UpdateAvailable { ref latest_tag } if latest_tag == "v0.3.2"
    ));
    let quit = app.handle_key(key(KeyCode::Char('i')));
    assert!(!quit);
    assert!(matches!(app.prompt, dream_tui::PromptState::None));
    assert!(app.available_update.is_none());
    let prefs = dream_tui::update::load_update_prefs(&prefs_path);
    assert_eq!(prefs.ignored_tag.as_deref(), Some("v0.3.2"));
    assert!(!prefs.disabled);
    assert!(!dream_tui::update::should_notify_update(
        "v0.3.1", "v0.3.2", &prefs
    ));
    assert!(dream_tui::update::should_notify_update(
        "v0.3.1", "v0.3.3", &prefs
    ));

    // 2. Disable future checks -> persists disabled=true and dismisses prompt
    app.notify_update_available("v0.3.3".to_owned());
    app.handle_key(key(KeyCode::F(8)));
    let quit = app.handle_key(key(KeyCode::Char('d')));
    assert!(!quit);
    assert!(matches!(app.prompt, dream_tui::PromptState::None));
    assert!(app.available_update.is_none());
    let prefs = dream_tui::update::load_update_prefs(&prefs_path);
    assert!(prefs.disabled);
    assert!(!dream_tui::update::should_notify_update(
        "v0.3.1", "v0.3.4", &prefs
    ));

    // 3. [U]pdate refused while buffer is dirty, accepted once clean
    app.handle_key(key(KeyCode::Char('!')));
    assert!(app.kernel.buffer_info(app.buffer_id).unwrap().is_dirty);
    app.notify_update_available("v0.3.4".to_owned());
    app.handle_key(key(KeyCode::F(8)));
    let quit = app.handle_key(key(KeyCode::Char('u')));
    assert!(!quit, "must refuse to quit for update when buffer is dirty");
    assert!(!app.update_requested);
    assert!(app.status_message.contains("Save edits first"));

    // Undo to return to clean state, then accept update via F8 -> [U]
    app.handle_key(ctrl('z'));
    assert!(!app.kernel.buffer_info(app.buffer_id).unwrap().is_dirty);
    app.notify_update_available("v0.3.4".to_owned());
    app.handle_key(key(KeyCode::F(8)));
    let quit = app.handle_key(key(KeyCode::Char('u')));
    assert!(quit, "clean buffer [U] must exit TUI to run updater");
    assert!(app.update_requested);
}
