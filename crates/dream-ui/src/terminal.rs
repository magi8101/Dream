//! Pure-Rust, `#![forbid(unsafe_code)]`, cross-OS integrated terminal engine for Dream IDE.
//!
//! Features:
//! - Multi-session shell tabs (`+` new session, close session, clear, `Ctrl+C` interrupt).
//! - Persistent working directory (`cd`, `cd ~`, `cd -`, `pwd`), `clear`/`cls`, and `exit`.
//! - Live streaming `stdout` + `stderr` on background threads waking GPUI via `RedrawCoalescer`
//!   (zero polling timers), plus live interactive `stdin` forwarding while a command runs.
//! - ANSI SGR color parser (16-color, 256-color, 24-bit truecolor, bold, dim) with `\r`
//!   carriage-return overwrite and CSI/OSC sanitization.
//! - Bounded scrollback (`4_000` lines × `4 KiB` max line cap) for OOM safety.
//! - Line editing, command history (`Up`/`Down`), and `Tab` path completion in `cwd`.

use dream_sdk::async_api::RedrawCoalescer;
use dream_sdk::platform::default_shell;
use std::collections::VecDeque;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};

/// Maximum retained scrollback lines per terminal session (OOM bound).
pub const MAX_TERMINAL_LINES: usize = 4_000;
/// Maximum UTF-8 byte length of any single rendered terminal line.
const MAX_LINE_BYTES: usize = 4_096;
/// Maximum command history entries retained per session.
const MAX_HISTORY: usize = 500;

/// Active ANSI SGR text attributes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AnsiStyle {
    /// Foreground RGB color (`0xRRGGBB`), or `None` for the active theme's default text color.
    pub fg: Option<u32>,
    pub bold: bool,
    pub dim: bool,
}

/// A single styled text run within a terminal output line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerminalSpan {
    pub text: String,
    pub style: AnsiStyle,
}

/// One rendered line in the terminal scrollback buffer.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TerminalLine {
    pub spans: Vec<TerminalSpan>,
}

impl TerminalLine {
    pub fn plain(text: impl Into<String>, style: AnsiStyle) -> Self {
        let text = text.into();
        if text.is_empty() {
            Self::default()
        } else {
            Self {
                spans: vec![TerminalSpan { text, style }],
            }
        }
    }

    pub fn byte_len(&self) -> usize {
        self.spans.iter().map(|s| s.text.len()).sum()
    }

    pub fn push_str(&mut self, text: &str, style: AnsiStyle) {
        if text.is_empty() {
            return;
        }
        let current = self.byte_len();
        if current >= MAX_LINE_BYTES {
            return;
        }
        let budget = MAX_LINE_BYTES - current;
        let slice = if text.len() <= budget {
            text
        } else {
            let mut end = budget;
            while end > 0 && !text.is_char_boundary(end) {
                end -= 1;
            }
            &text[..end]
        };
        if slice.is_empty() {
            return;
        }
        if let Some(last) = self.spans.last_mut()
            && last.style == style
        {
            last.text.push_str(slice);
        } else {
            self.spans.push(TerminalSpan {
                text: slice.to_owned(),
                style,
            });
        }
    }

    pub fn plain_text(&self) -> String {
        let mut out = String::new();
        for s in &self.spans {
            out.push_str(&s.text);
        }
        out
    }
}

/// Outcome of submitting the active input line (`Enter`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubmitOutcome {
    /// Normal command execution / stdin send / built-in handled.
    Continue,
    /// User typed `exit` to close this terminal session.
    ExitSession,
}

enum TermEvent {
    Output {
        run_id: u64,
        bytes: Vec<u8>,
        is_stderr: bool,
    },
    Exited {
        run_id: u64,
        code: Option<i32>,
    },
}

struct RunningChild {
    run_id: u64,
    command_label: String,
    stdin: Option<ChildStdin>,
    child: Arc<Mutex<Option<Child>>>,
    killed: Arc<AtomicBool>,
}

impl RunningChild {
    fn kill_now(&mut self) {
        self.killed.store(true, Ordering::SeqCst);
        self.stdin = None;
        if let Ok(mut guard) = self.child.lock()
            && let Some(ref mut child) = *guard
        {
            let _ = child.kill();
        }
    }
}

impl Drop for RunningChild {
    fn drop(&mut self) {
        self.kill_now();
    }
}

/// Stateful incremental ANSI parser for streaming byte chunks.
#[derive(Debug, Default)]
enum AnsiParseState {
    #[default]
    Normal,
    Esc,
    Csi(String),
    Osc,
    OscEsc,
}

/// One interactive terminal session inside Dream's bottom panel.
pub struct TerminalSession {
    pub id: u64,
    pub title: String,
    pub cwd: PathBuf,
    prev_cwd: Option<PathBuf>,
    pub lines: VecDeque<TerminalLine>,
    current_line: TerminalLine,
    current_style: AnsiStyle,
    parse_state: AnsiParseState,
    pub input: String,
    pub cursor: usize,
    history: Vec<String>,
    history_idx: Option<usize>,
    history_draft: String,
    next_run_id: u64,
    running: Option<RunningChild>,
    tx: mpsc::Sender<TermEvent>,
    rx: mpsc::Receiver<TermEvent>,
    redraw: Arc<RedrawCoalescer>,
}

impl TerminalSession {
    pub fn new(id: u64, cwd: PathBuf, redraw: Arc<RedrawCoalescer>) -> Self {
        let shell_path = default_shell();
        let shell_name = Path::new(&shell_path)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("shell")
            .to_owned();
        let (tx, rx) = mpsc::channel();
        let mut session = Self {
            id,
            title: shell_name,
            cwd,
            prev_cwd: None,
            lines: VecDeque::with_capacity(256),
            current_line: TerminalLine::default(),
            current_style: AnsiStyle::default(),
            parse_state: AnsiParseState::Normal,
            input: String::new(),
            cursor: 0,
            history: Vec::new(),
            history_idx: None,
            history_draft: String::new(),
            next_run_id: 1,
            running: None,
            tx,
            rx,
            redraw,
        };
        session.push_line(TerminalLine::plain(
            format!(
                "Dream Integrated Terminal ({}) · {} · Ctrl+C stop · Ctrl+L clear · Tab complete",
                session.title,
                session.cwd.display()
            ),
            AnsiStyle {
                fg: Some(0x6A9955),
                bold: false,
                dim: true,
            },
        ));
        session
    }

    /// Returns the running command label if a child process is currently active.
    pub fn running_command(&self) -> Option<&str> {
        self.running.as_ref().map(|r| r.command_label.as_str())
    }

    pub fn is_running(&self) -> bool {
        self.running.is_some()
    }

    /// Returns a compact display string for `cwd` (replacing `$HOME` with `~`).
    pub fn display_cwd(&self) -> String {
        if let Ok(home) = std::env::var("HOME")
            && !home.is_empty()
            && let Ok(rel) = self.cwd.strip_prefix(&home)
        {
            return if rel.as_os_str().is_empty() {
                "~".to_owned()
            } else {
                format!("~/{}", rel.display())
            };
        }
        self.cwd.display().to_string()
    }

    /// Returns all visible lines including any partial un-terminated line currently streaming.
    pub fn visible_lines(&self) -> impl Iterator<Item = &TerminalLine> {
        let partial = (!self.current_line.spans.is_empty()).then_some(&self.current_line);
        self.lines.iter().chain(partial)
    }

    /// Drains all queued output/exit events from background reader threads.
    /// Returns `true` if any state changed.
    pub fn drain_events(&mut self) -> bool {
        let mut changed = false;
        while let Ok(ev) = self.rx.try_recv() {
            match ev {
                TermEvent::Output {
                    run_id,
                    bytes,
                    is_stderr,
                } => {
                    if self.running.as_ref().is_some_and(|r| r.run_id == run_id)
                        || self.running.is_none()
                    {
                        self.ingest_bytes(&bytes, is_stderr);
                        changed = true;
                    }
                }
                TermEvent::Exited { run_id, code } => {
                    if self.running.as_ref().is_some_and(|r| r.run_id == run_id) {
                        let was_killed = self
                            .running
                            .as_ref()
                            .is_some_and(|r| r.killed.load(Ordering::SeqCst));
                        self.running = None;
                        self.flush_current_line();
                        self.current_style = AnsiStyle::default();
                        self.parse_state = AnsiParseState::Normal;
                        if !was_killed
                            && let Some(c) = code
                            && c != 0
                        {
                            self.push_line(TerminalLine::plain(
                                format!("[process exited with code {c}]"),
                                AnsiStyle {
                                    fg: Some(0xF14C4C),
                                    bold: false,
                                    dim: true,
                                },
                            ));
                        }
                        changed = true;
                    }
                }
            }
        }
        changed
    }

    pub fn clear(&mut self) {
        self.lines.clear();
        self.current_line = TerminalLine::default();
        self.current_style = AnsiStyle::default();
        self.parse_state = AnsiParseState::Normal;
    }

    /// Sends `^C` interrupt: kills any running child, or cancels the current input line.
    /// Returns `true` if an action was taken (so caller knows not to fall back to clipboard copy).
    pub fn interrupt(&mut self) -> bool {
        if let Some(mut running) = self.running.take() {
            running.kill_now();
            self.flush_current_line();
            self.push_line(TerminalLine::plain(
                "^C",
                AnsiStyle {
                    fg: Some(0xF14C4C),
                    bold: true,
                    dim: false,
                },
            ));
            self.input.clear();
            self.cursor = 0;
            self.current_style = AnsiStyle::default();
            self.parse_state = AnsiParseState::Normal;
            return true;
        }
        if !self.input.is_empty() {
            let prompt_echo = format!("{} ❯ {}^C", self.display_cwd(), self.input);
            self.push_line(TerminalLine::plain(
                prompt_echo,
                AnsiStyle {
                    fg: Some(0x8B949E),
                    bold: false,
                    dim: true,
                },
            ));
            self.input.clear();
            self.cursor = 0;
            self.history_idx = None;
            return true;
        }
        false
    }

    /// Returns the last 200 lines of plain output for clipboard copy.
    pub fn recent_plain_output(&self) -> String {
        let start = self.lines.len().saturating_sub(200);
        self.lines
            .iter()
            .skip(start)
            .map(TerminalLine::plain_text)
            .collect::<Vec<_>>()
            .join("\n")
    }

    // ---- Line editing ----

    pub fn insert_str(&mut self, text: &str) {
        let clean = text.replace(['\r', '\n'], " ");
        if clean.is_empty() {
            return;
        }
        let pos = self.cursor.min(self.input.len());
        self.input.insert_str(pos, &clean);
        self.cursor = pos + clean.len();
    }

    pub fn backspace(&mut self) {
        if self.cursor == 0 || self.input.is_empty() {
            return;
        }
        let prev = prev_char_boundary(&self.input, self.cursor);
        self.input.replace_range(prev..self.cursor, "");
        self.cursor = prev;
    }

    pub fn delete_forward(&mut self) {
        if self.cursor >= self.input.len() {
            return;
        }
        let next = next_char_boundary(&self.input, self.cursor);
        self.input.replace_range(self.cursor..next, "");
    }

    pub fn delete_word_back(&mut self) {
        if self.cursor == 0 {
            return;
        }
        let bytes = self.input.as_bytes();
        let mut p = self.cursor;
        while p > 0 && bytes[p - 1].is_ascii_whitespace() {
            p -= 1;
        }
        while p > 0 && !bytes[p - 1].is_ascii_whitespace() {
            p -= 1;
        }
        while p > 0 && !self.input.is_char_boundary(p) {
            p -= 1;
        }
        self.input.replace_range(p..self.cursor, "");
        self.cursor = p;
    }

    pub fn move_left(&mut self) {
        self.cursor = prev_char_boundary(&self.input, self.cursor);
    }

    pub fn move_right(&mut self) {
        self.cursor = next_char_boundary(&self.input, self.cursor);
    }

    pub fn move_home(&mut self) {
        self.cursor = 0;
    }

    pub fn move_end(&mut self) {
        self.cursor = self.input.len();
    }

    pub fn history_prev(&mut self) {
        if self.history.is_empty() {
            return;
        }
        let next_idx = match self.history_idx {
            None => {
                self.history_draft = self.input.clone();
                self.history.len() - 1
            }
            Some(0) => 0,
            Some(i) => i - 1,
        };
        self.history_idx = Some(next_idx);
        self.input = self.history[next_idx].clone();
        self.cursor = self.input.len();
    }

    pub fn history_next(&mut self) {
        let Some(idx) = self.history_idx else {
            return;
        };
        if idx + 1 >= self.history.len() {
            self.history_idx = None;
            self.input = std::mem::take(&mut self.history_draft);
        } else {
            self.history_idx = Some(idx + 1);
            self.input = self.history[idx + 1].clone();
        }
        self.cursor = self.input.len();
    }

    /// Completes the last whitespace-delimited token against filenames/directories in `cwd`.
    pub fn tab_complete(&mut self) {
        let prefix_part = &self.input[..self.cursor.min(self.input.len())];
        let token_start = prefix_part
            .rfind(char::is_whitespace)
            .map(|i| i + 1)
            .unwrap_or(0);
        let token = &prefix_part[token_start..];
        let (dir_prefix, base_prefix) = match token.rfind(['/', '\\']) {
            Some(idx) => (&token[..=idx], &token[idx + 1..]),
            None => ("", token),
        };
        let search_dir = if dir_prefix.is_empty() {
            self.cwd.clone()
        } else {
            let p = Path::new(dir_prefix);
            if p.is_absolute() {
                p.to_path_buf()
            } else {
                self.cwd.join(p)
            }
        };
        let Ok(entries) = std::fs::read_dir(&search_dir) else {
            return;
        };
        let mut matches: Vec<(String, bool)> = entries
            .flatten()
            .filter_map(|e| {
                let name = e.file_name().to_string_lossy().into_owned();
                if name.starts_with(base_prefix) {
                    let is_dir = e.file_type().is_ok_and(|ft| ft.is_dir());
                    Some((name, is_dir))
                } else {
                    None
                }
            })
            .collect();
        matches.sort_by(|a, b| a.0.cmp(&b.0));
        if matches.is_empty() {
            return;
        }
        if matches.len() == 1 {
            let (name, is_dir) = &matches[0];
            let mut completed = format!("{dir_prefix}{name}");
            if *is_dir {
                completed.push('/');
            }
            self.input.replace_range(token_start..self.cursor, &completed);
            self.cursor = token_start + completed.len();
        } else {
            // Extend to longest common prefix
            let first = &matches[0].0;
            let mut lcp_len = first.len();
            for (name, _) in &matches[1..] {
                let common = first
                    .bytes()
                    .zip(name.bytes())
                    .take_while(|(a, b)| a == b)
                    .count();
                lcp_len = lcp_len.min(common);
            }
            while lcp_len > 0 && !first.is_char_boundary(lcp_len) {
                lcp_len -= 1;
            }
            if lcp_len > base_prefix.len() {
                let completed = format!("{dir_prefix}{}", &first[..lcp_len]);
                self.input.replace_range(token_start..self.cursor, &completed);
                self.cursor = token_start + completed.len();
            } else {
                // Show candidates
                let preview = matches
                    .iter()
                    .take(12)
                    .map(|(n, d)| if *d { format!("{n}/") } else { n.clone() })
                    .collect::<Vec<_>>()
                    .join("  ");
                self.push_line(TerminalLine::plain(
                    preview,
                    AnsiStyle {
                        fg: Some(0x9CDCFE),
                        bold: false,
                        dim: true,
                    },
                ));
            }
        }
    }

    /// Submits the current input line (`Enter`): forwards to running child stdin or runs command.
    pub fn submit(&mut self) -> SubmitOutcome {
        let raw = std::mem::take(&mut self.input);
        self.cursor = 0;
        self.history_idx = None;
        self.history_draft.clear();

        // If a command is currently running, forward line to its stdin
        if self.running.is_some() {
            if let Some(ref mut running) = self.running
                && let Some(ref mut stdin) = running.stdin
            {
                let _ = stdin.write_all(raw.as_bytes());
                let _ = stdin.write_all(b"\n");
                let _ = stdin.flush();
            }
            let mut echo = TerminalLine::default();
            echo.push_str(
                &raw,
                AnsiStyle {
                    fg: Some(0xD4D4D4),
                    bold: false,
                    dim: false,
                },
            );
            self.push_line(echo);
            return SubmitOutcome::Continue;
        }

        let trimmed = raw.trim();
        // Echo prompt + command
        let mut prompt_line = TerminalLine::default();
        prompt_line.push_str(
            &self.display_cwd(),
            AnsiStyle {
                fg: Some(0x4EC9B0),
                bold: true,
                dim: false,
            },
        );
        prompt_line.push_str(
            " ❯ ",
            AnsiStyle {
                fg: Some(0x569CD6),
                bold: true,
                dim: false,
            },
        );
        prompt_line.push_str(trimmed, AnsiStyle::default());
        self.push_line(prompt_line);

        if trimmed.is_empty() {
            return SubmitOutcome::Continue;
        }

        if self.history.last().map(String::as_str) != Some(trimmed) {
            self.history.push(trimmed.to_owned());
            if self.history.len() > MAX_HISTORY {
                self.history.remove(0);
            }
        }

        // Handle built-ins cleanly
        if trimmed == "clear" || trimmed == "cls" {
            self.clear();
            return SubmitOutcome::Continue;
        }
        if trimmed == "exit" || trimmed == "logout" {
            return SubmitOutcome::ExitSession;
        }
        if trimmed == "pwd" {
            let text = self.cwd.display().to_string();
            self.push_line(TerminalLine::plain(text, AnsiStyle::default()));
            return SubmitOutcome::Continue;
        }
        if trimmed == "cd" || trimmed.starts_with("cd ") {
            self.handle_cd(trimmed.strip_prefix("cd").unwrap_or("").trim());
            return SubmitOutcome::Continue;
        }

        self.spawn_command(trimmed);
        SubmitOutcome::Continue
    }

    fn handle_cd(&mut self, arg: &str) {
        let arg = arg.trim_matches('"').trim_matches('\'');
        let target = if arg.is_empty() || arg == "~" {
            std::env::var("HOME")
                .or_else(|_| std::env::var("USERPROFILE"))
                .map(PathBuf::from)
                .unwrap_or_else(|_| self.cwd.clone())
        } else if arg == "-" {
            match &self.prev_cwd {
                Some(prev) => prev.clone(),
                None => {
                    self.push_line(TerminalLine::plain(
                        "cd: OLDPWD not set",
                        AnsiStyle {
                            fg: Some(0xF14C4C),
                            bold: false,
                            dim: false,
                        },
                    ));
                    return;
                }
            }
        } else if let Some(rest) = arg.strip_prefix("~/") {
            let home = std::env::var("HOME")
                .or_else(|_| std::env::var("USERPROFILE"))
                .map(PathBuf::from)
                .unwrap_or_else(|_| self.cwd.clone());
            home.join(rest)
        } else {
            let p = Path::new(arg);
            if p.is_absolute() {
                p.to_path_buf()
            } else {
                self.cwd.join(p)
            }
        };

        match std::fs::canonicalize(&target) {
            Ok(canon) if canon.is_dir() => {
                self.prev_cwd = Some(self.cwd.clone());
                self.cwd = canon;
            }
            Ok(_) => {
                self.push_line(TerminalLine::plain(
                    format!("cd: not a directory: {arg}"),
                    AnsiStyle {
                        fg: Some(0xF14C4C),
                        bold: false,
                        dim: false,
                    },
                ));
            }
            Err(e) => {
                self.push_line(TerminalLine::plain(
                    format!("cd: {arg}: {e}"),
                    AnsiStyle {
                        fg: Some(0xF14C4C),
                        bold: false,
                        dim: false,
                    },
                ));
            }
        }
    }

    fn spawn_command(&mut self, cmd_str: &str) {
        let mut cmd = if cfg!(windows) {
            let mut c = Command::new("cmd.exe");
            c.args(["/C", cmd_str]);
            c
        } else {
            let shell = default_shell();
            let mut c = Command::new(shell);
            c.args(["-c", cmd_str]);
            c
        };
        cmd.current_dir(&self.cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .env("TERM", "xterm-256color")
            .env("CLICOLOR", "1")
            .env("CLICOLOR_FORCE", "1")
            .env("CARGO_TERM_COLOR", "always")
            .env("GIT_PAGER", "cat");

        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) => {
                self.push_line(TerminalLine::plain(
                    format!("dream-terminal: failed to spawn shell: {e}"),
                    AnsiStyle {
                        fg: Some(0xF14C4C),
                        bold: false,
                        dim: false,
                    },
                ));
                return;
            }
        };

        let run_id = self.next_run_id;
        self.next_run_id = self.next_run_id.wrapping_add(1);

        let stdin = child.stdin.take();
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let child_arc = Arc::new(Mutex::new(Some(child)));
        let killed = Arc::new(AtomicBool::new(false));

        let spawn_reader =
            |mut pipe: Box<dyn Read + Send>, is_stderr: bool, tx: mpsc::Sender<TermEvent>, redraw: Arc<RedrawCoalescer>| {
                let _ = std::thread::Builder::new()
                    .name(if is_stderr {
                        "dream-term-err".into()
                    } else {
                        "dream-term-out".into()
                    })
                    .spawn(move || {
                        let mut buf = [0u8; 4096];
                        loop {
                            match pipe.read(&mut buf) {
                                Ok(0) | Err(_) => break,
                                Ok(n) => {
                                    if tx
                                        .send(TermEvent::Output {
                                            run_id,
                                            bytes: buf[..n].to_vec(),
                                            is_stderr,
                                        })
                                        .is_err()
                                    {
                                        break;
                                    }
                                    redraw.notify();
                                }
                            }
                        }
                    });
            };

        let out_handle = stdout.map(|s| {
            let tx = self.tx.clone();
            let redraw = Arc::clone(&self.redraw);
            spawn_reader(Box::new(s), false, tx, redraw);
        });
        let _ = out_handle;
        if let Some(s) = stderr {
            spawn_reader(Box::new(s), true, self.tx.clone(), Arc::clone(&self.redraw));
        }

        // Waiter thread polls briefly without blocking `kill_now()` from acquiring `child_arc`
        let waiter_child = Arc::clone(&child_arc);
        let waiter_tx = self.tx.clone();
        let waiter_redraw = Arc::clone(&self.redraw);
        let _ = std::thread::Builder::new()
            .name("dream-term-wait".into())
            .spawn(move || {
                loop {
                    let status = {
                        let Ok(mut guard) = waiter_child.lock() else {
                            break;
                        };
                        match guard.as_mut() {
                            Some(child) => match child.try_wait() {
                                Ok(Some(st)) => {
                                    *guard = None;
                                    Some(st.code())
                                }
                                Ok(None) => None,
                                Err(_) => {
                                    *guard = None;
                                    Some(None)
                                }
                            },
                            None => break,
                        }
                    };
                    if let Some(code) = status {
                        // Brief grace window so reader threads flush final pipe bytes
                        std::thread::sleep(std::time::Duration::from_millis(12));
                        let _ = waiter_tx.send(TermEvent::Exited { run_id, code });
                        waiter_redraw.notify();
                        break;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(15));
                }
            });

        self.running = Some(RunningChild {
            run_id,
            command_label: cmd_str.to_owned(),
            stdin,
            child: child_arc,
            killed,
        });
    }

    // ---- ANSI SGR streaming ingestion ----

    pub fn ingest_bytes(&mut self, bytes: &[u8], is_stderr: bool) {
        let text = String::from_utf8_lossy(bytes);
        let fallback_style = if is_stderr {
            AnsiStyle {
                fg: Some(0xF48771),
                bold: false,
                dim: false,
            }
        } else {
            AnsiStyle::default()
        };

        let mut run_buf = String::new();
        for ch in text.chars() {
            match &mut self.parse_state {
                AnsiParseState::Normal => match ch {
                    '\x1b' => {
                        self.flush_run_buf(&mut run_buf, fallback_style);
                        self.parse_state = AnsiParseState::Esc;
                    }
                    '\n' => {
                        self.flush_run_buf(&mut run_buf, fallback_style);
                        self.flush_current_line();
                    }
                    '\r' => {
                        self.flush_run_buf(&mut run_buf, fallback_style);
                        // Carriage return overwrites current partial line (cargo/curl progress bars)
                        self.current_line.spans.clear();
                    }
                    '\t' => {
                        run_buf.push_str("    ");
                    }
                    c if c.is_control() => {}
                    c => run_buf.push(c),
                },
                AnsiParseState::Esc => match ch {
                    '[' => self.parse_state = AnsiParseState::Csi(String::new()),
                    ']' => self.parse_state = AnsiParseState::Osc,
                    _ => self.parse_state = AnsiParseState::Normal,
                },
                AnsiParseState::Csi(params) => {
                    if ('@'..='~').contains(&ch) {
                        let seq = std::mem::take(params);
                        if ch == 'm' {
                            apply_sgr(&mut self.current_style, &seq);
                        }
                        self.parse_state = AnsiParseState::Normal;
                    } else if params.len() < 64 {
                        params.push(ch);
                    }
                }
                AnsiParseState::Osc => {
                    if ch == '\x07' {
                        self.parse_state = AnsiParseState::Normal;
                    } else if ch == '\x1b' {
                        self.parse_state = AnsiParseState::OscEsc;
                    }
                }
                AnsiParseState::OscEsc => {
                    self.parse_state = AnsiParseState::Normal;
                }
            }
        }
        self.flush_run_buf(&mut run_buf, fallback_style);
    }

    fn flush_run_buf(&mut self, run_buf: &mut String, fallback_style: AnsiStyle) {
        if run_buf.is_empty() {
            return;
        }
        let style = if self.current_style == AnsiStyle::default() {
            fallback_style
        } else {
            self.current_style
        };
        self.current_line.push_str(run_buf, style);
        run_buf.clear();
    }

    fn flush_current_line(&mut self) {
        let line = std::mem::take(&mut self.current_line);
        self.push_line(line);
    }

    fn push_line(&mut self, line: TerminalLine) {
        self.lines.push_back(line);
        while self.lines.len() > MAX_TERMINAL_LINES {
            self.lines.pop_front();
        }
    }
}

/// Manages one or more integrated terminal sessions for the Dream IDE window.
pub struct TerminalManager {
    pub sessions: Vec<TerminalSession>,
    pub active: usize,
    next_id: u64,
    default_cwd: PathBuf,
    redraw: Arc<RedrawCoalescer>,
}

impl TerminalManager {
    pub fn new(workspace_root: PathBuf, redraw: Arc<RedrawCoalescer>) -> Self {
        let first = TerminalSession::new(1, workspace_root.clone(), Arc::clone(&redraw));
        Self {
            sessions: vec![first],
            active: 0,
            next_id: 2,
            default_cwd: workspace_root,
            redraw,
        }
    }

    pub fn active(&self) -> &TerminalSession {
        &self.sessions[self.active.min(self.sessions.len() - 1)]
    }

    pub fn active_mut(&mut self) -> &mut TerminalSession {
        let idx = self.active.min(self.sessions.len() - 1);
        &mut self.sessions[idx]
    }

    pub fn new_session(&mut self) {
        let id = self.next_id;
        self.next_id += 1;
        let cwd = self.default_cwd.clone();
        self.sessions
            .push(TerminalSession::new(id, cwd, Arc::clone(&self.redraw)));
        self.active = self.sessions.len() - 1;
    }

    /// Closes session at `idx`. Returns `true` if that was the final session (so caller
    /// may hide the panel; a fresh idle session is recreated for next open).
    pub fn close_session(&mut self, idx: usize) -> bool {
        if self.sessions.len() <= 1 {
            let cwd = self.default_cwd.clone();
            let id = self.next_id;
            self.next_id += 1;
            self.sessions[0] = TerminalSession::new(id, cwd, Arc::clone(&self.redraw));
            self.active = 0;
            return true;
        }
        if idx < self.sessions.len() {
            self.sessions.remove(idx);
            self.active = self.active.min(self.sessions.len() - 1);
        }
        false
    }

    pub fn set_default_cwd(&mut self, new_root: PathBuf) {
        self.default_cwd = new_root.clone();
        // If the only session is still idle with no command history, keep its cwd synced.
        if self.sessions.len() == 1
            && !self.sessions[0].is_running()
            && self.sessions[0].history.is_empty()
        {
            self.sessions[0].cwd = new_root;
        }
    }

    pub fn drain_events(&mut self) -> bool {
        let mut changed = false;
        for session in &mut self.sessions {
            if session.drain_events() {
                changed = true;
            }
        }
        changed
    }

    pub fn any_running(&self) -> bool {
        self.sessions.iter().any(TerminalSession::is_running)
    }
}

fn prev_char_boundary(s: &str, idx: usize) -> usize {
    let mut i = idx.min(s.len());
    if i == 0 {
        return 0;
    }
    i -= 1;
    while i > 0 && !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

fn next_char_boundary(s: &str, idx: usize) -> usize {
    let mut i = idx.min(s.len());
    if i >= s.len() {
        return s.len();
    }
    i += 1;
    while i < s.len() && !s.is_char_boundary(i) {
        i += 1;
    }
    i
}

fn apply_sgr(style: &mut AnsiStyle, params: &str) {
    if params.is_empty() {
        *style = AnsiStyle::default();
        return;
    }
    let nums: Vec<u16> = params
        .split(';')
        .map(|p| p.parse::<u16>().unwrap_or(0))
        .collect();
    let mut i = 0;
    while i < nums.len() {
        match nums[i] {
            0 => *style = AnsiStyle::default(),
            1 => style.bold = true,
            2 => style.dim = true,
            22 => {
                style.bold = false;
                style.dim = false;
            }
            30 => style.fg = Some(0x484F58), // black / dark gray
            31 => style.fg = Some(0xF14C4C), // red
            32 => style.fg = Some(0x23D18B), // green
            33 => style.fg = Some(0xF5F543), // yellow
            34 => style.fg = Some(0x3B8EEA), // blue
            35 => style.fg = Some(0xD670D6), // magenta
            36 => style.fg = Some(0x29B8DB), // cyan
            37 => style.fg = Some(0xE5E5E5), // white
            39 => style.fg = None,
            90 => style.fg = Some(0x666666),
            91 => style.fg = Some(0xFF6B6B),
            92 => style.fg = Some(0x3FB950),
            93 => style.fg = Some(0xE3B341),
            94 => style.fg = Some(0x58A6FF),
            95 => style.fg = Some(0xBC8CFF),
            96 => style.fg = Some(0x56D4DD),
            97 => style.fg = Some(0xFFFFFF),
            38 if i + 2 < nums.len() && nums[i + 1] == 5 => {
                style.fg = Some(ansi_256_to_rgb(nums[i + 2] as u8));
                i += 2;
            }
            38 if i + 4 < nums.len() && nums[i + 1] == 2 => {
                let r = (nums[i + 2].min(255)) as u32;
                let g = (nums[i + 3].min(255)) as u32;
                let b = (nums[i + 4].min(255)) as u32;
                style.fg = Some((r << 16) | (g << 8) | b);
                i += 4;
            }
            _ => {}
        }
        i += 1;
    }
}

fn ansi_256_to_rgb(n: u8) -> u32 {
    match n {
        0 => 0x000000,
        1 => 0xCD3131,
        2 => 0x0DBC79,
        3 => 0xE5E510,
        4 => 0x2472C8,
        5 => 0xBC3FBC,
        6 => 0x11A8CD,
        7 => 0xE5E5E5,
        8 => 0x666666,
        9 => 0xF14C4C,
        10 => 0x23D18B,
        11 => 0xF5F543,
        12 => 0x3B8EEA,
        13 => 0xD670D6,
        14 => 0x29B8DB,
        15 => 0xFFFFFF,
        16..=231 => {
            let v = n - 16;
            let r = v / 36;
            let g = (v % 36) / 6;
            let b = v % 6;
            let map = |c: u8| if c == 0 { 0u32 } else { 55 + 40 * u32::from(c) };
            (map(r) << 16) | (map(g) << 8) | map(b)
        }
        232..=255 => {
            let gray = 8 + 10 * u32::from(n - 232);
            (gray << 16) | (gray << 8) | gray
        }
    }
}
