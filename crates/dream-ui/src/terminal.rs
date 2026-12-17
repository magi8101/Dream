//! Real cross-OS PTY terminal emulator (`portable-pty` + `vt100`) with a custom GPU-painted
//! GPUI `0.3.0` canvas element (`TerminalCanvasElement`).
//!
//! - 100% safe Dream code (`#![forbid(unsafe_code)]`), MIT-licensed stack (`portable-pty` + `vt100`).
//! - Runs a real persistent OS shell (`$SHELL` / `/bin/sh` on Unix, `powershell.exe` / `cmd.exe` on
//!   Windows ConPTY): `export`, `alias`, `venv`, `cd`, `python` REPL, `vim`, `htop`, `less`, and
//!   even `dream -nw` work interactively.
//! - Zero-polling wakeups: background PTY reader thread parses VT100/xterm bytes into `vt100::Parser`
//!   and wakes GPUI via `RedrawCoalescer`.
//! - Dynamic grid resize (`SIGWINCH` / ConPTY resize) whenever the bottom panel sash or window resizes.

use crate::theme_bridge::{c, hsla_color};
use dream_sdk::async_api::RedrawCoalescer;
use dream_sdk::platform::default_shell;
use dream_workbench::theme::{DreamTheme, RgbaColor, ThemeKind};
use gpui::{
    App, Bounds, Element, ElementId, Font, FontStyle, FontWeight, GlobalElementId, Hitbox,
    InspectorElementId, LayoutId, Pixels, ShapedLine, Style, TextRun, UnderlineStyle, Window,
    fill, point, px, size,
};
use portable_pty::{Child, CommandBuilder, MasterPty, PtySize, native_pty_system};
use std::io::{Read, Write};
use std::num::NonZeroU16;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

/// Scrollback history depth per PTY session (bounded for OOM safety).
const SCROLLBACK_LINES: usize = 4_000;
const INITIAL_ROWS: u16 = 24;
const INITIAL_COLS: u16 = 100;
const TERM_PAD_X: f32 = 10.0;
const TERM_PAD_Y: f32 = 8.0;

fn nz(v: u16) -> NonZeroU16 {
    NonZeroU16::new(v.max(1)).unwrap_or(NonZeroU16::MIN)
}

/// Arrow key direction for VT100/xterm encoding.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArrowDir {
    Up,
    Down,
    Right,
    Left,
}

/// One live (or lazily-spawned) cross-OS PTY terminal session.
pub struct TerminalSession {
    pub id: u64,
    pub title: String,
    pub cwd: PathBuf,
    parser: Arc<Mutex<vt100::Parser>>,
    master: Arc<Mutex<Option<Box<dyn MasterPty + Send>>>>,
    dims: Arc<Mutex<(u16, u16)>>,
    writer: Arc<Mutex<Option<Box<dyn Write + Send>>>>,
    child: Option<Box<dyn Child + Send + Sync>>,
    spawned: bool,
    alive: Arc<AtomicBool>,
    dirty: Arc<AtomicBool>,
    scrollback_offset: usize,
    scroll_accum: f32,
    redraw: Arc<RedrawCoalescer>,
}

impl TerminalSession {
    /// Creates a lazily-spawned terminal session (zero PTY/process cost until opened).
    pub fn new_lazy(id: u64, cwd: PathBuf, redraw: Arc<RedrawCoalescer>) -> Self {
        let shell_path = preferred_shell_path();
        let shell_name = Path::new(&shell_path)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("shell")
            .trim_end_matches(".exe")
            .to_owned();
        Self {
            id,
            title: shell_name,
            cwd,
            parser: Arc::new(Mutex::new(vt100::Parser::new(
                nz(INITIAL_ROWS),
                nz(INITIAL_COLS),
                SCROLLBACK_LINES,
            ))),
            master: Arc::new(Mutex::new(None)),
            dims: Arc::new(Mutex::new((INITIAL_ROWS, INITIAL_COLS))),
            writer: Arc::new(Mutex::new(None)),
            child: None,
            spawned: false,
            alive: Arc::new(AtomicBool::new(false)),
            dirty: Arc::new(AtomicBool::new(false)),
            scrollback_offset: 0,
            scroll_accum: 0.0,
            redraw,
        }
    }

    /// Returns a lock-safe resize callback suitable for `TerminalCanvasElement::prepaint`.
    pub fn resize_callback(&self) -> impl Fn(u16, u16) + 'static {
        let parser = Arc::clone(&self.parser);
        let master = Arc::clone(&self.master);
        let dims = Arc::clone(&self.dims);
        move |rows: u16, cols: u16| {
            let rows = rows.clamp(4, 200);
            let cols = cols.clamp(20, 400);
            if let Ok(mut d) = dims.lock() {
                if *d == (rows, cols) {
                    return;
                }
                *d = (rows, cols);
            }
            if let Ok(mut p) = parser.lock() {
                p.set_size(nz(rows), nz(cols));
            }
            if let Ok(m) = master.lock()
                && let Some(ref pty) = *m
            {
                let _ = pty.resize(PtySize {
                    rows,
                    cols,
                    pixel_width: 0,
                    pixel_height: 0,
                });
            }
        }
    }

    /// Spawns the real PTY shell if it has not been started yet.
    pub fn ensure_spawned(&mut self) {
        if self.spawned {
            return;
        }
        self.spawned = true;
        if let Err(err) = self.spawn_pty() {
            let msg = format!("\r\n\x1b[31m[dream-terminal] failed to start PTY: {err}\x1b[0m\r\n");
            if let Ok(mut p) = self.parser.lock() {
                p.process(msg.as_bytes());
            }
            self.alive.store(false, Ordering::SeqCst);
            self.dirty.store(true, Ordering::SeqCst);
            self.redraw.notify();
        }
    }

    fn spawn_pty(&mut self) -> Result<(), String> {
        let (rows, cols) = self
            .dims
            .lock()
            .map(|d| *d)
            .unwrap_or((INITIAL_ROWS, INITIAL_COLS));
        let pty_system = native_pty_system();
        let pair = pty_system
            .openpty(PtySize {
                rows,
                cols,
                pixel_width: 0,
                pixel_height: 0,
            })
            .map_err(|e| e.to_string())?;

        let shell = preferred_shell_path();
        let mut cmd = CommandBuilder::new(&shell);
        if self.cwd.is_dir() {
            cmd.cwd(&self.cwd);
        }
        cmd.env("TERM", "xterm-256color");
        cmd.env("COLORTERM", "truecolor");
        cmd.env("CLICOLOR", "1");
        cmd.env("CARGO_TERM_COLOR", "always");
        cmd.env("DREAM_TERMINAL", "1");

        let child = pair
            .slave
            .spawn_command(cmd)
            .map_err(|e| format!("{shell}: {e}"))?;
        // Drop slave immediately so master sees EOF when shell exits
        drop(pair.slave);

        let mut reader = pair
            .master
            .try_clone_reader()
            .map_err(|e| format!("pty reader: {e}"))?;
        let writer = pair
            .master
            .take_writer()
            .map_err(|e| format!("pty writer: {e}"))?;

        if let Ok(mut w) = self.writer.lock() {
            *w = Some(writer);
        }
        if let Ok(mut m) = self.master.lock() {
            *m = Some(pair.master);
        }
        self.child = Some(child);

        self.alive.store(true, Ordering::SeqCst);
        let parser_bg = Arc::clone(&self.parser);
        let writer_bg = Arc::clone(&self.writer);
        let alive_bg = Arc::clone(&self.alive);
        let dirty_bg = Arc::clone(&self.dirty);
        let redraw_bg = Arc::clone(&self.redraw);

        let _ = std::thread::Builder::new()
            .name(format!("dream-pty-{}", self.id))
            .spawn(move || {
                let mut buf = [0u8; 8192];
                let mut query_tail = Vec::with_capacity(16);
                loop {
                    match reader.read(&mut buf) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            let chunk = &buf[..n];
                            let cursor_pos = if let Ok(mut p) = parser_bg.lock() {
                                p.process(chunk);
                                p.screen().cursor_position()
                            } else {
                                (0, 0)
                            };
                            // Answer VT100 DSR/CPR (`\x1b[6n`, `\x1b[5n`) and DA1 (`\x1b[c`, `\x1b[0c`)
                            // queries immediately — Windows ConPTY (`conhost.exe`) blocks waiting
                            // for a Cursor Position Report reply before flushing shell output!
                            let replies = collect_vt_query_replies(chunk, &mut query_tail, cursor_pos);
                            if !replies.is_empty()
                                && let Ok(mut guard) = writer_bg.lock()
                                && let Some(ref mut w) = *guard
                            {
                                let _ = w.write_all(&replies);
                                let _ = w.flush();
                            }
                            dirty_bg.store(true, Ordering::SeqCst);
                            redraw_bg.notify();
                        }
                    }
                }
                alive_bg.store(false, Ordering::SeqCst);
                if let Ok(mut p) = parser_bg.lock() {
                    p.process(b"\r\n\x1b[2m[shell exited - press Enter or + to start a new session]\x1b[0m\r\n");
                }
                dirty_bg.store(true, Ordering::SeqCst);
                redraw_bg.notify();
            });

        Ok(())
    }

    pub fn is_alive(&self) -> bool {
        self.alive.load(Ordering::SeqCst)
    }

    pub fn is_spawned(&self) -> bool {
        self.spawned
    }

    pub fn scrollback_offset(&self) -> usize {
        self.scrollback_offset
    }

    /// Consumes the dirty flag set by the background PTY reader.
    pub fn drain_dirty(&mut self) -> bool {
        self.dirty.swap(false, Ordering::SeqCst)
    }

    /// Writes raw bytes directly to the PTY stdin (snapping scrollback back to live output).
    pub fn write_bytes(&mut self, bytes: &[u8]) {
        self.ensure_spawned();
        if !self.is_alive() {
            // Restart exited shell on Enter
            if bytes == b"\r" || bytes == b"\n" {
                self.restart();
            }
            return;
        }
        if self.scrollback_offset > 0 {
            self.set_scrollback(0);
        }
        if let Ok(mut guard) = self.writer.lock()
            && let Some(ref mut w) = *guard
        {
            let _ = w.write_all(bytes);
            let _ = w.flush();
        }
    }

    /// Pastes text into the PTY, using bracketed paste when the active app requested it.
    pub fn paste_text(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        self.ensure_spawned();
        let bracketed = self
            .parser
            .lock()
            .is_ok_and(|p| p.screen().bracketed_paste());
        if bracketed {
            self.write_bytes(b"\x1b[200~");
            self.write_bytes(text.as_bytes());
            self.write_bytes(b"\x1b[201~");
        } else {
            // Convert LF to CR so shells treat pasted newlines properly
            let normalized = text.replace("\r\n", "\r").replace('\n', "\r");
            self.write_bytes(normalized.as_bytes());
        }
    }

    /// Sends an arrow key respecting VT100 application-cursor mode (`vim`, `less`, `htop`).
    pub fn send_arrow(&mut self, dir: ArrowDir) {
        let app_cursor = self
            .parser
            .lock()
            .is_ok_and(|p| p.screen().application_cursor());
        let seq: &[u8] = match (dir, app_cursor) {
            (ArrowDir::Up, false) => b"\x1b[A",
            (ArrowDir::Down, false) => b"\x1b[B",
            (ArrowDir::Right, false) => b"\x1b[C",
            (ArrowDir::Left, false) => b"\x1b[D",
            (ArrowDir::Up, true) => b"\x1bOA",
            (ArrowDir::Down, true) => b"\x1bOB",
            (ArrowDir::Right, true) => b"\x1bOC",
            (ArrowDir::Left, true) => b"\x1bOD",
        };
        self.write_bytes(seq);
    }

    /// Dynamically resizes both the `vt100::Parser` grid and OS PTY (`SIGWINCH` / ConPTY).
    #[cfg(test)]
    pub fn resize(&mut self, rows: u16, cols: u16) {
        (self.resize_callback())(rows, cols);
    }

    /// Scrolls through `vt100` scrollback buffer with fractional wheel accumulation.
    pub fn scroll_wheel(&mut self, delta_lines: f32) {
        self.scroll_accum += delta_lines;
        let steps = self.scroll_accum.trunc() as isize;
        if steps == 0 {
            return;
        }
        self.scroll_accum -= steps as f32;
        // Positive scroll wheel delta (scroll up) increases scrollback offset
        let next = if steps > 0 {
            self.scrollback_offset.saturating_add(steps as usize)
        } else {
            self.scrollback_offset
                .saturating_sub(steps.unsigned_abs())
        };
        self.set_scrollback(next);
    }

    pub fn set_scrollback(&mut self, offset: usize) {
        if let Ok(mut p) = self.parser.lock() {
            p.screen_mut().set_scrollback(offset.min(SCROLLBACK_LINES));
            self.scrollback_offset = p.screen().scrollback();
        }
    }

    /// Clears the terminal display via standard `Ctrl+L` form-feed to the running shell.
    pub fn clear_screen(&mut self) {
        self.set_scrollback(0);
        self.write_bytes(b"\x0c");
    }

    /// Restarts the shell process inside a fresh PTY in `self.cwd`.
    pub fn restart(&mut self) {
        self.kill_child();
        let (rows, cols) = self
            .dims
            .lock()
            .map(|d| *d)
            .unwrap_or((INITIAL_ROWS, INITIAL_COLS));
        if let Ok(mut p) = self.parser.lock() {
            *p = vt100::Parser::new(nz(rows), nz(cols), SCROLLBACK_LINES);
        }
        self.scrollback_offset = 0;
        self.spawned = false;
        self.ensure_spawned();
    }

    /// Returns the visible screen plain text (useful for clipboard export & tests).
    pub fn screen_contents(&self) -> String {
        self.parser
            .lock()
            .map(|p| p.screen().contents())
            .unwrap_or_default()
    }

    /// Feeds raw VT100 bytes directly into the parser (for deterministic unit tests).
    #[cfg(test)]
    pub fn feed_test_bytes(&mut self, bytes: &[u8]) {
        if let Ok(mut p) = self.parser.lock() {
            p.process(bytes);
        }
    }

    /// Captures a lightweight immutable snapshot of the terminal cell grid for GPU painting.
    pub fn snapshot_for_paint(&self, theme: DreamTheme, focused: bool) -> TerminalPaintSnapshot {
        let Ok(parser) = self.parser.lock() else {
            return TerminalPaintSnapshot::default();
        };
        let screen = parser.screen();
        let (rows_nz, cols_nz) = screen.size();
        let rows = rows_nz.get();
        let cols = cols_nz.get();
        let (cur_row, cur_col) = screen.cursor_position();
        let cursor_visible = !screen.hide_cursor() && screen.scrollback() == 0;
        let default_fg = theme.editor_foreground;
        let default_bg = theme.editor_background;
        let is_light = theme.kind == ThemeKind::LightModern;

        let mut grid_rows = Vec::with_capacity(usize::from(rows));
        for r in 0..rows {
            let mut text = String::with_capacity(usize::from(cols));
            let mut runs: Vec<StyledCellRun> = Vec::new();
            let mut bg_rects: Vec<BgRectRun> = Vec::new();

            for c_idx in 0..cols {
                let Some(cell) = screen.cell(r, c_idx) else {
                    text.push(' ');
                    continue;
                };
                if cell.is_wide_continuation() {
                    continue;
                }
                let mut fg = vt_color_to_rgba(cell.fgcolor(), default_fg, is_light);
                let mut bg = vt_color_to_rgba(cell.bgcolor(), default_bg, is_light);
                if cell.inverse() {
                    std::mem::swap(&mut fg, &mut bg);
                }
                let bold = cell.bold();
                let italic = cell.italic();
                let underline = cell.underline();

                if bg != default_bg {
                    let span_cols = if cell.is_wide() { 2 } else { 1 };
                    if let Some(last_bg) = bg_rects.last_mut()
                        && last_bg.color == bg
                        && last_bg.start_col + last_bg.col_count == usize::from(c_idx)
                    {
                        last_bg.col_count += span_cols;
                    } else {
                        bg_rects.push(BgRectRun {
                            start_col: usize::from(c_idx),
                            col_count: span_cols,
                            color: bg,
                        });
                    }
                }

                let ch_str = cell.contents();
                let appended = if ch_str.is_empty() { " " } else { ch_str };
                let byte_len = appended.len();
                text.push_str(appended);

                if let Some(last) = runs.last_mut()
                    && last.fg == fg
                    && last.bold == bold
                    && last.italic == italic
                    && last.underline == underline
                {
                    last.len += byte_len;
                } else {
                    runs.push(StyledCellRun {
                        len: byte_len,
                        fg,
                        bold,
                        italic,
                        underline,
                    });
                }
            }

            grid_rows.push(TerminalPaintRow {
                text,
                runs,
                bg_rects,
            });
        }

        TerminalPaintSnapshot {
            rows: grid_rows,
            cursor_row: usize::from(cur_row),
            cursor_col: usize::from(cur_col),
            cursor_visible,
            focused,
            scrollback: screen.scrollback(),
            theme,
        }
    }

    fn kill_child(&mut self) {
        if let Ok(mut w) = self.writer.lock() {
            *w = None;
        }
        if let Ok(mut m) = self.master.lock() {
            *m = None;
        }
        if let Some(ref mut child) = self.child {
            let _ = child.kill();
        }
        self.child = None;
        self.alive.store(false, Ordering::SeqCst);
    }
}

impl Drop for TerminalSession {
    fn drop(&mut self) {
        self.kill_child();
    }
}

/// One VS Code-style terminal group containing 1..4 side-by-side split PTY panes.
pub struct TerminalGroup {
    pub panes: Vec<TerminalSession>,
    pub active_pane: usize,
}

impl TerminalGroup {
    pub fn active(&self) -> &TerminalSession {
        &self.panes[self.active_pane.min(self.panes.len() - 1)]
    }

    pub fn active_mut(&mut self) -> &mut TerminalSession {
        let idx = self.active_pane.min(self.panes.len() - 1);
        &mut self.panes[idx]
    }
}

/// Manages multiple cross-OS PTY terminal groups & side-by-side split panes inside Dream's panel.
pub struct TerminalManager {
    pub groups: Vec<TerminalGroup>,
    pub active_group: usize,
    next_id: u64,
    default_cwd: PathBuf,
    redraw: Arc<RedrawCoalescer>,
}

impl TerminalManager {
    pub fn new(workspace_root: PathBuf, redraw: Arc<RedrawCoalescer>) -> Self {
        let first = TerminalSession::new_lazy(1, workspace_root.clone(), Arc::clone(&redraw));
        Self {
            groups: vec![TerminalGroup {
                panes: vec![first],
                active_pane: 0,
            }],
            active_group: 0,
            next_id: 2,
            default_cwd: workspace_root,
            redraw,
        }
    }

    pub fn active_group(&self) -> &TerminalGroup {
        &self.groups[self.active_group.min(self.groups.len() - 1)]
    }

    pub fn active_group_mut(&mut self) -> &mut TerminalGroup {
        let idx = self.active_group.min(self.groups.len() - 1);
        &mut self.groups[idx]
    }

    pub fn active(&self) -> &TerminalSession {
        self.active_group().active()
    }

    pub fn active_mut(&mut self) -> &mut TerminalSession {
        self.active_group_mut().active_mut()
    }

    pub fn ensure_active_spawned(&mut self) {
        self.active_mut().ensure_spawned();
    }

    /// Creates a new independent terminal group (shown as a new entry in the terminal list).
    pub fn new_session(&mut self) {
        let id = self.next_id;
        self.next_id += 1;
        let mut session =
            TerminalSession::new_lazy(id, self.default_cwd.clone(), Arc::clone(&self.redraw));
        session.ensure_spawned();
        self.groups.push(TerminalGroup {
            panes: vec![session],
            active_pane: 0,
        });
        self.active_group = self.groups.len() - 1;
    }

    /// Splits the active terminal group side-by-side with a new live PTY pane (up to 4 panes).
    pub fn split_active_group(&mut self) {
        if self.active_group().panes.len() >= 4 {
            return;
        }
        let id = self.next_id;
        self.next_id += 1;
        let cwd = self.active().cwd.clone();
        let redraw = Arc::clone(&self.redraw);
        let mut session = TerminalSession::new_lazy(id, cwd, redraw);
        session.ensure_spawned();
        let group = self.active_group_mut();
        let insert_at = (group.active_pane + 1).min(group.panes.len());
        group.panes.insert(insert_at, session);
        group.active_pane = insert_at;
    }

    /// Focuses a specific `(group_idx, pane_idx)` terminal pane.
    pub fn select_pane(&mut self, group_idx: usize, pane_idx: usize) {
        if group_idx < self.groups.len() {
            self.active_group = group_idx;
            let group = &mut self.groups[group_idx];
            group.active_pane = pane_idx.min(group.panes.len().saturating_sub(1));
            group.active_mut().ensure_spawned();
        }
    }

    /// Closes a specific `(group_idx, pane_idx)` pane. Returns `true` if it was the very last
    /// pane across all groups (replacing it with a fresh lazy shell so caller may hide the panel).
    pub fn close_pane(&mut self, group_idx: usize, pane_idx: usize) -> bool {
        if group_idx >= self.groups.len() {
            return false;
        }
        if self.groups[group_idx].panes.len() > 1 {
            let group = &mut self.groups[group_idx];
            if pane_idx < group.panes.len() {
                group.panes.remove(pane_idx);
                group.active_pane = group.active_pane.min(group.panes.len() - 1);
            }
            return false;
        }
        if self.groups.len() <= 1 {
            let id = self.next_id;
            self.next_id += 1;
            self.groups[0] = TerminalGroup {
                panes: vec![TerminalSession::new_lazy(
                    id,
                    self.default_cwd.clone(),
                    Arc::clone(&self.redraw),
                )],
                active_pane: 0,
            };
            self.active_group = 0;
            return true;
        }
        self.groups.remove(group_idx);
        self.active_group = self.active_group.min(self.groups.len() - 1);
        false
    }

    /// Closes the currently focused terminal pane (or group if single-pane).
    pub fn close_active(&mut self) -> bool {
        let g = self.active_group;
        let p = self.active_group().active_pane;
        self.close_pane(g, p)
    }

    /// Total number of terminal panes across all groups.
    pub fn total_panes(&self) -> usize {
        self.groups.iter().map(|g| g.panes.len()).sum()
    }

    pub fn set_default_cwd(&mut self, new_root: PathBuf) {
        self.default_cwd = new_root.clone();
        if self.groups.len() == 1
            && self.groups[0].panes.len() == 1
            && !self.groups[0].panes[0].is_spawned()
        {
            self.groups[0].panes[0].cwd = new_root;
        }
    }

    pub fn drain_events(&mut self) -> bool {
        let mut changed = false;
        for g in &mut self.groups {
            for s in &mut g.panes {
                if s.drain_dirty() {
                    changed = true;
                }
            }
        }
        changed
    }

    pub fn any_alive(&self) -> bool {
        self.groups
            .iter()
            .any(|g| g.panes.iter().any(TerminalSession::is_alive))
    }
}

// ---- GPU-Painted Terminal Canvas Element ----

#[derive(Clone)]
pub(crate) struct StyledCellRun {
    pub(crate) len: usize,
    pub(crate) fg: RgbaColor,
    pub(crate) bold: bool,
    pub(crate) italic: bool,
    pub(crate) underline: bool,
}

#[derive(Clone)]
struct BgRectRun {
    start_col: usize,
    col_count: usize,
    color: RgbaColor,
}

#[derive(Clone)]
pub(crate) struct TerminalPaintRow {
    pub(crate) text: String,
    pub(crate) runs: Vec<StyledCellRun>,
    bg_rects: Vec<BgRectRun>,
}

/// Immutable snapshot of the active PTY screen ready for GPUI painting.
#[derive(Clone)]
pub struct TerminalPaintSnapshot {
    pub(crate) rows: Vec<TerminalPaintRow>,
    cursor_row: usize,
    cursor_col: usize,
    cursor_visible: bool,
    focused: bool,
    scrollback: usize,
    theme: DreamTheme,
}

impl Default for TerminalPaintSnapshot {
    fn default() -> Self {
        Self {
            rows: Vec::new(),
            cursor_row: 0,
            cursor_col: 0,
            cursor_visible: false,
            focused: false,
            scrollback: 0,
            theme: DreamTheme::dark_modern(),
        }
    }
}

/// Callback fired when the painted terminal canvas bounds imply a new `(rows, cols)` PTY grid size.
type ResizeCallback = Box<dyn Fn(u16, u16) + 'static>;

/// Custom GPUI `Element` painting the `vt100` cell grid directly on the GPU at 120 Hz.
pub struct TerminalCanvasElement {
    snapshot: TerminalPaintSnapshot,
    font_size_px: f32,
    on_resize: Option<ResizeCallback>,
}

impl TerminalCanvasElement {
    pub fn new(
        snapshot: TerminalPaintSnapshot,
        font_size_px: f32,
        on_resize: impl Fn(u16, u16) + 'static,
    ) -> Self {
        Self {
            snapshot,
            font_size_px,
            on_resize: Some(Box::new(on_resize)),
        }
    }
}

pub struct TerminalPrepaintState {
    hitbox: Hitbox,
    cell_width: f32,
    line_height: f32,
    shaped_rows: Vec<ShapedLine>,
}

fn terminal_mono_font(weight: FontWeight, italic: bool) -> Font {
    let family = if cfg!(target_os = "macos") {
        "Menlo"
    } else if cfg!(windows) {
        "Consolas"
    } else {
        "DejaVu Sans Mono"
    };
    Font {
        family: family.into(),
        features: Default::default(),
        fallbacks: Some(gpui::FontFallbacks::from_fonts(vec![
            "JetBrains Mono".to_owned(),
            "Liberation Mono".to_owned(),
            "Ubuntu Mono".to_owned(),
            "monospace".to_owned(),
        ])),
        weight,
        style: if italic {
            FontStyle::Italic
        } else {
            FontStyle::Normal
        },
    }
}

impl Element for TerminalCanvasElement {
    type RequestLayoutState = ();
    type PrepaintState = TerminalPrepaintState;

    fn id(&self) -> Option<ElementId> {
        Some(ElementId::Name("dream-terminal-canvas".into()))
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let mut style = Style::default();
        style.size.width = gpui::relative(1.0).into();
        style.size.height = gpui::relative(1.0).into();
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        _cx: &mut App,
    ) -> Self::PrepaintState {
        let hitbox = window.insert_hitbox(bounds, gpui::HitboxBehavior::Normal);
        let font_size = px(self.font_size_px);
        let base_font = terminal_mono_font(FontWeight::NORMAL, false);
        let sample = window.text_system().shape_line(
            "M".into(),
            font_size,
            &[TextRun {
                len: 1,
                font: base_font,
                color: hsla_color(self.snapshot.theme.editor_foreground),
                background_color: None,
                underline: None,
                strikethrough: None,
            }],
            None,
        );
        let cell_width = f32::from(sample.width).max(self.font_size_px * 0.58);
        let line_height = (self.font_size_px * 1.38).round().max(14.0);

        let inner_w = (f32::from(bounds.size.width) - TERM_PAD_X * 2.0).max(cell_width * 20.0);
        let inner_h = (f32::from(bounds.size.height) - TERM_PAD_Y * 2.0).max(line_height * 4.0);
        let target_cols = (inner_w / cell_width).floor() as u16;
        let target_rows = (inner_h / line_height).floor() as u16;
        if let Some(ref cb) = self.on_resize {
            cb(target_rows, target_cols);
        }

        let mut shaped_rows = Vec::with_capacity(self.snapshot.rows.len());
        for row in &self.snapshot.rows {
            let runs: Vec<TextRun> = row
                .runs
                .iter()
                .map(|r| TextRun {
                    len: r.len,
                    font: terminal_mono_font(
                        if r.bold {
                            FontWeight::BOLD
                        } else {
                            FontWeight::NORMAL
                        },
                        r.italic,
                    ),
                    color: hsla_color(r.fg),
                    background_color: None,
                    underline: r.underline.then(|| UnderlineStyle {
                        thickness: px(1.0),
                        color: Some(hsla_color(r.fg)),
                        wavy: false,
                    }),
                    strikethrough: None,
                })
                .collect();
            let shaped = window.text_system().shape_line(
                row.text.clone().into(),
                font_size,
                &runs,
                None,
            );
            shaped_rows.push(shaped);
        }

        TerminalPrepaintState {
            hitbox,
            cell_width,
            line_height,
            shaped_rows,
        }
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let _ = &prepaint.hitbox;
        let t = self.snapshot.theme;
        let origin_x = f32::from(bounds.origin.x) + TERM_PAD_X;
        let origin_y = f32::from(bounds.origin.y) + TERM_PAD_Y;

        window.paint_quad(fill(bounds, c(t.editor_background)));

        // 1. Paint per-cell background runs (vim statuslines, htop bars, inverse highlights)
        for (row_idx, row) in self.snapshot.rows.iter().enumerate() {
            let y = origin_y + (row_idx as f32) * prepaint.line_height;
            if y > f32::from(bounds.bottom()) {
                break;
            }
            for rect in &row.bg_rects {
                let x = origin_x + (rect.start_col as f32) * prepaint.cell_width;
                let w = (rect.col_count as f32) * prepaint.cell_width;
                window.paint_quad(fill(
                    Bounds::new(point(px(x), px(y)), size(px(w), px(prepaint.line_height))),
                    c(rect.color),
                ));
            }
        }

        // 2. Paint GPU-shaped monospace rows
        for (row_idx, shaped) in prepaint.shaped_rows.iter().enumerate() {
            let y = origin_y + (row_idx as f32) * prepaint.line_height;
            if y > f32::from(bounds.bottom()) {
                break;
            }
            let _ = shaped.paint(
                point(px(origin_x), px(y)),
                px(prepaint.line_height),
                gpui::TextAlign::Left,
                None,
                window,
                cx,
            );
        }

        // 3. Paint crisp block cursor (solid when focused, subtle outline when unfocused)
        if self.snapshot.cursor_visible && self.snapshot.cursor_row < self.snapshot.rows.len() {
            let cx_px = origin_x + (self.snapshot.cursor_col as f32) * prepaint.cell_width;
            let cy_px = origin_y + (self.snapshot.cursor_row as f32) * prepaint.line_height;
            let cursor_bounds = Bounds::new(
                point(px(cx_px), px(cy_px)),
                size(px(prepaint.cell_width.max(7.0)), px(prepaint.line_height)),
            );
            if self.snapshot.focused {
                let mut cur_color = c(t.focus_border);
                cur_color.a = 0.65;
                window.paint_quad(fill(cursor_bounds, cur_color));
            } else {
                let mut border_color = c(t.description_foreground);
                border_color.a = 0.55;
                window.paint_quad(gpui::outline(cursor_bounds, border_color, gpui::BorderStyle::Solid));
            }
        }

        let _ = self.snapshot.scrollback;
    }
}

fn preferred_shell_path() -> String {
    if cfg!(windows) {
        std::env::var("COMSPEC").unwrap_or_else(|_| "powershell.exe".to_owned())
    } else {
        default_shell()
    }
}

fn vt_color_to_rgba(color: vt100::Color, default: RgbaColor, is_light: bool) -> RgbaColor {
    match color {
        vt100::Color::Default => default,
        vt100::Color::Rgb(r, g, b) => {
            RgbaColor(((u32::from(r) << 24) | (u32::from(g) << 16) | (u32::from(b) << 8)) | 0xFF)
        }
        vt100::Color::Idx(idx) => RgbaColor((ansi_256_to_rgb(idx, is_light) << 8) | 0xFF),
    }
}

fn ansi_256_to_rgb(n: u8, is_light: bool) -> u32 {
    if is_light {
        match n {
            0 => 0x09090B,
            1 => 0xCD3131,
            2 => 0x008055,
            3 => 0x946800,
            4 => 0x0451A5,
            5 => 0xBC05BC,
            6 => 0x0598BC,
            7 => 0x555555,
            8 => 0x666666,
            9 => 0xCD3131,
            10 => 0x14CE14,
            11 => 0xB5BA00,
            12 => 0x0451A5,
            13 => 0xBC05BC,
            14 => 0x0598BC,
            15 => 0x1F1F1F,
            _ => ansi_256_cube_or_gray(n),
        }
    } else {
        match n {
            0 => 0x18181B,
            1 => 0xF14C4C,
            2 => 0x23D18B,
            3 => 0xE3B341,
            4 => 0x3B8EEA,
            5 => 0xD670D6,
            6 => 0x29B8DB,
            7 => 0xE5E5E5,
            8 => 0x71717A,
            9 => 0xFF6B6B,
            10 => 0x3FB950,
            11 => 0xF5F543,
            12 => 0x58A6FF,
            13 => 0xBC8CFF,
            14 => 0x56D4DD,
            15 => 0xFFFFFF,
            _ => ansi_256_cube_or_gray(n),
        }
    }
}

fn ansi_256_cube_or_gray(n: u8) -> u32 {
    match n {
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
        _ => 0xE5E5E5,
    }
}

/// Scans an incoming PTY byte chunk (concatenated with up to 6 trailing bytes from the
/// previous read) for standard VT100 terminal capability / cursor-position queries that
/// Windows ConPTY (`conhost.exe`) and interactive shells block on if left unanswered:
/// - `ESC [ 6 n` (DSR Cursor Position Report) -> `ESC [ <row+1> ; <col+1> R`
/// - `ESC [ 5 n` (DSR Operating Status)       -> `ESC [ 0 n`
/// - `ESC [ c` / `ESC [ 0 c` (DA1)            -> `ESC [ ? 1 ; 2 c`
fn collect_vt_query_replies(
    chunk: &[u8],
    tail: &mut Vec<u8>,
    cursor_pos: (u16, u16),
) -> Vec<u8> {
    let prev_len = tail.len();
    let mut combined = Vec::with_capacity(prev_len + chunk.len());
    combined.extend_from_slice(tail);
    combined.extend_from_slice(chunk);

    let mut replies = Vec::new();
    let mut i = 0usize;
    while i < combined.len() {
        if combined[i] == 0x1B && i + 1 < combined.len() && combined[i + 1] == b'[' {
            let rest = &combined[i + 2..];
            if rest.starts_with(b"6n") {
                if i + 4 > prev_len {
                    let (r, c_col) = cursor_pos;
                    replies.extend_from_slice(format!("\x1b[{};{}R", r + 1, c_col + 1).as_bytes());
                }
                i += 4;
                continue;
            }
            if rest.starts_with(b"5n") {
                if i + 4 > prev_len {
                    replies.extend_from_slice(b"\x1b[0n");
                }
                i += 4;
                continue;
            }
            if rest.starts_with(b"0c") {
                if i + 4 > prev_len {
                    replies.extend_from_slice(b"\x1b[?1;2c");
                }
                i += 4;
                continue;
            }
            if rest.starts_with(b"c") {
                if i + 3 > prev_len {
                    replies.extend_from_slice(b"\x1b[?1;2c");
                }
                i += 3;
                continue;
            }
        }
        i += 1;
    }

    tail.clear();
    let keep = combined.len().min(6);
    tail.extend_from_slice(&combined[combined.len() - keep..]);
    replies
}

#[cfg(test)]
mod tests {
    use super::collect_vt_query_replies;

    #[test]
    fn test_vt_query_replies_handle_conpty_cpr_and_split_chunks() {
        let mut tail = Vec::new();
        // Split `\x1b[6n` across two chunks + `\x1b[5n` + `\x1b[c`
        let r1 = collect_vt_query_replies(b"hello\x1b[6", &mut tail, (2, 5));
        assert!(r1.is_empty());
        let r2 = collect_vt_query_replies(b"n world\x1b[5n\x1b[0c", &mut tail, (2, 5));
        assert_eq!(r2, b"\x1b[3;6R\x1b[0n\x1b[?1;2c");
        // Subsequent plain text does not re-trigger prior queries in tail
        let r3 = collect_vt_query_replies(b"ok", &mut tail, (2, 5));
        assert!(r3.is_empty());
    }
}
