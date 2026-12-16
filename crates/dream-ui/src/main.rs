#![forbid(unsafe_code)]

//! Dream native desktop IDE (`dream-ui`) — GPUI `0.3.0` shell over `dream-workbench` & `dream-sdk`.

mod app;
mod editor_canvas;
mod menubar;
mod readers;
mod theme_bridge;

use crate::app::{DreamApp, register_keybindings};
use gpui::{
    AppContext, Bounds, Focusable, Size, TitlebarOptions, WindowBounds, WindowOptions, px, size,
};
use gpui_platform::application;
use std::path::PathBuf;

fn parse_cli_args() -> (PathBuf, Vec<PathBuf>) {
    let mut files = Vec::new();
    let mut workspace_root: Option<PathBuf> = None;

    for raw in std::env::args().skip(1) {
        if raw.starts_with('-') {
            continue;
        }
        let path = PathBuf::from(&raw);
        if path.is_dir() {
            workspace_root = Some(path);
        } else {
            if workspace_root.is_none()
                && let Some(parent) = path.parent()
                && !parent.as_os_str().is_empty()
                && parent.is_dir()
            {
                workspace_root = Some(parent.to_path_buf());
            }
            files.push(path);
        }
    }

    let root = workspace_root
        .or_else(|| std::env::current_dir().ok())
        .unwrap_or_else(|| PathBuf::from("."));
    (root, files)
}

fn main() {
    let (workspace_root, initial_files) = parse_cli_args();

    application().run(move |cx| {
        register_keybindings(cx);

        let bounds = Bounds::centered(None, size(px(1280.0), px(800.0)), cx);
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            window_min_size: Some(Size {
                width: px(400.0),
                height: px(300.0),
            }),
            titlebar: Some(TitlebarOptions {
                title: Some("Dream".into()),
                appears_transparent: false,
                traffic_light_position: None,
            }),
            ..Default::default()
        };

        let open_task = cx.open_window(options, |window, cx| {
            cx.new(|cx| {
                let mut app = DreamApp::new(workspace_root, window, cx);
                for file in initial_files {
                    app.workbench.open_file_async(file);
                }
                app
            })
        });
        cx.spawn(async move |cx| {
            match open_task.await {
                Ok(window) => {
                    let _ = window.update(cx, |view, window, cx| {
                        window.focus(&view.focus_handle(cx), cx);
                        cx.activate(true);
                        cx.notify();
                    });
                }
                Err(err) => {
                    eprintln!("dream-ui: failed to open GPUI window: {err:#}");
                }
            }
        })
        .detach();
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::{AllowLargeEdit, Backspace, Escape, Save, ToggleSidebar};
    use dream_sdk::buffer::Editability;
    use dream_workbench::layout::{Breakpoint, FocusTarget};
    use gpui::{
        EntityInputHandler, Font, FontWeight, SharedString, TestAppContext, TextRun,
        VisualTestContext, WindowBounds, WindowOptions, hsla,
    };
    use std::io::Write;
    use std::time::{Duration, Instant};

    /// Milestone 0 Gate 2: Prove GPUI `shape_line`, `x_for_index`, and `closest_index_for_x`
    /// accuracy across ASCII, combining/accented Latin (`é`), 4-byte emoji (`🦀`), CJK (`日本語`),
    /// and tabs under headless `TestAppContext`.
    #[gpui::test]
    async fn test_shaping_hit_test_unicode_cjk_tabs(cx: &mut TestAppContext) {
        cx.executor().allow_parking();

        let dir = std::env::temp_dir().join(format!("dream-ui-shape-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let dir_clone = dir.clone();

        let window = cx
            .update(|cx| {
                cx.open_window(WindowOptions::default(), |window, cx| {
                    cx.new(|cx| DreamApp::new(dir_clone, window, cx))
                })
            })
            .await
            .unwrap();
        let mut cx = VisualTestContext::from_window(window.into(), cx);

        cx.update(|window, _cx| {
            let sample = SharedString::from("ab\tcé🦀日本語z");
            let font = Font {
                family: SharedString::from("monospace"),
                features: Default::default(),
                fallbacks: None,
                weight: FontWeight::NORMAL,
                style: Default::default(),
            };
            let run = TextRun {
                len: sample.len(),
                font,
                color: hsla(0.0, 0.0, 1.0, 1.0),
                background_color: None,
                underline: None,
                strikethrough: None,
            };
            let shaped = window
                .text_system()
                .shape_line(sample.clone(), px(14.0), &[run], None);
            assert_eq!(shaped.len(), sample.len());

            // Verify monotonic x_for_index and valid UTF-8 boundary round-trip for every char boundary
            let mut prev_x = px(-1.0);
            for (idx, _) in sample.char_indices() {
                let x = shaped.x_for_index(idx);
                assert!(
                    x >= prev_x,
                    "x_for_index regressed at byte {idx}: {x:?} < {prev_x:?}"
                );
                let hit = shaped.closest_index_for_x(x);
                assert!(
                    sample.is_char_boundary(hit),
                    "closest_index_for_x({x:?}) returned non-boundary {hit}"
                );
                prev_x = x;
            }
            let end_x = shaped.x_for_index(sample.len());
            assert!(end_x >= prev_x);
            assert!(sample.is_char_boundary(shaped.closest_index_for_x(end_x)));
        });

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Milestone 0 Gate 3 + Milestone 1–2:
    /// Headless `VisualTestContext` proving:
    /// - Zero-polling `RedrawCoalescer -> bounded(1) -> cx.notify()` async file open
    /// - Non-mutating IME preedit (`replace_and_mark_text_in_range` = ZERO dirty / ZERO edits)
    /// - IME commit + Unicode typing (`é🦀`) + backspace over `🦀`
    /// - Async `Ctrl+S` save committing to disk cleanly via wake bridge
    #[gpui::test]
    async fn test_headless_async_open_typing_ime_and_zero_polling_save(cx: &mut TestAppContext) {
        cx.executor().allow_parking();

        let dir = std::env::temp_dir().join(format!(
            "dream-ui-e2e-{}-{}",
            std::process::id(),
            Instant::now().elapsed().as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let file_path = dir.join("hello.txt");
        std::fs::write(&file_path, "hello\n").unwrap();

        let dir_clone = dir.clone();
        let window = cx
            .update(|cx| {
                register_keybindings(cx);
                cx.open_window(WindowOptions::default(), |window, cx| {
                    cx.new(|cx| DreamApp::new(dir_clone, window, cx))
                })
            })
            .await
            .unwrap();
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        let app = window.root(&mut cx).unwrap();

        // Dispatch off-thread open
        let path_clone = file_path.clone();
        app.update(&mut cx, |app, _cx| {
            app.workbench.open_file_async(path_clone);
        });

        // Wait for zero-polling foreground wake bridge to attach the opened file
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            cx.run_until_parked();
            let attached = app.read_with(&cx, |app, _| {
                app.workbench
                    .active_buffer_info()
                    .and_then(|i| i.path)
                    .as_deref()
                    == Some(file_path.as_path())
            });
            if attached {
                break;
            }
            assert!(Instant::now() < deadline, "timed out waiting for async open");
            std::thread::sleep(Duration::from_millis(10));
        }

        // Verify wake bridge fired without any polling loop
        let wakes_after_open = app.read_with(&cx, |app, _| app.wake_count);
        assert!(wakes_after_open >= 1, "RedrawCoalescer bridge must wake UI");

        // 1. Non-mutating IME preedit must NOT dirty buffer or mutate kernel text
        app.update_in(&mut cx, |app, window, cx| {
            app.replace_and_mark_text_in_range(None, "nihon", Some(5..5), window, cx);
        });
        let (dirty_during_ime, has_preedit, raw_during_ime) = app.read_with(&cx, |app, _| {
            let info = app.workbench.active_buffer_info().unwrap();
            let id = app.workbench.active_tab().unwrap().buffer_id;
            let bytes = app
                .workbench
                .kernel
                .read_bytes(id, None, 0..info.byte_len)
                .unwrap();
            (
                info.is_dirty,
                app.workbench.active_tab().unwrap().view.preedit.is_some(),
                String::from_utf8(bytes).unwrap(),
            )
        });
        assert!(!dirty_during_ime, "IME preedit must NOT mark buffer dirty");
        assert!(has_preedit, "IME preedit overlay must be active");
        assert_eq!(raw_during_ime, "hello\n");

        // 2. Commit IME text + type Unicode `é🦀` + Backspace (removes only `🦀`)
        app.update_in(&mut cx, |app, window, cx| {
            app.replace_text_in_range(None, "日", window, cx);
            app.replace_text_in_range(None, "é🦀", window, cx);
        });
        let focus = app.read_with(&cx, |app, _| app.focus_handle.clone());
        cx.update(|window, cx| {
            focus.dispatch_action(&Backspace, window, cx);
            focus.dispatch_action(&Save, window, cx);
        });

        // Wait for async save to commit cleanly
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            cx.run_until_parked();
            let clean = app.read_with(&cx, |app, _| {
                app.workbench
                    .active_buffer_info()
                    .is_some_and(|i| !i.is_dirty)
            });
            if clean {
                break;
            }
            assert!(Instant::now() < deadline, "timed out waiting for async save");
            std::thread::sleep(Duration::from_millis(10));
        }

        let on_disk = std::fs::read_to_string(&file_path).unwrap();
        assert_eq!(on_disk, "日éhello\n");

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Proves >64 MiB paged file opens read-only in GPUI with `line_count_exact == false`
    /// (`<N>+ lines` in status bar), unlocks on `F5` (`AllowLargeEdit`), edits, and saves atomically!
    #[gpui::test]
    async fn test_headless_70mib_large_file_readonly_f5_unlock_and_save(cx: &mut TestAppContext) {
        cx.executor().allow_parking();

        let dir = std::env::temp_dir().join(format!("dream-ui-70mib-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let big_path = dir.join("big70.log");
        {
            let mut f = std::fs::File::create(&big_path).unwrap();
            let chunk = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcde\n".repeat(1024); // 64 KiB
            for _ in 0..1120 {
                // 1120 * 64 KiB = 70 MiB
                f.write_all(chunk.as_bytes()).unwrap();
            }
            f.flush().unwrap();
        }

        let dir_clone = dir.clone();
        let window = cx
            .update(|cx| {
                register_keybindings(cx);
                cx.open_window(WindowOptions::default(), |window, cx| {
                    cx.new(|cx| DreamApp::new(dir_clone, window, cx))
                })
            })
            .await
            .unwrap();
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        let app = window.root(&mut cx).unwrap();

        let path_clone = big_path.clone();
        app.update(&mut cx, |app, _cx| {
            app.workbench.open_file_async(path_clone);
        });

        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            cx.run_until_parked();
            let attached = app.read_with(&cx, |app, _| {
                app.workbench
                    .active_buffer_info()
                    .and_then(|i| i.path)
                    .as_deref()
                    == Some(big_path.as_path())
            });
            if attached {
                break;
            }
            assert!(Instant::now() < deadline, "timed out opening 70 MiB file");
            std::thread::sleep(Duration::from_millis(10));
        }

        let (editability, exact, status_labels) = app.read_with(&cx, |app, _| {
            let info = app.workbench.active_buffer_info().unwrap();
            let labels: Vec<String> = app
                .workbench
                .visible_status_items()
                .into_iter()
                .map(|s| s.label)
                .collect();
            (info.editability, info.line_count_exact, labels)
        });
        assert_eq!(editability, Editability::LargeFileReadOnly);
        assert!(!exact, "70 MiB paged buffer starts with partial line count");
        assert!(
            status_labels.iter().any(|l| l.ends_with("+ lines")),
            "Status bar must show `<N>+ lines` when !line_count_exact, got {status_labels:?}"
        );

        // Press F5 -> insert prefix -> Ctrl+S save
        let focus = app.read_with(&cx, |app, _| app.focus_handle.clone());
        cx.update(|window, cx| {
            focus.dispatch_action(&AllowLargeEdit, window, cx);
        });
        app.update_in(&mut cx, |app, window, cx| {
            app.replace_text_in_range(None, "GPUI_OK:", window, cx);
        });
        cx.update(|window, cx| {
            focus.dispatch_action(&Save, window, cx);
        });

        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            cx.run_until_parked();
            let clean = app.read_with(&cx, |app, _| {
                app.workbench
                    .active_buffer_info()
                    .is_some_and(|i| !i.is_dirty)
            });
            if clean {
                break;
            }
            assert!(Instant::now() < deadline, "timed out saving 70 MiB file");
            std::thread::sleep(Duration::from_millis(20));
        }

        // Verify edited header bytes landed cleanly on disk
        let mut f = std::fs::File::open(&big_path).unwrap();
        let mut head = [0u8; 16];
        std::io::Read::read_exact(&mut f, &mut head).unwrap();
        assert!(head.starts_with(b"GPUI_OK:01234567"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Proves Compact `< 720 px` overlay drawer + `Esc` focus restore, content-hashed
    /// `ByteLruCache` hits across frames, and `FrameTimeHistogram` recording.
    #[gpui::test]
    async fn test_headless_compact_drawer_and_shape_cache_hits(cx: &mut TestAppContext) {
        cx.executor().allow_parking();

        let dir = std::env::temp_dir().join(format!("dream-ui-compact-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let dir_clone = dir.clone();

        let opts = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                gpui::point(px(0.0), px(0.0)),
                size(px(680.0), px(600.0)),
            ))),
            ..Default::default()
        };
        let window = cx
            .update(|cx| {
                register_keybindings(cx);
                cx.open_window(opts, |window, cx| {
                    cx.new(|cx| DreamApp::new(dir_clone, window, cx))
                })
            })
            .await
            .unwrap();
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        let app = window.root(&mut cx).unwrap();

        // Populate multiple lines and trigger a redraw so shape_cache warms
        app.update_in(&mut cx, |app, window, cx| {
            app.replace_text_in_range(None, "line one\nline two\nline three\n", window, cx);
        });
        cx.refresh().unwrap();

        let (bp, samples, cache_len, hits_before, misses_before) = app.read_with(&cx, |app, _| {
            (
                app.workbench.layout.breakpoint,
                app.workbench.frame_stats().samples,
                app.shape_cache.len(),
                app.shape_cache.hits(),
                app.shape_cache.misses(),
            )
        });
        assert_eq!(bp, Breakpoint::Compact);
        assert!(samples >= 1, "FrameTimeHistogram must record painted frames");
        assert!(cache_len >= 3, "Shape cache should retain shaped viewport lines");

        // Edit ONLY the trailing line -> 3 unchanged lines MUST hit ByteLruCache, only 1 line misses!
        app.update_in(&mut cx, |app, window, cx| {
            app.replace_text_in_range(None, "line four", window, cx);
        });
        cx.refresh().unwrap();
        let (hits_after, misses_after) = app.read_with(&cx, |app, _| {
            (app.shape_cache.hits(), app.shape_cache.misses())
        });
        let delta_hits = hits_after - hits_before;
        let delta_misses = misses_after - misses_before;
        assert!(
            delta_hits >= 3,
            "3 unchanged lines must hit ByteLruCache on single-line edit, got {delta_hits} hits"
        );
        assert_eq!(
            delta_misses, 1,
            "Only the single edited line should miss ByteLruCache, got {delta_misses} misses"
        );

        // Toggle sidebar in Compact -> opens overlay drawer -> Esc dismisses & restores Editor focus
        let focus = app.read_with(&cx, |app, _| app.focus_handle.clone());
        cx.update(|window, cx| {
            focus.dispatch_action(&ToggleSidebar, window, cx);
        });
        assert!(app.read_with(&cx, |app, _| app.workbench.layout.is_sidebar_overlay()));
        assert_eq!(
            app.read_with(&cx, |app, _| app.workbench.layout.focus),
            FocusTarget::Sidebar
        );

        cx.update(|window, cx| {
            focus.dispatch_action(&Escape, window, cx);
        });
        assert!(!app.read_with(&cx, |app, _| app.workbench.layout.is_sidebar_overlay()));
        assert_eq!(
            app.read_with(&cx, |app, _| app.workbench.layout.focus),
            FocusTarget::Editor
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[gpui::test]
    async fn test_simulate_real_keyboard_typing(cx: &mut TestAppContext) {
        cx.executor().allow_parking();

        let dir = std::env::temp_dir().join(format!("dream-ui-keys-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let dir_clone = dir.clone();

        let window = cx
            .update(|cx| {
                register_keybindings(cx);
                cx.open_window(WindowOptions::default(), |window, cx| {
                    cx.new(|cx| DreamApp::new(dir_clone, window, cx))
                })
            })
            .await
            .unwrap();
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        let app = window.root(&mut cx).unwrap();

        // Simulate real OS keystrokes through GPUI's focus + ElementInputHandler pipeline
        cx.simulate_input("abc");
        cx.simulate_keystrokes("backspace");

        let text = app.read_with(&cx, |app, _| {
            let id = app.workbench.active_tab().unwrap().buffer_id;
            let len = app.workbench.active_buffer_info().unwrap().byte_len;
            String::from_utf8(
                app.workbench
                    .kernel
                    .read_bytes(id, None, 0..len)
                    .unwrap(),
            )
            .unwrap()
        });
        assert_eq!(text, "ab", "Real keyboard typing through GPUI must edit active buffer");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[gpui::test]
    async fn test_quick_open_fuzzy_and_command_palette_transition(cx: &mut TestAppContext) {
        cx.executor().allow_parking();

        let dir = std::env::temp_dir().join(format!("dream-ui-qo-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("src")).unwrap();
        let target_file = dir.join("src").join("widget.rs");
        std::fs::write(&target_file, "fn widget() {}\n").unwrap();

        let dir_clone = dir.clone();
        let window = cx
            .update(|cx| {
                register_keybindings(cx);
                cx.open_window(WindowOptions::default(), |window, cx| {
                    cx.new(|cx| DreamApp::new(dir_clone, window, cx))
                })
            })
            .await
            .unwrap();
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        let app = window.root(&mut cx).unwrap();

        // Open Quick Open (Ctrl+P), type '>' -> transitions cleanly to CommandPalette!
        let focus = app.read_with(&cx, |app, _| app.focus_handle.clone());
        cx.update(|window, cx| {
            focus.dispatch_action(&crate::app::QuickOpen, window, cx);
        });
        cx.simulate_input(">");
        assert_eq!(
            app.read_with(&cx, |app, _| app.workbench.layout.overlay),
            dream_workbench::layout::OverlayKind::CommandPalette
        );

        // Backspace on empty palette returns to Quick Open, type "wdg" (fuzzy), Enter opens file!
        cx.simulate_keystrokes("backspace");
        assert_eq!(
            app.read_with(&cx, |app, _| app.workbench.layout.overlay),
            dream_workbench::layout::OverlayKind::QuickOpen
        );
        cx.simulate_input("wdg");
        cx.simulate_keystrokes("enter");

        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            cx.run_until_parked();
            let opened = app.read_with(&cx, |app, _| {
                app.workbench
                    .active_buffer_info()
                    .and_then(|i| i.path)
                    .as_deref()
                    == Some(target_file.as_path())
            });
            if opened {
                break;
            }
            assert!(Instant::now() < deadline, "timed out opening file via Quick Open");
            std::thread::sleep(Duration::from_millis(10));
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[gpui::test]
    async fn test_vscode_editing_ergonomics_multicaret_replace_and_watermark(
        cx: &mut TestAppContext,
    ) {
        cx.executor().allow_parking();

        let dir = std::env::temp_dir().join(format!("dream-ui-ux-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let dir_clone = dir.clone();

        let window = cx
            .update(|cx| {
                register_keybindings(cx);
                cx.open_window(WindowOptions::default(), |window, cx| {
                    cx.new(|cx| DreamApp::new(dir_clone, window, cx))
                })
            })
            .await
            .unwrap();
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        let app = window.root(&mut cx).unwrap();

        // Insert 3 lines and test Ctrl+D multi-caret editing
        app.update_in(&mut cx, |app, window, cx| {
            app.replace_text_in_range(None, "foo bar\nfoo baz\nqux", window, cx);
            app.workbench.active_tab_mut().unwrap().view.set_caret(1); // inside first "foo"
        });
        let focus = app.read_with(&cx, |app, _| app.focus_handle.clone());
        cx.update(|window, cx| {
            focus.dispatch_action(&crate::app::SelectNextOccurrence, window, cx); // selects "foo"
            focus.dispatch_action(&crate::app::SelectNextOccurrence, window, cx); // adds 2nd "foo"
        });
        assert_eq!(
            app.read_with(&cx, |app, _| app.workbench.active_tab().unwrap().view.selections.len()),
            2,
            "Ctrl+D twice should select both occurrences of 'foo'"
        );
        cx.simulate_input("hey");
        let after_d = app.read_with(&cx, |app, _| {
            let id = app.workbench.active_tab().unwrap().buffer_id;
            let len = app.workbench.active_buffer_info().unwrap().byte_len;
            String::from_utf8(app.workbench.kernel.read_bytes(id, None, 0..len).unwrap()).unwrap()
        });
        assert_eq!(after_d, "hey bar\nhey baz\nqux");

        // Test Go to Line (Ctrl+G -> ":3" -> Enter) and Move Line Up (Alt+Up)
        cx.update(|window, cx| {
            focus.dispatch_action(&crate::app::GoToLine, window, cx);
        });
        cx.simulate_input("3");
        cx.simulate_keystrokes("enter");
        cx.update(|window, cx| {
            focus.dispatch_action(&crate::app::MoveLineUp, window, cx);
        });
        let after_move = app.read_with(&cx, |app, _| {
            let id = app.workbench.active_tab().unwrap().buffer_id;
            let len = app.workbench.active_buffer_info().unwrap().byte_len;
            String::from_utf8(app.workbench.kernel.read_bytes(id, None, 0..len).unwrap()).unwrap()
        });
        assert_eq!(after_move, "hey bar\nqux\nhey baz");

        // Test Replace All + single atomic Ctrl+Z undo
        app.update(&mut cx, |app, _| {
            app.workbench.find.query = "hey".to_owned();
            app.workbench.find.replace_text = "yo".to_owned();
            app.workbench.replace_all_matches();
        });
        let after_repl = app.read_with(&cx, |app, _| {
            let id = app.workbench.active_tab().unwrap().buffer_id;
            let len = app.workbench.active_buffer_info().unwrap().byte_len;
            String::from_utf8(app.workbench.kernel.read_bytes(id, None, 0..len).unwrap()).unwrap()
        });
        assert_eq!(after_repl, "yo bar\nqux\nyo baz");

        cx.update(|window, cx| {
            focus.dispatch_action(&crate::app::Undo, window, cx);
        });
        let after_undo = app.read_with(&cx, |app, _| {
            let id = app.workbench.active_tab().unwrap().buffer_id;
            let len = app.workbench.active_buffer_info().unwrap().byte_len;
            String::from_utf8(app.workbench.kernel.read_bytes(id, None, 0..len).unwrap()).unwrap()
        });
        assert_eq!(after_undo, "hey bar\nqux\nhey baz");

        // Closing the last tab (2x Ctrl+W because dirty) reveals empty watermark cleanly
        cx.update(|window, cx| {
            focus.dispatch_action(&crate::app::CloseTab, window, cx);
            focus.dispatch_action(&crate::app::CloseTab, window, cx);
        });
        assert!(app.read_with(&cx, |app, _| app.workbench.tabs.is_empty()));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[gpui::test]
    async fn test_pure_rust_readers_markdown_csv_pdf_json_toml(cx: &mut TestAppContext) {
        use crate::app::{TogglePreview, ToggleSplitPreview};
        use crate::readers::{ReaderKind, TabViewMode};

        cx.executor().allow_parking();

        let dir = std::env::temp_dir().join(format!(
            "dream-ui-readers-{}-{}",
            std::process::id(),
            Instant::now().elapsed().as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();

        let md_path = dir.join("guide.md");
        std::fs::write(
            &md_path,
            "# Dream IDE\n\n- [x] **Markdown** via `pulldown-cmark`\n\n| Col | Val |\n| --- | --- |\n| A | 42 |\n",
        )
        .unwrap();

        let csv_path = dir.join("metrics.csv");
        std::fs::write(&csv_path, "name,score,active\nalpha,98.5,true\nbeta,42.0,false\n").unwrap();

        let json_path = dir.join("config.json");
        std::fs::write(
            &json_path,
            r#"{"editor":"Dream","fast":true,"ports":[8080,9090]}"#,
        )
        .unwrap();

        let toml_path = dir.join("Cargo.toml");
        std::fs::write(
            &toml_path,
            "[package]\nname = \"dream\"\nversion = \"0.5.0\"\n",
        )
        .unwrap();

        // Build a valid minimal PDF file on disk for lopdf extraction
        let pdf_path = dir.join("sample.pdf");
        let mut pdf_bytes = Vec::new();
        pdf_bytes.extend_from_slice(b"%PDF-1.4\n");
        let mut offsets = vec![0usize];
        let mut push_obj = |body: &[u8]| {
            offsets.push(pdf_bytes.len());
            pdf_bytes.extend_from_slice(body);
        };
        push_obj(b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n");
        push_obj(b"2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n");
        push_obj(
            b"3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> >>\nendobj\n",
        );
        let stream = b"BT /F1 18 Tf 72 720 Td (Hello Dream PDF) Tj ET";
        let obj4 = format!(
            "4 0 obj\n<< /Length {} >>\nstream\n{}\nendstream\nendobj\n",
            stream.len(),
            std::str::from_utf8(stream).unwrap()
        );
        push_obj(obj4.as_bytes());
        push_obj(b"5 0 obj\n<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>\nendobj\n");
        let xref_pos = pdf_bytes.len();
        pdf_bytes.extend_from_slice(b"xref\n0 6\n0000000000 65535 f \n");
        for off in offsets.iter().skip(1) {
            pdf_bytes.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
        }
        pdf_bytes.extend_from_slice(
            format!("trailer\n<< /Size 6 /Root 1 0 R >>\nstartxref\n{xref_pos}\n%%EOF\n")
                .as_bytes(),
        );
        std::fs::write(&pdf_path, &pdf_bytes).unwrap();

        let dir_clone = dir.clone();
        let window = cx
            .update(|cx| {
                register_keybindings(cx);
                cx.open_window(WindowOptions::default(), |window, cx| {
                    cx.new(|cx| DreamApp::new(dir_clone, window, cx))
                })
            })
            .await
            .unwrap();
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        let app = window.root(&mut cx).unwrap();
        let focus = app.read_with(&cx, |app, _| app.focus_handle.clone());

        let open_and_wait = |cx: &mut VisualTestContext, path: PathBuf| {
            let p = path.clone();
            app.update(cx, |app, _| {
                app.workbench.open_file_async(p);
            });
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                cx.run_until_parked();
                let ready = app.read_with(cx, |app, _| {
                    app.workbench
                        .active_buffer_info()
                        .and_then(|i| i.path)
                        .as_deref()
                        == Some(path.as_path())
                });
                if ready {
                    break;
                }
                assert!(Instant::now() < deadline, "timed out opening {path:?}");
                std::thread::sleep(Duration::from_millis(10));
            }
            cx.refresh().unwrap();
        };

        // 1. Markdown: defaults to Editor, toggles to SplitPreview (with live edit) and Preview
        open_and_wait(&mut cx, md_path);
        let (md_kind, md_mode) = app.update(&mut cx, |app, _| {
            let (_, k, m) = app.active_view_mode();
            (k, m)
        });
        assert_eq!(md_kind, Some(ReaderKind::Markdown));
        assert_eq!(md_mode, TabViewMode::Editor);

        cx.update(|window, cx| {
            focus.dispatch_action(&ToggleSplitPreview, window, cx);
        });
        cx.refresh().unwrap();
        assert_eq!(
            app.update(&mut cx, |app, _| app.active_view_mode().2),
            TabViewMode::SplitPreview
        );
        // Live edit while SplitPreview is visible
        cx.simulate_input("Live ");
        cx.refresh().unwrap();

        cx.update(|window, cx| {
            focus.dispatch_action(&TogglePreview, window, cx);
        });
        cx.refresh().unwrap();
        assert_eq!(
            app.update(&mut cx, |app, _| app.active_view_mode().2),
            TabViewMode::Preview
        );

        // 2. CSV: auto-opens in streaming Table Preview, toggles cleanly to Code Editor
        open_and_wait(&mut cx, csv_path);
        let (csv_kind, csv_mode) = app.update(&mut cx, |app, _| {
            let (_, k, m) = app.active_view_mode();
            (k, m)
        });
        assert_eq!(csv_kind, Some(ReaderKind::Csv));
        assert_eq!(csv_mode, TabViewMode::Preview);
        cx.update(|window, cx| {
            focus.dispatch_action(&TogglePreview, window, cx);
        });
        cx.refresh().unwrap();
        assert_eq!(
            app.update(&mut cx, |app, _| app.active_view_mode().2),
            TabViewMode::Editor
        );

        // 3. PDF: auto-opens in Preview and extracts text via lopdf into cached PdfDocument
        open_and_wait(&mut cx, pdf_path);
        let (pdf_id, pdf_kind, pdf_mode) = app.update(&mut cx, |app, _| app.active_view_mode());
        assert_eq!(pdf_kind, Some(ReaderKind::Pdf));
        assert_eq!(pdf_mode, TabViewMode::Preview);
        let pdf_text = app.read_with(&cx, |app, _| {
            let st = app.reader_state(pdf_id.unwrap()).unwrap();
            let doc = st.cached_pdf.as_ref().unwrap().2.as_ref().unwrap();
            doc.pages[0].text.clone()
        });
        assert!(
            pdf_text.contains("Hello Dream PDF"),
            "expected lopdf-extracted PDF text, got: {pdf_text:?}"
        );

        // 4. JSON & TOML: detect structured readers and render SplitPreview cleanly
        open_and_wait(&mut cx, json_path);
        assert_eq!(
            app.read_with(&cx, |app, _| app.active_reader_kind()),
            Some(ReaderKind::Json)
        );
        cx.update(|window, cx| {
            focus.dispatch_action(&ToggleSplitPreview, window, cx);
        });
        cx.refresh().unwrap();

        open_and_wait(&mut cx, toml_path);
        assert_eq!(
            app.read_with(&cx, |app, _| app.active_reader_kind()),
            Some(ReaderKind::Toml)
        );
        cx.update(|window, cx| {
            focus.dispatch_action(&TogglePreview, window, cx);
        });
        cx.refresh().unwrap();

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[gpui::test]
    async fn test_vscode_custom_menubar_dropdowns_enablement_and_keyboard_nav(
        cx: &mut TestAppContext,
    ) {
        use crate::app::{Down, Enter, Left, Right};
        use crate::menubar::{MenuEntry, TopMenu, build_menu_entries};

        cx.executor().allow_parking();

        let dir = std::env::temp_dir().join(format!("dream-ui-menubar-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let dir_clone = dir.clone();

        let window = cx
            .update(|cx| {
                register_keybindings(cx);
                cx.open_window(WindowOptions::default(), |window, cx| {
                    cx.new(|cx| DreamApp::new(dir_clone, window, cx))
                })
            })
            .await
            .unwrap();
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        let app = window.root(&mut cx).unwrap();
        let focus = app.read_with(&cx, |app, _| app.focus_handle.clone());

        // Verify File menu dynamic enablement on clean untitled tab
        let (save_enabled, save_all_enabled, revert_enabled) = app.read_with(&cx, |app, _| {
            let items = build_menu_entries(app, TopMenu::File);
            let find = |lbl: &str| {
                items
                    .iter()
                    .find_map(|e| match e {
                        MenuEntry::Item { label, enabled, .. } if label == lbl => Some(*enabled),
                        _ => None,
                    })
                    .unwrap()
            };
            (find("Save"), find("Save All"), find("Revert File"))
        });
        assert!(save_enabled, "Save should be enabled with active tab");
        assert!(!save_all_enabled, "Save All should be disabled when clean");
        assert!(!revert_enabled, "Revert File should be disabled on untitled buffer");

        // Open File menu, render dropdown, switch with Right/Left, invoke New Text File with Down+Enter
        app.update(&mut cx, |app, cx| {
            app.menubar.open(TopMenu::File);
            cx.notify();
        });
        cx.refresh().unwrap();

        cx.update(|window, cx| {
            focus.dispatch_action(&Right, window, cx);
        });
        assert_eq!(
            app.read_with(&cx, |app, _| app.menubar.open_menu),
            Some(TopMenu::Edit)
        );
        cx.refresh().unwrap();

        cx.update(|window, cx| {
            focus.dispatch_action(&Left, window, cx);
            focus.dispatch_action(&Down, window, cx); // highlights "New Text File"
            focus.dispatch_action(&Enter, window, cx); // executes it & closes menu
        });
        cx.refresh().unwrap();
        assert!(!app.read_with(&cx, |app, _| app.menubar.is_open()));
        assert_eq!(
            app.read_with(&cx, |app, _| app.workbench.tabs.len()),
            2,
            "File > New Text File should create a second tab"
        );

        // Escape dismisses open menu
        app.update(&mut cx, |app, cx| {
            app.menubar.open(TopMenu::View);
            cx.notify();
        });
        cx.refresh().unwrap();
        cx.update(|window, cx| {
            focus.dispatch_action(&Escape, window, cx);
        });
        assert!(!app.read_with(&cx, |app, _| app.menubar.is_open()));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_large_file_scrollbar_geometry_stable_and_monotonic() {
        use crate::editor_canvas::scrollbar_geometry;

        // 1. Lazily-paged 500 MiB file (!line_count_exact): growing scanned line count must NOT
        //    shrink or bounce the scrollbar thumb at a fixed byte offset!
        let byte_len = 500 * 1024 * 1024;
        let byte_pos = 125 * 1024 * 1024; // 25% into the file
        let (top_a, h_a) =
            scrollbar_geometry(600.0, 1_000, 30, 500, byte_pos, byte_len, false).unwrap();
        let (top_b, h_b) =
            scrollbar_geometry(600.0, 2_500_000, 30, 500, byte_pos, byte_len, false).unwrap();
        assert!((top_a - top_b).abs() < 0.01, "thumb top must not bounce");
        assert!((h_a - h_b).abs() < 0.01, "thumb height must not shrink/bounce");
        assert!(
            ((top_a / (600.0 - h_a)) - 0.25).abs() < 0.01,
            "thumb must sit at 25% of usable track"
        );

        // 2. Exact 20-million-line file (f64 precision): strictly monotonic from 0% to 100%
        let (t0, h0) = scrollbar_geometry(600.0, 20_000_000, 30, 0, 0, 0, true).unwrap();
        let (t50, _) =
            scrollbar_geometry(600.0, 20_000_000, 30, 10_000_000, 0, 0, true).unwrap();
        let (t100, h100) =
            scrollbar_geometry(600.0, 20_000_000, 30, 19_999_970, 0, 0, true).unwrap();
        assert_eq!(t0, 0.0);
        assert!(t50 > t0 && t100 > t50);
        assert!(((t100 + h100) - 600.0).abs() < 0.01);
        assert!(h0 >= 28.0);
    }
}
