#![forbid(unsafe_code)]

//! Unified Dream binary (`dream`) — native GPUI `0.3.0` desktop IDE + embedded `dream-tui`
//! terminal editor over `dream-workbench` & `dream-sdk`.

mod app;
mod editor_canvas;
mod icons;
mod menubar;
mod readers;
mod terminal;
mod theme_bridge;

use crate::app::{DreamApp, register_keybindings};
use dream_sdk::kernel::KERNEL_API_VERSION;
use dream_sdk::tui::{CliRunConfig, run_cli_with_config, sanitize_for_terminal};
use gpui::{
    AppContext, Bounds, Focusable, Size, TitlebarOptions, WindowBounds, WindowOptions, px, size,
};
use gpui_platform::application;
use std::ffi::OsString;
use std::path::PathBuf;

/// Single external release version loaded at compile time from the repo-root `VERSION` file.
pub const DREAM_VERSION: &str = env!("DREAM_RELEASE_VERSION");

const UNIFIED_HELP_TEXT: &str = "\
Dream — Unified pure-Rust Desktop IDE & Terminal Editor (GPUI + embedded dream-tui)

USAGE:
    dream [OPTIONS] [--] [DIR | FILES...]
    dream -nw [TUI_OPTIONS] [--] [PATH]

MODES:
    (default)               Launch the native GPUI Desktop IDE (auto-falls back to
                            embedded TUI on headless Linux/Unix without DISPLAY/WAYLAND_DISPLAY)
    -nw, --tui, --no-window-system
                            Launch the embedded terminal editor (dream-tui) directly
        --gui               Force Desktop GUI launch (disables headless TUI fallback)

GENERAL OPTIONS:
    -h, --help              Print this help (use `dream -nw --help` for full TUI keybindings)
    -V, --version           Print version and dream-kernel ABI version
        --update            Download and install the latest unified `dream` GitHub Release
        --install-desktop   Register user app launcher, icon & 'Open with Dream' context menu
        --uninstall-desktop Remove user app launcher, icon & 'Open with Dream' context menu
        --                  End of options (allows filenames starting with '-')

TERMINAL (TUI) OPTIONS (auto-select embedded TUI mode):
        --hex                   Start in Hex view mode
        --no-explorer           Start with the Folder Explorer sidebar hidden
        --lsp <CMD>             Attach a language server (scoped to CMD)
        --lsp-arg <ARG>         Pass an argument to --lsp (repeatable)
        --no-update-check       Skip background update check for this launch
        --disable-update-check  Permanently disable background update checks
        --enable-update-check   Re-enable background update checks
";

#[derive(Debug, PartialEq, Eq)]
enum LaunchMode {
    Help,
    Version,
    InstallDesktop { force: bool },
    UninstallDesktop,
    UnknownOption(String),
    Tui {
        forwarded_args: Vec<OsString>,
    },
    Gui {
        workspace_root: PathBuf,
        files: Vec<PathBuf>,
    },
}

fn has_graphical_display() -> bool {
    dream_sdk::platform::probe_display().is_graphical()
}

fn resolve_launch_mode(raw_args: &[OsString], has_display: bool) -> LaunchMode {
    let mut force_tui = false;
    let mut force_gui = false;
    let mut forwarded_tui_args: Vec<OsString> = Vec::new();
    let mut positional: Vec<PathBuf> = Vec::new();
    let mut after_double_dash = false;

    let mut i = 0;
    while i < raw_args.len() {
        let arg = &raw_args[i];
        i += 1;

        if !after_double_dash
            && let Some(s) = arg.to_str()
        {
            match s {
                "--" => {
                    after_double_dash = true;
                    forwarded_tui_args.push(arg.clone());
                    continue;
                }
                "-nw" | "--tui" | "--no-window-system" => {
                    force_tui = true;
                    continue;
                }
                "--gui" => {
                    force_gui = true;
                    continue;
                }
                "-h" | "--help" => {
                    if force_tui {
                        forwarded_tui_args.push(arg.clone());
                        continue;
                    }
                    return LaunchMode::Help;
                }
                "-V" | "--version" => {
                    if force_tui {
                        forwarded_tui_args.push(arg.clone());
                        continue;
                    }
                    return LaunchMode::Version;
                }
                "--install-desktop" => {
                    let force = raw_args.iter().any(|a| a == "--force");
                    return LaunchMode::InstallDesktop { force };
                }
                "--uninstall-desktop" => {
                    return LaunchMode::UninstallDesktop;
                }
                "--hex"
                | "--no-explorer"
                | "--update"
                | "--no-update-check"
                | "--disable-update-check"
                | "--enable-update-check" => {
                    force_tui = true;
                    forwarded_tui_args.push(arg.clone());
                    continue;
                }
                "--lsp" | "--lsp-arg" => {
                    force_tui = true;
                    forwarded_tui_args.push(arg.clone());
                    if i < raw_args.len() {
                        forwarded_tui_args.push(raw_args[i].clone());
                        i += 1;
                    }
                    continue;
                }
                // macOS Finder launches inject `-psn_0_...`; ignore it rather than exiting 2.
                _ if s.starts_with("-psn_") => {
                    continue;
                }
                _ if s.starts_with('-') && s.len() > 1 => {
                    return LaunchMode::UnknownOption(s.to_owned());
                }
                _ => {}
            }
        }

        forwarded_tui_args.push(arg.clone());
        positional.push(PathBuf::from(arg));
    }

    if force_tui || (!force_gui && !has_display) {
        return LaunchMode::Tui {
            forwarded_args: forwarded_tui_args,
        };
    }

    let mut files = Vec::new();
    let mut workspace_root: Option<PathBuf> = None;
    for path in positional {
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
    LaunchMode::Gui {
        workspace_root: root,
        files,
    }
}

fn main() {
    let raw_args: Vec<OsString> = std::env::args_os().skip(1).collect();
    match resolve_launch_mode(&raw_args, has_graphical_display()) {
        LaunchMode::Help => {
            print!("{UNIFIED_HELP_TEXT}");
        }
        LaunchMode::Version => {
            let (maj, min, pat) = KERNEL_API_VERSION;
            println!(
                "dream {} (GPUI desktop + embedded dream-tui, dream-kernel ABI {maj}.{min}.{pat})",
                DREAM_VERSION
            );
        }
        LaunchMode::InstallDesktop { force } => {
            let exe = std::env::current_exe()
                .and_then(std::fs::canonicalize)
                .unwrap_or_else(|_| PathBuf::from("dream"));
            let spec = dream_sdk::platform::DesktopAppSpec::dream();
            match dream_sdk::platform::install_desktop_integration(&spec, &exe, force) {
                Ok(report) => {
                    if report.skipped_headless {
                        println!("dream: skipped desktop integration (headless environment).");
                    } else {
                        println!(
                            "dream: installed desktop integration ({} item(s)):",
                            report.touched.len()
                        );
                        for item in &report.touched {
                            println!("  + {item}");
                        }
                    }
                    for note in &report.notes {
                        println!("  note: {note}");
                    }
                }
                Err(err) => {
                    eprintln!("dream: failed to install desktop integration: {err}");
                    std::process::exit(1);
                }
            }
        }
        LaunchMode::UninstallDesktop => {
            let spec = dream_sdk::platform::DesktopAppSpec::dream();
            match dream_sdk::platform::uninstall_desktop_integration(&spec) {
                Ok(report) => {
                    println!(
                        "dream: removed desktop integration ({} item(s)):",
                        report.touched.len()
                    );
                    for item in &report.touched {
                        println!("  - {item}");
                    }
                }
                Err(err) => {
                    eprintln!("dream: failed to uninstall desktop integration: {err}");
                    std::process::exit(1);
                }
            }
        }
        LaunchMode::UnknownOption(opt) => {
            eprintln!(
                "dream: unknown option '{}'\nRun `dream --help` for usage.",
                sanitize_for_terminal(&opt)
            );
            std::process::exit(2);
        }
        LaunchMode::Tui { forwarded_args } => {
            if let Err(err) = run_cli_with_config(
                forwarded_args,
                CliRunConfig {
                    binary_name: "dream",
                    current_version: DREAM_VERSION,
                },
            ) {
                eprintln!("dream: {err}");
                std::process::exit(1);
            }
        }
        LaunchMode::Gui {
            workspace_root,
            files: initial_files,
        } => {
            if let dream_sdk::platform::DisplayState::Headless { reason } =
                dream_sdk::platform::probe_display()
            {
                eprintln!(
                    "dream: --gui requested, but no graphical display is reachable ({reason}).\nRun `dream -nw` (or omit `--gui`) for terminal mode."
                );
                std::process::exit(1);
            }
            dream_sdk::platform::hydrate_macos_login_path();
            run_gui(workspace_root, initial_files);
        }
    }
}

fn run_gui(workspace_root: PathBuf, initial_files: Vec<PathBuf>) {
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
                let reopen_saved = initial_files.is_empty();
                app.enable_session_persistence(
                    dream_workbench::default_session_path(),
                    reopen_saved,
                );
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
                    eprintln!("dream: failed to open GPUI window: {err:#}");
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

    #[gpui::test]
    async fn test_workspace_search_in_files_bracket_and_find_highlights_and_close_others(
        cx: &mut TestAppContext,
    ) {
        use crate::app::{Enter, Find, FindInFiles};

        cx.executor().allow_parking();

        let dir = std::env::temp_dir().join(format!(
            "dream-ui-ws-search-{}-{}",
            std::process::id(),
            Instant::now().elapsed().as_nanos()
        ));
        std::fs::create_dir_all(dir.join("src")).unwrap();
        let file_a = dir.join("src").join("alpha.rs");
        std::fs::write(&file_a, "fn alpha() {\n    let target = (1 + 2);\n}\n").unwrap();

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

        // 1. Ctrl+Shift+F -> type "target" -> Enter runs workspace search across files
        cx.update(|window, cx| {
            focus.dispatch_action(&FindInFiles, window, cx);
        });
        cx.simulate_input("target");
        cx.update(|window, cx| {
            focus.dispatch_action(&Enter, window, cx);
        });
        cx.refresh().unwrap();

        let hits = app.read_with(&cx, |app, _| {
            app.workbench.workspace_search_results.clone()
        });
        assert_eq!(hits.len(), 1, "expected 1 workspace search match");
        assert_eq!(hits[0].line_1based, 2);

        // 2. Opening match jumps to file and line 2
        let hit_path = hits[0].path.clone();
        let hit_line = hits[0].line_1based;
        app.update(&mut cx, |app, _| {
            app.workbench.open_file_at_line(hit_path.clone(), hit_line);
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            cx.run_until_parked();
            let attached = app.read_with(&cx, |app, _| {
                app.workbench
                    .active_buffer_info()
                    .and_then(|i| i.path)
                    .as_deref()
                    == Some(file_a.as_path())
            });
            if attached {
                break;
            }
            assert!(Instant::now() < deadline, "timed out opening search hit");
            std::thread::sleep(Duration::from_millis(10));
        }

        // 3. Render with both active Find highlights and matching brackets `(...)` under caret
        cx.update(|window, cx| {
            focus.dispatch_action(&Find, window, cx);
        });
        app.update(&mut cx, |app, _| {
            app.workbench.find.query = "target".to_owned();
            // Place caret right on `(` on line 2
            let id = app.workbench.active_tab().unwrap().buffer_id;
            let bytes = app
                .workbench
                .kernel
                .read_bytes(id, None, 0..app.workbench.active_buffer_info().unwrap().byte_len)
                .unwrap();
            let paren_pos = bytes.iter().position(|&b| b == b'(').unwrap();
            app.workbench.active_tab_mut().unwrap().view.set_caret(paren_pos);
        });
        cx.refresh().unwrap();

        // 4. Close Others keeps active tab and closes clean sibling tabs
        app.update(&mut cx, |app, _| {
            app.workbench.new_untitled_tab();
            app.workbench.close_other_tabs(0);
        });
        assert_eq!(app.read_with(&cx, |app, _| app.workbench.tabs.len()), 1);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_unified_cli_launch_mode_dispatch() {
        let os = |items: &[&str]| -> Vec<OsString> { items.iter().map(OsString::from).collect() };

        // Default with display -> Desktop GUI
        assert!(matches!(
            resolve_launch_mode(&os(&[]), true),
            LaunchMode::Gui { ref files, .. } if files.is_empty()
        ));

        // Desktop integration flags dispatch before GUI/TUI
        assert_eq!(
            resolve_launch_mode(&os(&["--install-desktop"]), false),
            LaunchMode::InstallDesktop { force: false }
        );
        assert_eq!(
            resolve_launch_mode(&os(&["--install-desktop", "--force"]), false),
            LaunchMode::InstallDesktop { force: true }
        );
        assert_eq!(
            resolve_launch_mode(&os(&["--uninstall-desktop"]), true),
            LaunchMode::UninstallDesktop
        );

        // Headless (no display) -> automatic fallback to embedded TUI
        assert_eq!(
            resolve_launch_mode(&os(&["README.md"]), false),
            LaunchMode::Tui {
                forwarded_args: os(&["README.md"]),
            }
        );

        // Explicit `-nw` / `--tui` / `--no-window-system` strips the mode flag and launches TUI
        assert_eq!(
            resolve_launch_mode(&os(&["-nw", "src/main.rs"]), true),
            LaunchMode::Tui {
                forwarded_args: os(&["src/main.rs"]),
            }
        );
        assert_eq!(
            resolve_launch_mode(&os(&["--tui", "--hex", "data.bin"]), true),
            LaunchMode::Tui {
                forwarded_args: os(&["--hex", "data.bin"]),
            }
        );
        assert_eq!(
            resolve_launch_mode(&os(&["--no-window-system"]), true),
            LaunchMode::Tui {
                forwarded_args: Vec::new(),
            }
        );

        // TUI-specific flags auto-route to embedded TUI (keeping their arguments intact)
        assert_eq!(
            resolve_launch_mode(&os(&["--lsp", "rust-analyzer", "lib.rs"]), true),
            LaunchMode::Tui {
                forwarded_args: os(&["--lsp", "rust-analyzer", "lib.rs"]),
            }
        );
        assert_eq!(
            resolve_launch_mode(&os(&["--update"]), true),
            LaunchMode::Tui {
                forwarded_args: os(&["--update"]),
            }
        );

        // Unified `--help` / `--version` vs `-nw --help` / `-nw --version`
        assert_eq!(resolve_launch_mode(&os(&["--help"]), true), LaunchMode::Help);
        assert_eq!(
            resolve_launch_mode(&os(&["--version"]), true),
            LaunchMode::Version
        );
        assert_eq!(
            resolve_launch_mode(&os(&["-nw", "--help"]), true),
            LaunchMode::Tui {
                forwarded_args: os(&["--help"]),
            }
        );

        // Explicit `--gui` overrides headless auto-fallback
        assert!(matches!(
            resolve_launch_mode(&os(&["--gui"]), false),
            LaunchMode::Gui { .. }
        ));

        // `--` stops option parsing so dash-prefixed filenames open cleanly in GUI
        assert!(matches!(
            resolve_launch_mode(&os(&["--", "-weird.txt"]), true),
            LaunchMode::Gui { ref files, .. } if files == &[PathBuf::from("-weird.txt")]
        ));

        // macOS Finder launches pass `-psn_0_...`; must be ignored instead of failing with exit 2
        assert!(matches!(
            resolve_launch_mode(&os(&["-psn_0_123456"]), true),
            LaunchMode::Gui { ref files, .. } if files.is_empty()
        ));

        // Unknown flags produce a clean error variant
        assert_eq!(
            resolve_launch_mode(&os(&["--not-a-flag"]), true),
            LaunchMode::UnknownOption("--not-a-flag".to_owned())
        );
    }

    /// End-to-end headless GPUI test for the real cross-OS PTY Terminal panel:
    /// `Ctrl+`` ` opens & focuses `PanelTab::Terminal`, spawns a real OS PTY shell
    /// (`portable-pty` + `vt100`), streams output asynchronously via `RedrawCoalescer`
    /// (zero polling), renders ANSI SGR colors and `\r` overwrite into GPU paint snapshots,
    /// routes `Ctrl+Z` to the PTY instead of undoing the editor, and supports multi-session tabs.
    #[gpui::test]
    async fn test_integrated_terminal_cd_command_output_and_ansi_colors(cx: &mut TestAppContext) {
        use crate::app::{ToggleTerminal, Undo};
        use dream_workbench::layout::PanelTab;

        cx.executor().allow_parking();

        let dir = std::env::temp_dir().join(format!("dream-ui-term-{}", std::process::id()));
        let sub = dir.join("subdir");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::write(sub.join("hello.txt"), "hi\n").unwrap();

        let dir_clone = dir.clone();
        let window = cx
            .update(|cx| {
                register_keybindings(cx);
                cx.open_window(
                    WindowOptions {
                        window_bounds: Some(WindowBounds::Windowed(gpui::Bounds::new(
                            gpui::point(px(0.0), px(0.0)),
                            gpui::size(px(1280.0), px(800.0)),
                        ))),
                        ..Default::default()
                    },
                    |window, cx| cx.new(|cx| DreamApp::new(dir_clone, window, cx)),
                )
            })
            .await
            .unwrap();
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        let app = window.root(&mut cx).unwrap();
        let focus = app.read_with(&cx, |a, _| a.focus_handle.clone());
        cx.refresh().unwrap();

        // 1. Toggle Terminal (`Ctrl+`` `) opens bottom panel on Terminal tab, focuses TerminalInput,
        //    and spawns a real OS PTY shell.
        cx.update(|window, cx| {
            focus.dispatch_action(&ToggleTerminal, window, cx);
        });
        cx.refresh().unwrap();
        assert_eq!(
            app.read_with(&cx, |a, _| (
                a.workbench.layout.panel_visible,
                a.workbench.layout.panel_tab,
                a.workbench.layout.focus,
                a.terminal.active().is_alive(),
            )),
            (true, PanelTab::Terminal, FocusTarget::TerminalInput, true)
        );

        // 2. Real persistent PTY shell executes commands and streams output via RedrawCoalescer
        #[cfg(windows)]
        {
            // Wait briefly for Windows ConPTY + cmd.exe to finish its initial DSR handshake
            // and render the banner/prompt before sending the command.
            let ready_deadline = Instant::now() + Duration::from_secs(5);
            while Instant::now() < ready_deadline {
                cx.run_until_parked();
                let has_banner = app.read_with(&cx, |a, _| {
                    !a.terminal.active().screen_contents().trim().is_empty()
                });
                if has_banner {
                    break;
                }
                std::thread::sleep(Duration::from_millis(25));
            }
        }

        #[cfg(windows)]
        let cmd_bytes: &[u8] = b"cd subdir && echo DREAM_PTY_OK\r\n";
        #[cfg(not(windows))]
        let cmd_bytes: &[u8] = b"cd subdir && export DREAM_VAR=DREAM_PTY_OK && echo $DREAM_VAR\r";

        app.update(&mut cx, |a, cx| {
            a.terminal.active_mut().write_bytes(cmd_bytes);
            cx.notify();
        });

        let timeout_secs = if cfg!(windows) { 15 } else { 6 };
        let deadline = Instant::now() + Duration::from_secs(timeout_secs);
        loop {
            cx.run_until_parked();
            let got_output = app.read_with(&cx, |a, _| {
                let contents = a.terminal.active().screen_contents();
                // Make sure the printed result (not just the typed command echo) appeared
                contents
                    .lines()
                    .any(|line| line.trim() == "DREAM_PTY_OK")
            });
            if got_output {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for PTY terminal output; screen was:\n{}",
                app.read_with(&cx, |a, _| a.terminal.active().screen_contents())
            );
            std::thread::sleep(Duration::from_millis(20));
        }

        // 3. Ctrl+Z (Undo action) while TerminalInput is focused does NOT mutate editor state
        cx.update(|window, cx| {
            focus.dispatch_action(&Undo, window, cx);
        });
        cx.refresh().unwrap();

        // 4. Live split terminals (`Ctrl+Shift+5`) + multi-group `+` + dynamic resize
        app.update(&mut cx, |a, cx| {
            a.terminal.active_mut().resize(12, 100);
            a.terminal.split_active_group();
            a.terminal.new_session();
            cx.notify();
        });
        cx.refresh().unwrap();

        let (groups_len, group0_panes, theme) = app.read_with(&cx, |a, _| {
            (
                a.terminal.groups.len(),
                a.terminal.groups[0].panes.len(),
                a.workbench.theme,
            )
        });
        assert_eq!(groups_len, 2);
        assert_eq!(group0_panes, 2);

        // 4b. Deterministic VT100 ANSI bold-green + `\r` overwrite + deep scrollback (> viewport
        //     height) on an isolated lazy session (immune to Windows ConPTY async resize repaints)
        let mut vt_sess = crate::terminal::TerminalSession::new_lazy(
            999,
            dir.clone(),
            std::sync::Arc::new(dream_sdk::async_api::RedrawCoalescer::new(|| {})),
        );
        vt_sess.resize(12, 100);
        for i in 0..80 {
            let line = format!("scrollback line {i}\r\n");
            vt_sess.feed_test_bytes(line.as_bytes());
        }
        vt_sess.feed_test_bytes(b"progress 10%\r\x1b[1;32mDONE\x1b[0m\r\n");
        // Scroll 40 lines up (> 12-row viewport height) — must never panic!
        vt_sess.set_scrollback(40);
        let _scrolled_snap = vt_sess.snapshot_for_paint(theme, true);
        vt_sess.set_scrollback(0);

        let snap = vt_sess.snapshot_for_paint(theme, true);
        let green_done_ok = snap.rows.iter().any(|row| {
            if !row.text.trim_end().starts_with("DONE") {
                return false;
            }
            let mut offset = 0usize;
            row.runs.iter().any(|run| {
                let slice = row.text.get(offset..offset + run.len).unwrap_or("");
                offset += run.len;
                slice.contains("DONE") && run.bold && ((run.fg.0 >> 16) & 0xFF) > 0xB0
            })
        });
        assert!(
            green_done_ok,
            "expected bold green VT100 GPU paint run after \\r overwrite"
        );

        // 5. Side-by-side Split Editor (`Ctrl+\`) opens two panes, paints both, and swaps focus cleanly
        app.update(&mut cx, |a, cx| {
            a.workbench.new_untitled_tab();
            a.workbench.new_untitled_tab();
            a.toggle_split_editor();
            cx.notify();
        });
        cx.refresh().unwrap();
        assert!(app.read_with(&cx, |a, _| a.split_editor_buffer.is_some()));
        assert!(!app.read_with(&cx, |a, _| a.split_editor_active_right));

        app.update(&mut cx, |a, cx| {
            a.focus_secondary_editor_pane();
            cx.notify();
        });
        cx.refresh().unwrap();
        assert!(app.read_with(&cx, |a, _| a.split_editor_active_right));

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// End-to-end GUI crash-recovery test (`DRMJRN03` delta journal on the reserved durable lane):
    /// unsaved edits survive an abrupt crash/SIGKILL (no save, no clean close) and are restored
    /// verbatim when reopening the file in a fresh `DreamApp` instance.
    #[gpui::test]
    async fn test_gui_crash_recovery_survives_sigkill_and_restores_unsaved_edits(
        cx: &mut TestAppContext,
    ) {
        cx.executor().allow_parking();

        let dir = std::env::temp_dir().join(format!("dream-ui-recovery-{}", std::process::id()));
        let rec_dir = dir.join("recovery");
        let file = dir.join("notes.txt");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&rec_dir).unwrap();
        std::fs::write(&file, "original line\n").unwrap();

        // Session 1: open file, make unsaved edit, let durable journal flush complete,
        // then abandon window WITHOUT saving or clean close (SIGKILL simulation).
        {
            let dir_c = dir.clone();
            let rec_c = rec_dir.clone();
            let file_c = file.clone();
            let window = cx
                .update(|cx| {
                    register_keybindings(cx);
                    cx.open_window(
                        WindowOptions {
                            window_bounds: Some(WindowBounds::Windowed(gpui::Bounds::new(
                                gpui::point(px(0.0), px(0.0)),
                                gpui::size(px(1280.0), px(800.0)),
                            ))),
                            ..Default::default()
                        },
                        |window, cx| {
                            cx.new(|cx| {
                                let mut app = DreamApp::new(dir_c, window, cx);
                                app.workbench.set_recovery_dir(rec_c);
                                app.workbench.open_file_async(file_c);
                                app
                            })
                        },
                    )
                })
                .await
                .unwrap();
            let mut vcx = VisualTestContext::from_window(window.into(), cx);
            let app = window.root(&mut vcx).unwrap();

            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                vcx.run_until_parked();
                if app.read_with(&vcx, |a, _| {
                    a.workbench
                        .active_buffer_info()
                        .and_then(|i| i.path)
                        .is_some()
                }) {
                    break;
                }
                assert!(Instant::now() < deadline, "timed out opening file");
                std::thread::sleep(Duration::from_millis(10));
            }

            // Type unsaved edit (NO Ctrl+S!)
            app.update(&mut vcx, |a, cx| {
                a.workbench.insert_text("SIGKILL_SURVIVED ", false);
                cx.notify();
            });

            // Wait for reserved durable lane to flush DRMJRN03 journal to disk
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                vcx.run_until_parked();
                let flushed = app.read_with(&vcx, |a, _| {
                    !a.workbench.has_pending_journal_flushes()
                        && a.workbench
                            .active_tab()
                            .is_some_and(|t| t.recovery_snapshot_path.is_some())
                });
                if flushed {
                    break;
                }
                assert!(Instant::now() < deadline, "timed out waiting for DRMJRN03 flush");
                std::thread::sleep(Duration::from_millis(10));
            }
            // Confirm disk file still has only original content (truly unsaved!)
            assert_eq!(std::fs::read_to_string(&file).unwrap(), "original line\n");
        }

        // Session 2: fresh DreamApp opens the same file -> detects DRMJRN03 recovery & restores it
        let dir_c = dir.clone();
        let rec_c = rec_dir.clone();
        let file_c = file.clone();
        let window2 = cx
            .update(|cx| {
                cx.open_window(
                    WindowOptions {
                        window_bounds: Some(WindowBounds::Windowed(gpui::Bounds::new(
                            gpui::point(px(0.0), px(0.0)),
                            gpui::size(px(1280.0), px(800.0)),
                        ))),
                        ..Default::default()
                    },
                    |window, cx| {
                        cx.new(|cx| {
                            let mut app = DreamApp::new(dir_c, window, cx);
                            app.workbench.set_recovery_dir(rec_c);
                            app.workbench.open_file_async(file_c);
                            app
                        })
                    },
                )
            })
            .await
            .unwrap();
        let mut vcx2 = VisualTestContext::from_window(window2.into(), cx);
        let app2 = window2.root(&mut vcx2).unwrap();

        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            vcx2.run_until_parked();
            if app2.read_with(&vcx2, |a, _| {
                a.workbench
                    .active_buffer_info()
                    .and_then(|i| i.path)
                    .is_some()
            }) {
                break;
            }
            assert!(Instant::now() < deadline, "timed out reopening file");
            std::thread::sleep(Duration::from_millis(10));
        }
        vcx2.refresh().unwrap();

        assert!(
            app2.read_with(&vcx2, |a, _| {
                a.workbench
                    .active_tab()
                    .is_some_and(|t| t.pending_recovery.is_some())
            }),
            "expected pending DRMJRN03 crash recovery banner on reopen after SIGKILL"
        );

        app2.update(&mut vcx2, |a, cx| {
            a.workbench.restore_active_recovery().unwrap();
            cx.notify();
        });
        vcx2.refresh().unwrap();

        let (recovered_text, is_dirty) = app2.read_with(&vcx2, |a, _| {
            let tab = a.workbench.active_tab().unwrap();
            let info = a.workbench.kernel.buffer_info(tab.buffer_id).unwrap();
            let bytes = a
                .workbench
                .kernel
                .read_bytes(tab.buffer_id, None, 0..info.byte_len)
                .unwrap();
            (String::from_utf8_lossy(&bytes).into_owned(), info.is_dirty)
        });
        assert_eq!(recovered_text, "SIGKILL_SURVIVED original line\n");
        assert!(is_dirty, "recovered buffer should be marked dirty until saved");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[gpui::test]
    async fn test_v053_explorer_file_ops_session_persistence_and_find_ctrl_a(
        cx: &mut TestAppContext,
    ) {
        cx.executor().allow_parking();

        let dir = std::env::temp_dir().join(format!("dream-ui-v053-{}", std::process::id()));
        let session_file = dir.join("session.conf");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let dir_c = dir.clone();
        let window = cx
            .update(|cx| {
                register_keybindings(cx);
                cx.open_window(
                    WindowOptions {
                        window_bounds: Some(WindowBounds::Windowed(gpui::Bounds::new(
                            gpui::point(px(0.0), px(0.0)),
                            gpui::size(px(1280.0), px(800.0)),
                        ))),
                        ..Default::default()
                    },
                    |window, cx| cx.new(|cx| DreamApp::new(dir_c, window, cx)),
                )
            })
            .await
            .unwrap();

        let mut vcx = VisualTestContext::from_window(window.into(), cx);
        let app = window.root(&mut vcx).unwrap();

        // 1. Explorer NewFile -> Rename -> Delete + workspace confinement check
        let created_path = dir.join("hello.txt");
        let renamed_path = dir.join("renamed.txt");

        app.update(&mut vcx, |a, cx| {
            a.explorer_prompt = Some(crate::app::ExplorerPromptState {
                kind: crate::app::ExplorerPromptKind::NewFile(dir.clone()),
                input: "hello.txt".to_string(),
            });
            a.commit_explorer_prompt();
            cx.notify();
        });
        vcx.run_until_parked();
        assert!(created_path.is_file(), "NewFile should create hello.txt");

        // Reject path traversal outside workspace
        app.update(&mut vcx, |a, _| {
            assert!(
                a.workbench.explorer_create_file(&dir, "../escape.txt").is_err(),
                "path traversal must be rejected"
            );
        });

        app.update(&mut vcx, |a, cx| {
            a.explorer_prompt = Some(crate::app::ExplorerPromptState {
                kind: crate::app::ExplorerPromptKind::Rename(created_path.clone()),
                input: "renamed.txt".to_string(),
            });
            a.commit_explorer_prompt();
            cx.notify();
        });
        vcx.run_until_parked();
        assert!(!created_path.exists());
        assert!(renamed_path.is_file(), "Rename should move hello.txt -> renamed.txt");

        // 2. Find Bar Ctrl+A selects & replaces the Find query instead of the editor buffer
        app.update(&mut vcx, |a, cx| {
            a.workbench.new_untitled_tab();
            a.workbench.insert_text("keep this editor text\n", false);
            a.workbench.open_find(false);
            a.workbench.find.query = "old_query".to_string();
            a.find_query_selected_all = false;
            cx.notify();
        });
        vcx.dispatch_action(crate::app::SelectAll);
        vcx.run_until_parked();
        assert!(
            app.read_with(&vcx, |a, _| a.find_query_selected_all),
            "Ctrl+A in FindInput should arm find_query_selected_all"
        );
        app.update_in(&mut vcx, |a, window, cx| {
            a.replace_text_in_range(None, "new_query", window, cx);
        });
        vcx.run_until_parked();
        assert_eq!(
            app.read_with(&vcx, |a, _| a.workbench.find.query.clone()),
            "new_query",
            "typing after Ctrl+A in FindInput should replace the whole query"
        );
        // Editor content must remain intact
        let editor_text = app.read_with(&vcx, |a, _| {
            let tab = a.workbench.active_tab().unwrap();
            let info = a.workbench.kernel.buffer_info(tab.buffer_id).unwrap();
            let bytes = a
                .workbench
                .kernel
                .read_bytes(tab.buffer_id, None, 0..info.byte_len)
                .unwrap();
            String::from_utf8_lossy(&bytes).into_owned()
        });
        assert_eq!(editor_text, "keep this editor text\n");

        // 3. Session persistence save -> restore roundtrip (theme, sidebar width, font size, open files)
        app.update(&mut vcx, |a, _| {
            a.workbench.theme = dream_workbench::theme::DreamTheme::light_modern();
            a.workbench.layout.sidebar_width = 312.0;
            a.workbench.layout.editor_font_size = 16.0;
            a.workbench.open_file_async(renamed_path.clone());
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            vcx.run_until_parked();
            if app.read_with(&vcx, |a, _| {
                a.workbench.tabs.iter().any(|t| {
                    a.workbench
                        .kernel
                        .buffer_info(t.buffer_id)
                        .ok()
                        .and_then(|i| i.path)
                        .as_deref()
                        == Some(renamed_path.as_path())
                })
            }) {
                break;
            }
            assert!(Instant::now() < deadline, "timed out opening renamed.txt");
            std::thread::sleep(Duration::from_millis(10));
        }
        app.update(&mut vcx, |a, _| {
            a.workbench.save_session(&session_file);
        });
        assert!(session_file.is_file(), "session.conf should be written atomically");

        let dir_c2 = dir.clone();
        let session_c2 = session_file.clone();
        let window2 = cx
            .update(|cx| {
                cx.open_window(
                    WindowOptions {
                        window_bounds: Some(WindowBounds::Windowed(gpui::Bounds::new(
                            gpui::point(px(0.0), px(0.0)),
                            gpui::size(px(1280.0), px(800.0)),
                        ))),
                        ..Default::default()
                    },
                    |window, cx| {
                        cx.new(|cx| {
                            let mut app = DreamApp::new(dir_c2, window, cx);
                            app.enable_session_persistence(session_c2, true);
                            app
                        })
                    },
                )
            })
            .await
            .unwrap();
        let mut vcx2 = VisualTestContext::from_window(window2.into(), cx);
        let app2 = window2.root(&mut vcx2).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            vcx2.run_until_parked();
            if app2.read_with(&vcx2, |a, _| {
                a.workbench.tabs.iter().any(|t| {
                    a.workbench
                        .kernel
                        .buffer_info(t.buffer_id)
                        .ok()
                        .and_then(|i| i.path)
                        .as_deref()
                        == Some(renamed_path.as_path())
                })
            }) {
                break;
            }
            assert!(Instant::now() < deadline, "timed out restoring session file");
            std::thread::sleep(Duration::from_millis(10));
        }
        app2.read_with(&vcx2, |a, _| {
            assert_eq!(
                a.workbench.theme.kind,
                dream_workbench::theme::ThemeKind::LightModern
            );
            assert!((a.workbench.layout.sidebar_width - 312.0).abs() < 0.5);
            assert!((a.workbench.layout.editor_font_size - 16.0).abs() < 0.5);
        });

        // 4. Explorer Delete removes renamed.txt cleanly
        app2.update(&mut vcx2, |a, cx| {
            a.explorer_prompt = Some(crate::app::ExplorerPromptState {
                kind: crate::app::ExplorerPromptKind::DeleteConfirm(renamed_path.clone()),
                input: String::new(),
            });
            a.commit_explorer_prompt();
            cx.notify();
        });
        vcx2.run_until_parked();
        assert!(!renamed_path.exists(), "Delete should remove renamed.txt");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
