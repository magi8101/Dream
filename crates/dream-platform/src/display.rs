//! Graphical display / compositor probing for safe GUI-vs-TUI launch dispatch.
//!
//! On Linux, verifies that `$WAYLAND_DISPLAY` or `$DISPLAY` points to an actually reachable
//! socket rather than merely being non-empty — preventing GPUI compositor panics inside
//! containers, sandboxes, or stale SSH sessions and letting `--gui` fail fast with a clear
//! diagnostic instead of hanging.

use std::path::PathBuf;

/// Result of probing whether a graphical display server is reachable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DisplayState {
    /// Reachable Wayland compositor socket on disk.
    Wayland(PathBuf),
    /// Reachable X11 display socket (or remote X11 `host:N` display).
    X11(String),
    /// Native desktop display (macOS AppKit / Windows D3D11).
    Native,
    /// No usable graphical display detected (should fall back to `-nw` TUI or error on `--gui`).
    Headless { reason: &'static str },
}

impl DisplayState {
    /// Returns `true` when launching a native GUI window is supported.
    #[must_use]
    pub const fn is_graphical(&self) -> bool {
        !matches!(self, Self::Headless { .. })
    }
}

/// Probes the current environment for a reachable graphical display server.
#[must_use]
pub fn probe_display() -> DisplayState {
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    {
        DisplayState::Native
    }

    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        probe_unix_display(
            std::env::var_os("WAYLAND_DISPLAY").and_then(|v| v.into_string().ok()),
            std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from),
            std::env::var_os("DISPLAY").and_then(|v| v.into_string().ok()),
        )
    }
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
pub(crate) fn probe_unix_display(
    wayland_display: Option<String>,
    xdg_runtime_dir: Option<PathBuf>,
    x11_display: Option<String>,
) -> DisplayState {
    use std::os::unix::fs::FileTypeExt;

    let mut had_stale_wayland = false;
    if let Some(wd) = wayland_display
        && !wd.trim().is_empty()
    {
        let wd_path = PathBuf::from(&wd);
        let socket_path = if wd_path.is_absolute() {
            Some(wd_path)
        } else {
            xdg_runtime_dir.map(|dir| dir.join(&wd))
        };
        if let Some(sock) = socket_path
            && std::fs::metadata(&sock).is_ok_and(|m| m.file_type().is_socket())
        {
            return DisplayState::Wayland(sock);
        }
        had_stale_wayland = true;
    }

    if let Some(disp) = x11_display
        && !disp.trim().is_empty()
    {
        if let Some(rest) = disp.strip_prefix(':') {
            // Local X11 display `:0` or `:0.0` -> verify `/tmp/.X11-unix/X0` socket exists
            let num_str = rest.split('.').next().unwrap_or("");
            if !num_str.is_empty() && num_str.bytes().all(|b| b.is_ascii_digit()) {
                let x_sock = PathBuf::from(format!("/tmp/.X11-unix/X{num_str}"));
                if std::fs::metadata(&x_sock).is_ok_and(|m| m.file_type().is_socket()) {
                    return DisplayState::X11(disp);
                }
            }
        } else if disp.contains(':') {
            // Remote TCP X11 forwarding (e.g. `localhost:10.0`)
            return DisplayState::X11(disp);
        }
        return DisplayState::Headless {
            reason: "DISPLAY socket is not reachable",
        };
    }

    if had_stale_wayland {
        DisplayState::Headless {
            reason: "WAYLAND_DISPLAY socket does not exist",
        }
    } else {
        DisplayState::Headless {
            reason: "neither WAYLAND_DISPLAY nor DISPLAY is set",
        }
    }
}
