#![forbid(unsafe_code)]

use crossterm::event::{self, Event, KeyEventKind};
use crossterm::execute;
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use dream_kernel::kernel_api_version;
use dream_tui::{TuiApp, ViewMode, ui};
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use std::io;
use std::path::PathBuf;
use std::time::{Duration, Instant};

const HELP_TEXT: &str = "\
Dream TUI — Minimal cross-OS terminal editor & folder explorer on dream-kernel

USAGE:
    dream-tui [OPTIONS] [PATH]

ARGS:
    [PATH]              File to open, directory to explore, or omit for scratch buffer

OPTIONS:
    -h, --help          Print help and keybindings
    -V, --version       Print version and dream-kernel ABI version
        --hex           Start in Hex view mode
        --no-explorer   Start with the Folder Explorer sidebar hidden

KEYBINDINGS:
  Global:
    F1                  Toggle in-app Help & Keybindings panel
    Ctrl+B              Toggle Folder Explorer sidebar
    Tab                 Switch focus between Folder Explorer and Editor
    Ctrl+S / F2         Save / Save As (atomic write)
    Ctrl+H              Toggle Text / Hex view (binary files auto-open in Hex)
    Ctrl+Q              Quit (press twice if buffer has unsaved changes)

  Editor (Modern + QEmacs-style):
    Arrows, PgUp/PgDn   Move cursor and scroll viewport
    Home / Ctrl+A       Beginning of line
    End  / Ctrl+E       End of line (preserves CRLF/LF/Mixed)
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

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut file_arg: Option<PathBuf> = None;
    let mut start_hex = false;
    let mut hide_explorer = false;

    for arg in std::env::args_os().skip(1) {
        if let Some(s) = arg.to_str() {
            match s {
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
                _ if s.starts_with('-') => {
                    eprintln!("dream-tui: unknown option '{s}'\nRun `dream-tui --help` for usage.");
                    std::process::exit(2);
                }
                _ => {}
            }
        }
        file_arg = Some(PathBuf::from(arg));
    }

    let recovery_dir = std::env::temp_dir().join("dream-tui-recovery");
    let mut app = TuiApp::open(file_arg, recovery_dir)?;
    if start_hex {
        app.view_mode = ViewMode::Hex;
    }
    if hide_explorer {
        app.show_explorer = false;
    }

    enable_raw_mode()?;
    let mut stdout = io::stdout();
    execute!(stdout, EnterAlternateScreen)?;
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend)?;

    let run_res = run_loop(&mut terminal, &mut app);

    disable_raw_mode()?;
    execute!(terminal.backend_mut(), LeaveAlternateScreen)?;
    terminal.show_cursor()?;

    run_res?;
    Ok(())
}

fn run_loop(
    terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
    app: &mut TuiApp,
) -> io::Result<()> {
    let mut last_disk_check = Instant::now();
    let mut needs_redraw = true;

    loop {
        if needs_redraw {
            terminal.draw(|frame| ui::render(app, frame))?;
            needs_redraw = false;
        }

        if event::poll(Duration::from_millis(250))? {
            match event::read()? {
                Event::Key(key) if key.kind == KeyEventKind::Press => {
                    if app.handle_key(key) {
                        break;
                    }
                    needs_redraw = true;
                }
                Event::Resize(_, _) => {
                    needs_redraw = true;
                }
                _ => {}
            }
        }

        if last_disk_check.elapsed() >= Duration::from_secs(1) {
            if let Ok(outcome) = app.poll_disk_change() {
                if outcome != dream_kernel::ExternalChangeOutcome::Unchanged {
                    needs_redraw = true;
                }
            }
            last_disk_check = Instant::now();
        }
    }
    Ok(())
}
