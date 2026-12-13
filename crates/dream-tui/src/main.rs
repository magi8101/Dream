#![forbid(unsafe_code)]

use crossterm::event::{self, DisableBracketedPaste, EnableBracketedPaste, Event, KeyEventKind};
use crossterm::execute;
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use dream_kernel::kernel_api_version;
use dream_tui::{TuiApp, ViewMode, ui};
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use std::io::{self, IsTerminal};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

const HELP_TEXT: &str = "\
Dream TUI — Minimal cross-OS terminal editor & folder explorer on dream-kernel

USAGE:
    dream-tui [OPTIONS] [--] [PATH]

ARGS:
    [PATH]              File to open, directory to explore, or omit for scratch buffer

OPTIONS:
    -h, --help          Print help and keybindings
    -V, --version       Print version and dream-kernel ABI version
        --hex           Start in Hex view mode
        --no-explorer   Start with the Folder Explorer sidebar hidden
        --lsp <CMD>     Attach a language server (e.g. --lsp rust-analyzer)
        --              End of options (allows opening filenames starting with '-')

KEYBINDINGS:
  Global:
    F1                  Toggle in-app Help & Keybindings panel
    Ctrl+B              Toggle Folder Explorer sidebar
    F6 / Ctrl+W         Switch focus between Folder Explorer and Editor
    Ctrl+S / F2         Save / Save As (atomic write)
    F4                  Toggle Text / Hex view (binary files auto-open in Hex)
    F5                  Enable editing on >64 MiB read-only files
    Ctrl+Q              Quit (press twice if buffer has unsaved changes)

  Editor (Modern + QEmacs-style):
    Arrows, PgUp/PgDn   Move cursor and scroll viewport
    Home / Ctrl+A       Beginning of line
    End  / Ctrl+E       End of line (preserves CRLF/LF/Mixed)
    Tab                 Insert tab character
    Ctrl+K / Ctrl+U     Kill to end of line / Yank from kill ring
    Ctrl+Z / Ctrl+Y     Undo / Redo
    Ctrl+F / F3         Find / Find Next
    Ctrl+G / Ctrl+L     Go to Line / Recenter viewport

  Folder Explorer:
    Up/Down (j/k)       Move selection
    Enter / Right (l)   Expand/collapse folder, or open file in Editor
    Left (h)            Collapse folder or jump to parent folder
    Backspace           Navigate explorer root up to parent directory
    n / m               New file / New folder
    r / d               Rename / Delete (with confirmation)
    .                   Toggle hidden dotfiles
    ?                   Open Help panel
";

fn default_recovery_dir() -> PathBuf {
    if let Ok(xdg) = std::env::var("XDG_STATE_HOME")
        && !xdg.is_empty()
        && Path::new(&xdg).is_absolute()
    {
        return PathBuf::from(xdg).join("dream").join("recovery");
    }
    if let Ok(home) = std::env::var("HOME")
        && !home.is_empty()
        && Path::new(&home).is_absolute()
    {
        return PathBuf::from(home)
            .join(".local")
            .join("state")
            .join("dream")
            .join("recovery");
    }
    if let Ok(appdata) = std::env::var("LOCALAPPDATA")
        && !appdata.is_empty()
        && Path::new(&appdata).is_absolute()
    {
        return PathBuf::from(appdata).join("dream").join("recovery");
    }
    std::env::temp_dir().join("dream-tui-recovery")
}

fn restore_terminal() {
    let _ = disable_raw_mode();
    let mut stdout = io::stdout();
    let _ = execute!(stdout, DisableBracketedPaste, LeaveAlternateScreen);
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut file_arg: Option<PathBuf> = None;
    let mut lsp_program: Option<String> = None;
    let mut start_hex = false;
    let mut hide_explorer = false;
    let mut after_double_dash = false;

    let mut args = std::env::args_os().skip(1);
    while let Some(arg) = args.next() {
        if !after_double_dash
            && let Some(s) = arg.to_str()
        {
            match s {
                "--" => {
                    after_double_dash = true;
                    continue;
                }
                "-h" | "--help" => {
                    print!("{HELP_TEXT}");
                    return Ok(());
                }
                "-V" | "--version" => {
                    let (maj, min, pat) = kernel_api_version();
                    println!(
                        "dream-tui {} (dream-kernel ABI {maj}.{min}.{pat})",
                        env!("CARGO_PKG_VERSION")
                    );
                    return Ok(());
                }
                "--hex" => {
                    start_hex = true;
                    continue;
                }
                "--no-explorer" => {
                    hide_explorer = true;
                    continue;
                }
                "--lsp" => {
                    if let Some(prog) = args.next() {
                        lsp_program = Some(prog.to_string_lossy().into_owned());
                    }
                    continue;
                }
                _ if s.starts_with('-') => {
                    eprintln!(
                        "dream-tui: unknown option '{}'\nRun `dream-tui --help` for usage.",
                        ui::sanitize_for_terminal(s)
                    );
                    std::process::exit(2);
                }
                _ => {}
            }
        }
        if file_arg.is_some() {
            eprintln!(
                "dream-tui: expected at most one PATH argument\nRun `dream-tui --help` for usage."
            );
            std::process::exit(2);
        }
        file_arg = Some(PathBuf::from(arg));
    }

    if !io::stdout().is_terminal() || !io::stdin().is_terminal() {
        eprintln!("dream-tui: interactive terminal (TTY) required");
        std::process::exit(1);
    }

    let recovery_dir = default_recovery_dir();
    let mut app = TuiApp::open(file_arg, recovery_dir)?;
    if start_hex {
        app.view_mode = ViewMode::Hex;
    }
    if hide_explorer {
        app.show_explorer = false;
    }
    if let Some(ref prog) = lsp_program
        && let Err(e) = app.attach_lsp(prog)
    {
        app.status_message = format!("LSP launch failed: {e}");
    }

    let orig_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        restore_terminal();
        orig_hook(info);
    }));

    // Register Unix termination signals so SIGTERM / SIGINT / SIGHUP / SIGQUIT restore the terminal cleanly
    let term_flag = Arc::new(AtomicBool::new(false));
    #[cfg(unix)]
    {
        use signal_hook::consts::signal::{SIGHUP, SIGINT, SIGQUIT, SIGTERM};
        let _ = signal_hook::flag::register(SIGTERM, Arc::clone(&term_flag));
        let _ = signal_hook::flag::register(SIGINT, Arc::clone(&term_flag));
        let _ = signal_hook::flag::register(SIGHUP, Arc::clone(&term_flag));
        let _ = signal_hook::flag::register(SIGQUIT, Arc::clone(&term_flag));
    }

    enable_raw_mode()?;
    let mut stdout = io::stdout();
    execute!(stdout, EnterAlternateScreen, EnableBracketedPaste)?;
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend)?;

    let run_res = run_loop(&mut terminal, &mut app, &term_flag);

    app.flush_recovery_if_needed();
    restore_terminal();
    let _ = terminal.show_cursor();

    run_res?;
    Ok(())
}

fn run_loop(
    terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
    app: &mut TuiApp,
    term_flag: &AtomicBool,
) -> io::Result<()> {
    let mut last_disk_check = Instant::now();
    let mut needs_redraw = true;

    loop {
        if term_flag.load(Ordering::Relaxed) {
            break;
        }
        if needs_redraw {
            terminal.draw(|frame| ui::render(app, frame))?;
            needs_redraw = false;
        }

        if event::poll(Duration::from_millis(100))? {
            // Bounded input coalescing (Vim/Helix event batching + Emacs input-pending-p):
            // drain immediately ready events (up to 128 events or 8 ms) before redrawing,
            // and coalesce runs of plain editor characters into a single rope edit.
            const MAX_BATCH_EVENTS: usize = 128;
            let batch_start = Instant::now();
            let mut batch_count = 0usize;
            let mut pending_chars = String::new();
            let mut should_quit = false;

            loop {
                match event::read()? {
                    Event::Key(key) if key.kind == KeyEventKind::Press => {
                        let is_plain_char = matches!(key.code, crossterm::event::KeyCode::Char(_))
                            && !key.modifiers.intersects(
                                crossterm::event::KeyModifiers::CONTROL
                                    | crossterm::event::KeyModifiers::ALT,
                            );
                        if is_plain_char && app.can_coalesce_plain_char() {
                            if let crossterm::event::KeyCode::Char(ch) = key.code {
                                pending_chars.push(ch);
                                needs_redraw = true;
                            }
                        } else {
                            if !pending_chars.is_empty() {
                                app.insert_coalesced_chars(&pending_chars);
                                pending_chars.clear();
                            }
                            if app.handle_key(key) {
                                should_quit = true;
                                break;
                            }
                            needs_redraw = true;
                        }
                    }
                    Event::Paste(text) => {
                        if !pending_chars.is_empty() {
                            app.insert_coalesced_chars(&pending_chars);
                            pending_chars.clear();
                        }
                        app.handle_paste(&text);
                        needs_redraw = true;
                    }
                    Event::Resize(_, _) => {
                        needs_redraw = true;
                    }
                    _ => {}
                }

                batch_count += 1;
                if batch_count >= MAX_BATCH_EVENTS
                    || batch_start.elapsed() >= Duration::from_millis(8)
                    || !event::poll(Duration::ZERO)?
                {
                    break;
                }
            }

            if !pending_chars.is_empty() {
                app.insert_coalesced_chars(&pending_chars);
                pending_chars.clear();
            }
            if should_quit {
                break;
            }
        }

        // Pump background worker messages (e.g. comp-lsp diagnostics/semantic tokens)
        if app.kernel.pump_inbox() > 0 {
            needs_redraw = true;
        }

        // True 2-second post-edit debounce for crash-recovery snapshots
        if let Some(last_edit) = app.last_edit_at
            && app.recovery_dirty
            && last_edit.elapsed() >= Duration::from_secs(2)
        {
            app.flush_recovery_if_needed();
        }

        if last_disk_check.elapsed() >= Duration::from_secs(1) {
            if let Ok(outcome) = app.poll_disk_change()
                && outcome != dream_kernel::ExternalChangeOutcome::Unchanged
            {
                needs_redraw = true;
            }
            last_disk_check = Instant::now();
        }
    }
    Ok(())
}
