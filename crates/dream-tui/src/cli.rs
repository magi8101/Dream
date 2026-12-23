//! Reusable terminal CLI runner for Dream TUI.
//!
//! Used directly by both the standalone `dream-tui` binary and the unified `dream`
//! desktop+TUI binary (via `dream -nw` / `dream --tui` or headless auto-fallback).

use crate::{TuiApp, ViewMode, ui, update};
use crossterm::event::{self, DisableBracketedPaste, EnableBracketedPaste, Event, KeyEventKind};
use crossterm::execute;
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use dream_kernel::kernel_api_version;
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use std::ffi::OsString;
use std::io::{self, IsTerminal};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// Configuration for running the embedded or standalone Dream TUI CLI.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CliRunConfig<'a> {
    /// Executable name reported in `--help`, `--version`, diagnostics, and `--update`
    /// asset selection (`"dream-tui"` or `"dream"`).
    pub binary_name: &'a str,
    /// Release version string reported by `--version` and compared by `--update` /
    /// background update checks (decoupled from `dream-tui`'s internal crate version).
    pub current_version: &'a str,
}

impl Default for CliRunConfig<'_> {
    fn default() -> Self {
        Self {
            binary_name: "dream-tui",
            current_version: env!("CARGO_PKG_VERSION"),
        }
    }
}

fn format_help_text(binary_name: &str) -> String {
    let usage = if binary_name == "dream" {
        "    dream -nw [OPTIONS] [--] [PATH]"
    } else {
        "    dream-tui [OPTIONS] [--] [PATH]"
    };
    format!(
        "\
Dream TUI — Minimal cross-OS terminal editor & folder explorer on dream-kernel

USAGE:
{usage}

ARGS:
    [PATH]              File to open, directory to explore, or omit for scratch buffer

OPTIONS:
    -h, --help                 Print help and keybindings
    -V, --version              Print version and dream-kernel ABI version
        --update               Download and install the latest GitHub Release for this OS/arch
        --no-update-check      Skip background update check for this launch
        --disable-update-check Permanently disable background update checks
        --enable-update-check  Re-enable background update checks (clears ignored release)
        --hex                  Start in Hex view mode
        --no-explorer   Start with the Folder Explorer sidebar hidden
        --lsp <CMD>     Attach a language server (scoped to CMD; does not trust workspace)
        --lsp-arg <ARG> Pass an argument to --lsp (repeatable, no shell expansion)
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
"
    )
}

/// Returns the default per-user crash-recovery directory for Dream TUI.
pub fn default_recovery_dir() -> PathBuf {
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

/// Runs the standalone Dream TUI CLI using `args` (excluding argv\[0\]).
pub fn run_cli<I, S>(args: I) -> Result<(), Box<dyn std::error::Error>>
where
    I: IntoIterator<Item = S>,
    S: Into<OsString>,
{
    run_cli_with_config(args, CliRunConfig::default())
}

/// Runs the Dream TUI CLI using `args` (excluding argv\[0\]) and custom branding/update
/// configuration (`config.binary_name`).
pub fn run_cli_with_config<I, S>(
    args: I,
    config: CliRunConfig<'_>,
) -> Result<(), Box<dyn std::error::Error>>
where
    I: IntoIterator<Item = S>,
    S: Into<OsString>,
{
    let bin = config.binary_name;
    let mut file_arg: Option<PathBuf> = None;
    let mut lsp_program: Option<String> = None;
    let mut lsp_args: Vec<String> = Vec::new();
    let mut start_hex = false;
    let mut hide_explorer = false;
    let mut no_update_check = false;
    let mut after_double_dash = false;

    let mut args = args.into_iter().map(Into::into);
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
                    print!("{}", format_help_text(bin));
                    return Ok(());
                }
                "-V" | "--version" => {
                    let (maj, min, pat) = kernel_api_version();
                    println!(
                        "{bin} {} (dream-tui, dream-kernel ABI {maj}.{min}.{pat})",
                        config.current_version
                    );
                    return Ok(());
                }
                "--update" => {
                    if let Err(e) = update::run_self_update_with_version(bin, config.current_version)
                    {
                        eprintln!("{bin}: update failed: {e}");
                        std::process::exit(1);
                    }
                    return Ok(());
                }
                "--no-update-check" => {
                    no_update_check = true;
                    continue;
                }
                "--disable-update-check" => {
                    let rec_dir = default_recovery_dir();
                    let prefs_path = rec_dir.parent().unwrap_or(&rec_dir).join("update-prefs");
                    let mut prefs = update::load_update_prefs(&prefs_path);
                    prefs.disabled = true;
                    if let Err(e) = update::save_update_prefs(&prefs_path, &prefs) {
                        eprintln!("{bin}: failed to save update preferences: {e}");
                        std::process::exit(1);
                    }
                    println!("Background update checks disabled.");
                    return Ok(());
                }
                "--enable-update-check" => {
                    let rec_dir = default_recovery_dir();
                    let prefs_path = rec_dir.parent().unwrap_or(&rec_dir).join("update-prefs");
                    let prefs = update::UpdatePrefs {
                        disabled: false,
                        ignored_tag: None,
                    };
                    if let Err(e) = update::save_update_prefs(&prefs_path, &prefs) {
                        eprintln!("{bin}: failed to save update preferences: {e}");
                        std::process::exit(1);
                    }
                    println!("Background update checks enabled.");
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
                "--lsp-arg" => {
                    if let Some(a) = args.next() {
                        lsp_args.push(a.to_string_lossy().into_owned());
                    }
                    continue;
                }
                _ if s.starts_with('-') => {
                    eprintln!(
                        "{bin}: unknown option '{}'\nRun `{bin} --help` for usage.",
                        ui::sanitize_for_terminal(s)
                    );
                    std::process::exit(2);
                }
                _ => {}
            }
        }
        if file_arg.is_some() {
            eprintln!(
                "{bin}: expected at most one PATH argument in terminal mode\nRun `{bin} --help` for usage."
            );
            std::process::exit(2);
        }
        file_arg = Some(PathBuf::from(arg));
    }

    if !io::stdout().is_terminal() || !io::stdin().is_terminal() {
        eprintln!("{bin}: interactive terminal (TTY) required for TUI mode");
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
        && let Err(e) = app.attach_lsp(prog, &lsp_args)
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

    let run_res = run_loop(
        &mut terminal,
        &mut app,
        &term_flag,
        !no_update_check,
        config.current_version,
    );

    // Flush crash-recovery journal on abnormal/signal/hangup exits only; an explicit
    // user-confirmed Ctrl+Q quit does not write a fresh journal (Emacs `kill-emacs` rule).
    if !matches!(run_res, Ok(true)) {
        app.flush_recovery_if_needed();
    }
    restore_terminal();
    let _ = terminal.show_cursor();

    run_res?;
    if app.update_requested
        && let Err(e) = update::run_self_update_with_version(bin, config.current_version)
    {
        eprintln!("{bin}: update failed: {e}");
        std::process::exit(1);
    }
    Ok(())
}

enum PollOutcome {
    Ready,
    Timeout,
    Hangup,
}

#[cfg(unix)]
fn wait_for_input_or_hangup(timeout: Duration) -> PollOutcome {
    use rustix::event::{PollFd, PollFlags, Timespec, poll};
    let stdin = io::stdin();
    let mut fds = [PollFd::new(&stdin, PollFlags::IN)];
    let ts = Timespec {
        tv_sec: timeout.as_secs() as _,
        tv_nsec: timeout.subsec_nanos() as _,
    };
    match poll(&mut fds, Some(&ts)) {
        Ok(0) => PollOutcome::Timeout,
        Ok(_) => {
            let revents = fds[0].revents();
            if revents.intersects(PollFlags::HUP | PollFlags::ERR | PollFlags::NVAL) {
                PollOutcome::Hangup
            } else if revents.contains(PollFlags::IN) {
                PollOutcome::Ready
            } else {
                PollOutcome::Timeout
            }
        }
        Err(e) if e == rustix::io::Errno::INTR => PollOutcome::Timeout,
        Err(_) => PollOutcome::Hangup,
    }
}

#[cfg(not(unix))]
fn wait_for_input_or_hangup(timeout: Duration) -> PollOutcome {
    match event::poll(timeout) {
        Ok(true) => PollOutcome::Ready,
        Ok(false) => PollOutcome::Timeout,
        Err(_) => PollOutcome::Hangup,
    }
}

fn run_loop(
    terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
    app: &mut TuiApp,
    term_flag: &AtomicBool,
    update_check_enabled: bool,
    current_version: &str,
) -> io::Result<bool> {
    let mut last_disk_check = Instant::now();
    let mut last_activity = Instant::now();
    let mut first_frame_drawn = false;
    let mut update_check_spawned = !update_check_enabled;
    let mut update_rx: Option<std::sync::mpsc::Receiver<String>> = None;
    let mut needs_redraw = true;
    let mut clean_user_quit = false;
    // Track consecutive immediate Timeout returns as a cross-platform fallback.
    let mut rapid_empty_polls = 0u32;

    loop {
        if term_flag.load(Ordering::Relaxed) {
            break;
        }
        if needs_redraw {
            if terminal.draw(|frame| ui::render(app, frame)).is_err() {
                break;
            }
            first_frame_drawn = true;
            needs_redraw = false;
        }

        let poll_start = Instant::now();
        let has_event = match wait_for_input_or_hangup(Duration::ZERO) {
            PollOutcome::Hangup => break,
            PollOutcome::Ready => match event::poll(Duration::ZERO) {
                Ok(ready) => ready,
                Err(_) => break,
            },
            PollOutcome::Timeout => match event::poll(Duration::ZERO) {
                Ok(true) => true,
                Err(_) => break,
                Ok(false) => match wait_for_input_or_hangup(Duration::from_millis(100)) {
                    PollOutcome::Hangup => break,
                    PollOutcome::Timeout => false,
                    PollOutcome::Ready => match event::poll(Duration::ZERO) {
                        Ok(ready) => ready,
                        Err(_) => break,
                    },
                },
            },
        };

        if !has_event {
            if poll_start.elapsed() < Duration::from_millis(5) {
                rapid_empty_polls = rapid_empty_polls.saturating_add(1);
                if rapid_empty_polls >= 16 || !io::stdin().is_terminal() {
                    break;
                }
            } else {
                rapid_empty_polls = 0;
            }
        } else {
            rapid_empty_polls = 0;
            last_activity = Instant::now();
            // Bounded input coalescing (Vim/Helix event batching + Emacs input-pending-p):
            // drain immediately ready events (up to 512 events or 8 ms / 120 Hz cap) before
            // redrawing, and coalesce runs of plain editor characters into a single rope edit.
            const MAX_BATCH_EVENTS: usize = 512;
            let batch_start = Instant::now();
            let mut batch_count = 0usize;
            let mut pending_chars = String::new();
            let mut should_quit = false;

            loop {
                let ev = match event::read() {
                    Ok(ev) => ev,
                    Err(_) => {
                        should_quit = true;
                        break;
                    }
                };
                match ev {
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
                                clean_user_quit = true;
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
                let more_ready = match event::poll(Duration::ZERO) {
                    Ok(ready) => ready,
                    Err(_) => {
                        should_quit = true;
                        break;
                    }
                };
                if batch_count >= MAX_BATCH_EVENTS
                    || batch_start.elapsed() >= Duration::from_millis(8)
                    || !more_ready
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

        // Defer reading update-prefs and spawning the background update check until after
        // the first frame has rendered and the user has been idle for 500 ms (Emacs
        // `run-with-idle-timer` model: 0 us startup cost, no hitch during active typing).
        if !update_check_spawned
            && first_frame_drawn
            && last_activity.elapsed() >= Duration::from_millis(500)
        {
            update_check_spawned = true;
            update_rx = update::spawn_background_update_check_for_version(
                app.update_prefs_path.clone(),
                current_version,
            );
        }

        // Pump background worker messages (e.g. comp-lsp diagnostics/semantic tokens)
        if app.kernel.pump_inbox() > 0 {
            needs_redraw = true;
        }
        if let Some(ref rx) = update_rx
            && let Ok(latest_tag) = rx.try_recv()
        {
            app.notify_update_available(latest_tag);
            needs_redraw = true;
        }

        // True 2-second post-edit debounce for crash-recovery snapshots
        if let Some(last_edit) = app.last_edit_at
            && app.recovery_dirty
            && last_edit.elapsed() >= Duration::from_millis(250)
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
    Ok(clean_user_quit)
}
