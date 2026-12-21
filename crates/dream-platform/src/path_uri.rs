use std::borrow::Cow;
use std::fmt;
use std::path::{Path, PathBuf};

/// Errors converting between native filesystem paths and `file://` URIs.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum PathError {
    /// Path cannot be represented as a `file://` URL (e.g. relative path).
    NotAbsolute(PathBuf),
    /// URL is not a valid local `file://` path.
    InvalidFileUrl(String),
}

impl fmt::Display for PathError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotAbsolute(p) => write!(f, "path is not absolute: {}", p.display()),
            Self::InvalidFileUrl(u) => write!(f, "invalid file URL: {u}"),
        }
    }
}

impl std::error::Error for PathError {}

/// Strips Windows verbatim prefixes (`\\?\` and `\\?\UNC\`) so paths stay
/// compatible with LSP `file:///` URIs and external tools.
#[must_use]
pub fn strip_windows_verbatim_prefix(path: &Path) -> Cow<'_, Path> {
    let Some(s) = path.to_str() else {
        return Cow::Borrowed(path);
    };
    if s.len() >= 8 && s[..8].eq_ignore_ascii_case(r"\\?\UNC\") {
        let rest = &s[8..];
        if !rest.is_empty() {
            return Cow::Owned(PathBuf::from(format!(r"\\{rest}")));
        }
    } else if let Some(rest) = s.strip_prefix(r"\\?\") {
        // Only strip when followed by a drive letter (e.g. C:\...) to avoid turning
        // \\?\Volume{guid}\ or bare \\?\ into invalid/relative paths.
        let bytes = rest.as_bytes();
        if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
            return Cow::Owned(PathBuf::from(rest));
        }
    }
    Cow::Borrowed(path)
}

/// Normalized workspace path with Windows verbatim prefixes stripped.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct WorkspacePath(PathBuf);

impl WorkspacePath {
    /// Creates a `WorkspacePath`, stripping any Windows verbatim prefix.
    #[must_use]
    pub fn from_path(path: &Path) -> Self {
        Self(strip_windows_verbatim_prefix(path).into_owned())
    }

    /// Returns the underlying path slice.
    #[must_use]
    pub fn as_path(&self) -> &Path {
        &self.0
    }

    /// Consumes this wrapper and returns the inner `PathBuf`.
    #[must_use]
    pub fn into_path_buf(self) -> PathBuf {
        self.0
    }

    /// Converts an absolute `WorkspacePath` into a `file://` URL.
    pub fn to_file_url(&self) -> Result<url::Url, PathError> {
        #[cfg(not(target_arch = "wasm32"))]
        {
            url::Url::from_file_path(&self.0).map_err(|()| PathError::NotAbsolute(self.0.clone()))
        }
        #[cfg(target_arch = "wasm32")]
        {
            let s = self
                .0
                .to_str()
                .ok_or_else(|| PathError::NotAbsolute(self.0.clone()))?;
            if !s.starts_with('/') {
                return Err(PathError::NotAbsolute(self.0.clone()));
            }
            let encoded = percent_encode_path(s);
            url::Url::parse(&format!("file://{encoded}"))
                .map_err(|_| PathError::InvalidFileUrl(s.to_owned()))
        }
    }

    /// Parses a `file://` URL back into a normalized `WorkspacePath`.
    pub fn from_file_url(url: &url::Url) -> Result<Self, PathError> {
        #[cfg(not(target_arch = "wasm32"))]
        {
            let path = url
                .to_file_path()
                .map_err(|()| PathError::InvalidFileUrl(url.as_str().to_owned()))?;
            Ok(Self::from_path(&path))
        }
        #[cfg(target_arch = "wasm32")]
        {
            if url.scheme() != "file" {
                return Err(PathError::InvalidFileUrl(url.as_str().to_owned()));
            }
            let decoded = percent_decode_path(url.path())
                .ok_or_else(|| PathError::InvalidFileUrl(url.as_str().to_owned()))?;
            Ok(Self(PathBuf::from(decoded)))
        }
    }
}

/// Percent-encodes a POSIX path for `file://` URLs (preserves `/` separators and unreserved chars).
#[allow(dead_code)]
pub(crate) fn percent_encode_path(path: &str) -> String {
    let mut out = String::with_capacity(path.len());
    for b in path.bytes() {
        let safe = b.is_ascii_alphanumeric() || matches!(b, b'/' | b'-' | b'_' | b'.' | b'~');
        if safe {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// Decodes percent-encoded bytes from a `file://` URL path back into a UTF-8 path string.
#[allow(dead_code)]
pub(crate) fn percent_decode_path(encoded: &str) -> Option<String> {
    let bytes = encoded.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hi = (bytes[i + 1] as char).to_digit(16)?;
            let lo = (bytes[i + 2] as char).to_digit(16)?;
            out.push(((hi << 4) | lo) as u8);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}
