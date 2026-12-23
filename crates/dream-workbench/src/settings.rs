//! Zero-dependency strict-subset TOML settings (`settings.toml`) for Dream.
//!
//! Supports `[editor]`, `[ui]`, and `[lsp]` sections with `#` comments, strings,
//! booleans, integers, and floats. Unknown keys and malformed values are reported
//! as non-fatal warnings rather than failing to load user settings.

use dream_sdk::platform::{DreamDirs, atomic_write_bytes};
use std::path::{Path, PathBuf};

/// Persistent user preferences loaded from `<config_dir>/settings.toml`.
#[derive(Debug, Clone, PartialEq)]
pub struct DreamSettings {
    // [editor]
    pub font_size: f32,
    pub tab_size: usize,
    pub insert_spaces: bool,
    pub word_wrap: bool,
    pub auto_close_pairs: bool,
    pub auto_save: bool,

    // [ui]
    pub theme: String,
    pub show_overview_ruler: bool,

    // [lsp]
    pub lsp_enabled: bool,
    pub lsp_rust_server: String,
    pub lsp_python_server: String,
    pub lsp_ts_server: String,
}

impl Default for DreamSettings {
    fn default() -> Self {
        Self {
            font_size: 14.0,
            tab_size: 4,
            insert_spaces: true,
            word_wrap: false,
            auto_close_pairs: true,
            auto_save: false,
            theme: "dark".to_owned(),
            show_overview_ruler: true,
            lsp_enabled: true,
            lsp_rust_server: "rust-analyzer".to_owned(),
            lsp_python_server: "pyright-langserver --stdio".to_owned(),
            lsp_ts_server: "typescript-language-server --stdio".to_owned(),
        }
    }
}

/// Result of parsing or loading `settings.toml`, including any non-fatal warnings.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SettingsLoadReport {
    pub settings: DreamSettings,
    pub unknown_keys: Vec<String>,
    pub parse_warnings: Vec<String>,
}

impl DreamSettings {
    /// Returns the default OS-appropriate `settings.toml` path via [`DreamDirs`].
    #[must_use]
    pub fn default_path() -> PathBuf {
        DreamDirs::resolve().config_dir.join("settings.toml")
    }

    /// Loads settings from `path`, falling back to defaults if the file does not exist.
    #[must_use]
    pub fn load_from_path(path: &Path) -> SettingsLoadReport {
        match std::fs::read_to_string(path) {
            Ok(raw) => Self::parse_toml_subset(&raw),
            Err(_) => SettingsLoadReport::default(),
        }
    }

    /// Atomically writes `settings.toml` to `path` (creating parent directories as needed).
    pub fn save_to_path(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("failed to create config dir: {e}"))?;
        }
        let body = self.to_toml_string();
        atomic_write_bytes(path, body.as_bytes())
            .map_err(|e| format!("failed to save settings.toml: {e}"))
    }

    /// Serializes settings into clean, human-editable TOML.
    #[must_use]
    pub fn to_toml_string(&self) -> String {
        format!(
            "# Dream IDE settings (Ctrl+, to edit visually)\n\
\n\
[editor]\n\
font_size = {font_size:.1}\n\
tab_size = {tab_size}\n\
insert_spaces = {insert_spaces}\n\
word_wrap = {word_wrap}\n\
auto_close_pairs = {auto_close_pairs}\n\
auto_save = {auto_save}\n\
\n\
[ui]\n\
theme = \"{theme}\"\n\
show_overview_ruler = {show_overview_ruler}\n\
\n\
[lsp]\n\
enabled = {lsp_enabled}\n\
rust_server = \"{rust}\"\n\
python_server = \"{python}\"\n\
ts_server = \"{ts}\"\n",
            font_size = self.font_size.clamp(10.0, 28.0),
            tab_size = self.tab_size.clamp(1, 16),
            insert_spaces = self.insert_spaces,
            word_wrap = self.word_wrap,
            auto_close_pairs = self.auto_close_pairs,
            auto_save = self.auto_save,
            theme = escape_toml_string(&self.theme),
            show_overview_ruler = self.show_overview_ruler,
            lsp_enabled = self.lsp_enabled,
            rust = escape_toml_string(&self.lsp_rust_server),
            python = escape_toml_string(&self.lsp_python_server),
            ts = escape_toml_string(&self.lsp_ts_server),
        )
    }

    /// Parses a strict subset of TOML (`[section]` + `key = value`), rejecting unknown
    /// keys and invalid values gracefully into non-fatal report lists.
    #[must_use]
    pub fn parse_toml_subset(input: &str) -> SettingsLoadReport {
        let mut report = SettingsLoadReport::default();
        let mut section = String::new();

        for (idx, raw_line) in input.lines().enumerate() {
            let line_no = idx + 1;
            let stripped = strip_inline_comment(raw_line).trim();
            if stripped.is_empty() {
                continue;
            }
            if stripped.starts_with('[') && stripped.ends_with(']') {
                section = stripped[1..stripped.len() - 1].trim().to_ascii_lowercase();
                continue;
            }
            let Some((raw_key, raw_val)) = stripped.split_once('=') else {
                report
                    .parse_warnings
                    .push(format!("line {line_no}: expected `key = value`"));
                continue;
            };
            let key = raw_key.trim().to_ascii_lowercase();
            let val = raw_val.trim();
            let full_key = if section.is_empty() {
                key.clone()
            } else {
                format!("{section}.{key}")
            };

            match full_key.as_str() {
                "editor.font_size" => match val.parse::<f32>() {
                    Ok(v) if v.is_finite() => report.settings.font_size = v.clamp(10.0, 28.0),
                    _ => report
                        .parse_warnings
                        .push(format!("line {line_no}: invalid float for {full_key}")),
                },
                "editor.tab_size" => match val.parse::<usize>() {
                    Ok(v) => report.settings.tab_size = v.clamp(1, 16),
                    _ => report
                        .parse_warnings
                        .push(format!("line {line_no}: invalid integer for {full_key}")),
                },
                "editor.insert_spaces" => match parse_bool(val) {
                    Some(b) => report.settings.insert_spaces = b,
                    None => report
                        .parse_warnings
                        .push(format!("line {line_no}: invalid bool for {full_key}")),
                },
                "editor.word_wrap" => match parse_bool(val) {
                    Some(b) => report.settings.word_wrap = b,
                    None => report
                        .parse_warnings
                        .push(format!("line {line_no}: invalid bool for {full_key}")),
                },
                "editor.auto_close_pairs" => match parse_bool(val) {
                    Some(b) => report.settings.auto_close_pairs = b,
                    None => report
                        .parse_warnings
                        .push(format!("line {line_no}: invalid bool for {full_key}")),
                },
                "editor.auto_save" => match parse_bool(val) {
                    Some(b) => report.settings.auto_save = b,
                    None => report
                        .parse_warnings
                        .push(format!("line {line_no}: invalid bool for {full_key}")),
                },
                "ui.theme" => match parse_toml_string(val) {
                    Some(s) if matches!(s.as_str(), "dark" | "light") => {
                        report.settings.theme = s;
                    }
                    _ => report
                        .parse_warnings
                        .push(format!("line {line_no}: theme must be \"dark\" or \"light\"")),
                },
                "ui.show_overview_ruler" => match parse_bool(val) {
                    Some(b) => report.settings.show_overview_ruler = b,
                    None => report
                        .parse_warnings
                        .push(format!("line {line_no}: invalid bool for {full_key}")),
                },
                "lsp.enabled" => match parse_bool(val) {
                    Some(b) => report.settings.lsp_enabled = b,
                    None => report
                        .parse_warnings
                        .push(format!("line {line_no}: invalid bool for {full_key}")),
                },
                "lsp.rust_server" => match parse_toml_string(val) {
                    Some(s) => report.settings.lsp_rust_server = s,
                    None => report
                        .parse_warnings
                        .push(format!("line {line_no}: invalid string for {full_key}")),
                },
                "lsp.python_server" => match parse_toml_string(val) {
                    Some(s) => report.settings.lsp_python_server = s,
                    None => report
                        .parse_warnings
                        .push(format!("line {line_no}: invalid string for {full_key}")),
                },
                "lsp.ts_server" => match parse_toml_string(val) {
                    Some(s) => report.settings.lsp_ts_server = s,
                    None => report
                        .parse_warnings
                        .push(format!("line {line_no}: invalid string for {full_key}")),
                },
                _ => {
                    report.unknown_keys.push(full_key);
                }
            }
        }
        report
    }

    /// Returns the configured LSP server command string for a file extension, if any.
    #[must_use]
    pub fn lsp_command_for_extension(&self, ext: &str) -> Option<&str> {
        if !self.lsp_enabled {
            return None;
        }
        let raw = match ext.to_ascii_lowercase().as_str() {
            "rs" => self.lsp_rust_server.trim(),
            "py" | "pyi" => self.lsp_python_server.trim(),
            "ts" | "tsx" | "js" | "jsx" | "mjs" | "cjs" => self.lsp_ts_server.trim(),
            _ => return None,
        };
        (!raw.is_empty()).then_some(raw)
    }
}

fn parse_bool(s: &str) -> Option<bool> {
    match s {
        "true" => Some(true),
        "false" => Some(false),
        _ => None,
    }
}

fn escape_toml_string(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}

fn parse_toml_string(s: &str) -> Option<String> {
    if s.len() < 2 {
        return None;
    }
    if s.starts_with('"') && s.ends_with('"') {
        let inner = &s[1..s.len() - 1];
        let mut out = String::with_capacity(inner.len());
        let mut chars = inner.chars();
        while let Some(ch) = chars.next() {
            if ch == '\\' {
                match chars.next()? {
                    '"' => out.push('"'),
                    '\\' => out.push('\\'),
                    'n' => out.push('\n'),
                    't' => out.push('\t'),
                    other => out.push(other),
                }
            } else {
                out.push(ch);
            }
        }
        Some(out)
    } else if s.starts_with('\'') && s.ends_with('\'') {
        Some(s[1..s.len() - 1].to_owned())
    } else {
        None
    }
}

fn strip_inline_comment(line: &str) -> &str {
    let mut in_double = false;
    let mut in_single = false;
    let mut escaped = false;
    for (i, ch) in line.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        if in_double {
            if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_double = false;
            }
        } else if in_single {
            if ch == '\'' {
                in_single = false;
            }
        } else {
            match ch {
                '"' => in_double = true,
                '\'' => in_single = true,
                '#' => return &line[..i],
                _ => {}
            }
        }
    }
    line
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_toml_roundtrip_and_graceful_unknown_key_handling() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.toml");

        let custom = DreamSettings {
            font_size: 16.0,
            tab_size: 2,
            insert_spaces: false,
            word_wrap: true,
            auto_close_pairs: false,
            auto_save: true,
            theme: "light".to_owned(),
            show_overview_ruler: false,
            lsp_enabled: true,
            lsp_rust_server: "/usr/bin/rust-analyzer".to_owned(),
            lsp_python_server: "pyright-langserver --stdio".to_owned(),
            lsp_ts_server: String::new(),
        };
        custom.save_to_path(&path).unwrap();
        let loaded = DreamSettings::load_from_path(&path);
        assert!(loaded.unknown_keys.is_empty());
        assert!(loaded.parse_warnings.is_empty());
        assert_eq!(loaded.settings, custom);

        // Unknown keys & malformed values are rejected gracefully without losing valid keys
        let noisy = r#"
[editor]
font_size = 18.0 # inline comment
future_setting = true
tab_size = not_a_number

[unknown_section]
foo = "bar"
"#;
        let rep = DreamSettings::parse_toml_subset(noisy);
        assert_eq!(rep.settings.font_size, 18.0);
        assert_eq!(rep.settings.tab_size, 4); // kept default
        assert_eq!(
            rep.unknown_keys,
            vec!["editor.future_setting", "unknown_section.foo"]
        );
        assert_eq!(rep.parse_warnings.len(), 1);
    }
}
