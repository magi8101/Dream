#![forbid(unsafe_code)]

//! Cross-OS platform abstractions for Dream's pure-Rust microkernel.

/// Supported desktop host operating systems.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HostOs {
    Linux,
    MacOs,
    Windows,
    Other,
}

impl HostOs {
    /// Returns the operating system this binary was compiled for.
    #[must_use]
    pub const fn current() -> Self {
        #[cfg(target_os = "linux")]
        {
            Self::Linux
        }
        #[cfg(target_os = "macos")]
        {
            Self::MacOs
        }
        #[cfg(target_os = "windows")]
        {
            Self::Windows
        }
        #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
        {
            Self::Other
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_host_os_detected() {
        assert!(matches!(
            HostOs::current(),
            HostOs::Linux | HostOs::MacOs | HostOs::Windows
        ));
    }
}
