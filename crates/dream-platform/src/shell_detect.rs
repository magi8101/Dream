/// Detects the default interactive shell for the current operating system,
/// verifying on Unix that `$SHELL` actually exists on disk before returning it.
#[must_use]
pub fn default_shell() -> String {
    #[cfg(unix)]
    {
        use std::path::Path;
        if let Some(shell) = std::env::var("SHELL")
            .ok()
            .filter(|s| !s.trim().is_empty())
            && Path::new(&shell).is_file()
        {
            return shell;
        }
        #[cfg(target_os = "macos")]
        let candidates = ["/bin/zsh", "/bin/bash", "/bin/sh"];
        #[cfg(not(target_os = "macos"))]
        let candidates = ["/bin/bash", "/bin/zsh", "/bin/sh"];
        for c in candidates {
            if Path::new(c).is_file() {
                return c.to_owned();
            }
        }
        "/bin/sh".to_owned()
    }

    #[cfg(windows)]
    {
        std::env::var("COMSPEC")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "powershell.exe".to_owned())
    }
}
