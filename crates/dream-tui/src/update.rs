//! Self-updater (`dream-tui --update`) that fetches the newest OS/arch release binary
//! from GitHub Releases over HTTPS/TLS 1.2+, verifies its SHA-256 against `SHA256SUMS.txt`,
//! refuses version downgrades, uses zero auth tokens (resolving the public `releases/latest`
//! redirect), and atomically replaces the running executable via an `O_EXCL` temp file.

use dream_kernel::Sha256;
use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;

/// Persistent user preferences for non-blocking background update checks.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UpdatePrefs {
    /// When `true`, background update checks are completely disabled.
    pub disabled: bool,
    /// Release tag the user chose to ignore (never asks again until a newer tag ships).
    pub ignored_tag: Option<String>,
}

/// Loads `UpdatePrefs` from `path` (returns defaults if missing or unreadable).
pub fn load_update_prefs(path: &Path) -> UpdatePrefs {
    let Ok(text) = fs::read_to_string(path) else {
        return UpdatePrefs::default();
    };
    let mut prefs = UpdatePrefs::default();
    for line in text.lines() {
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        match k.trim() {
            "disabled" => prefs.disabled = v.trim() == "true",
            "ignored_tag" => {
                let tag = v.trim();
                if is_valid_release_tag(tag) {
                    prefs.ignored_tag = Some(tag.to_owned());
                }
            }
            _ => {}
        }
    }
    prefs
}

/// Persists `UpdatePrefs` atomically to `path` via an `O_EXCL` `0600` sibling temp file
/// + `sync_all` + `rename`, refusing to follow any pre-planted symlink at `path`.
pub fn save_update_prefs(path: &Path, prefs: &UpdatePrefs) -> std::io::Result<()> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)?;
    let mut body = format!("disabled={}\n", prefs.disabled);
    if let Some(ref tag) = prefs.ignored_tag
        && is_valid_release_tag(tag)
    {
        body.push_str(&format!("ignored_tag={tag}\n"));
    }

    let pid = std::process::id();
    let (mut tmp_file, tmp_path) = {
        let mut created = None;
        let mut last_err = None;
        for attempt in 0u64..64 {
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos() as u64)
                .unwrap_or(0);
            let candidate = parent.join(format!(".update-prefs.tmp-{pid}-{nanos:x}-{attempt}"));
            let mut opts = fs::OpenOptions::new();
            opts.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                opts.mode(0o600);
            }
            match opts.open(&candidate) {
                Ok(f) => {
                    created = Some((f, candidate));
                    break;
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => last_err = Some(e),
                Err(e) => return Err(e),
            }
        }
        created.ok_or_else(|| {
            last_err.unwrap_or_else(|| std::io::Error::other("could not create prefs temp file"))
        })?
    };

    let write_res = (|| -> std::io::Result<()> {
        tmp_file.write_all(body.as_bytes())?;
        tmp_file.sync_all()?;
        Ok(())
    })();
    drop(tmp_file);
    if let Err(e) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(e);
    }
    if let Err(e) = fs::rename(&tmp_path, path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(e);
    }
    Ok(())
}

/// Returns `true` iff `latest_tag` is strictly newer than `current_tag`, background
/// checks are not disabled, and the user has not ignored `latest_tag`.
pub fn should_notify_update(current_tag: &str, latest_tag: &str, prefs: &UpdatePrefs) -> bool {
    if prefs.disabled || !is_newer_tag(current_tag, latest_tag) {
        return false;
    }
    prefs.ignored_tag.as_deref() != Some(latest_tag)
}

/// Spawns a single non-blocking background update check (5 s timeout, zero tokens)
/// unless disabled by `DREAM_NO_UPDATE_CHECK` or `UpdatePrefs::disabled`.
///
/// Returns a receiver that delivers at most one newer release tag (or closes silently
/// when up-to-date, ignored, disabled, or offline). Never blocks startup or exit.
pub fn spawn_background_update_check(prefs_path: PathBuf) -> Option<mpsc::Receiver<String>> {
    spawn_background_update_check_for_version(prefs_path, env!("CARGO_PKG_VERSION"))
}

/// Same as [`spawn_background_update_check`], comparing against an explicit external
/// `current_version` string (e.g., `"0.5.2"` or `"v0.5.2"` from a repo-root `VERSION` file).
pub fn spawn_background_update_check_for_version(
    prefs_path: PathBuf,
    current_version: &str,
) -> Option<mpsc::Receiver<String>> {
    if let Ok(val) = std::env::var("DREAM_NO_UPDATE_CHECK")
        && !val.is_empty()
        && val != "0"
    {
        return None;
    }
    let prefs = load_update_prefs(&prefs_path);
    if prefs.disabled {
        return None;
    }
    let current_tag = normalize_version_tag(current_version);
    let (tx, rx) = mpsc::channel();
    let _ = std::thread::Builder::new()
        .name("dream-update-check".to_owned())
        .spawn(move || {
            if let Ok(latest) = resolve_latest_release_tag_with_timeout("5")
                && should_notify_update(&current_tag, &latest, &prefs)
            {
                let _ = tx.send(latest);
            }
        });
    Some(rx)
}

fn normalize_version_tag(version: &str) -> String {
    let trimmed = version.trim();
    if trimmed.starts_with('v') {
        trimmed.to_owned()
    } else {
        format!("v{trimmed}")
    }
}

const REPO: &str = "magi8101/Dream";
const MAX_SUMS_BYTES: &str = "1048576"; // 1 MiB cap for SHA256SUMS.txt
const MAX_BINARY_BYTES: &str = "134217728"; // 128 MiB cap for downloaded binary (covers unified GUI+TUI `dream`)

/// Parses a strict `v<major>.<minor>.<patch>` release tag into `(major, minor, patch)`.
pub fn parse_semver_tag(tag: &str) -> Option<(u64, u64, u64)> {
    let rest = tag.strip_prefix('v')?;
    let mut parts = rest.split('.');
    let a = parts.next()?;
    let b = parts.next()?;
    let c = parts.next()?;
    if parts.next().is_some() {
        return None;
    }
    if ![a, b, c]
        .iter()
        .all(|p| !p.is_empty() && p.len() <= 8 && p.bytes().all(|ch| ch.is_ascii_digit()))
    {
        return None;
    }
    Some((a.parse().ok()?, b.parse().ok()?, c.parse().ok()?))
}

/// Returns `true` if `tag` is a strict `v<major>.<minor>.<patch>` release tag.
pub fn is_valid_release_tag(tag: &str) -> bool {
    parse_semver_tag(tag).is_some()
}

/// Returns `true` if `candidate` is strictly newer than `current` (refusing downgrades
/// and equal versions).
pub fn is_newer_tag(current: &str, candidate: &str) -> bool {
    match (parse_semver_tag(current), parse_semver_tag(candidate)) {
        (Some(cur), Some(cand)) => cand > cur,
        _ => false,
    }
}

/// Extracts and validates the release tag from a GitHub `releases/latest` redirect URL
/// (e.g. `https://github.com/magi8101/Dream/releases/tag/v0.3.1`).
pub fn parse_tag_from_redirect_url(url: &str) -> Option<String> {
    let marker = "/releases/tag/";
    let idx = url.find(marker)?;
    let tail = url[idx + marker.len()..].trim();
    let tag = tail.split(['?', '#', '/']).next()?;
    if is_valid_release_tag(tag) {
        Some(tag.to_owned())
    } else {
        None
    }
}

/// Returns the release asset filename matching `(binary_name, os, arch)` for `tag`.
///
/// Only the official `"dream"` (unified Desktop IDE + embedded TUI) and `"dream-tui"`
/// (standalone minimal TUI) release binaries are accepted.
pub fn asset_name_for_binary(
    binary_name: &str,
    tag: &str,
    os: &str,
    arch: &str,
) -> Option<String> {
    if !is_valid_release_tag(tag) || !matches!(binary_name, "dream" | "dream-tui") {
        return None;
    }
    match (os, arch) {
        ("linux", "x86_64") => Some(format!("{binary_name}-{tag}-x86_64-linux")),
        ("macos", "aarch64") => Some(format!("{binary_name}-{tag}-aarch64-macos")),
        ("macos", "x86_64") => Some(format!("{binary_name}-{tag}-x86_64-macos")),
        ("windows", "x86_64") => Some(format!("{binary_name}-{tag}-x86_64-windows.exe")),
        _ => None,
    }
}

/// Returns the standalone `dream-tui` release asset filename matching `(os, arch)` for `tag`.
pub fn asset_name_for_target(tag: &str, os: &str, arch: &str) -> Option<String> {
    asset_name_for_binary("dream-tui", tag, os, arch)
}

/// Parses `SHA256SUMS.txt` (`<64-hex>  <filename>`) and returns the 32-byte digest for `asset`.
pub fn parse_sha256sum_for_asset(sums_txt: &str, asset: &str) -> Option<[u8; 32]> {
    for line in sums_txt.lines() {
        let mut parts = line.split_whitespace();
        let Some(hex) = parts.next() else { continue };
        let Some(name) = parts.next() else { continue };
        let clean_name = name.trim_start_matches('*');
        if clean_name == asset && hex.len() == 64 {
            let mut out = [0u8; 32];
            for (i, slot) in out.iter_mut().enumerate() {
                *slot = u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).ok()?;
            }
            return Some(out);
        }
    }
    None
}

/// Streams `path` in 64 KiB chunks to compute its SHA-256 digest.
pub fn sha256_file(path: &Path) -> std::io::Result<[u8; 32]> {
    let mut f = fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hasher.finalize())
}

/// Verifies `downloaded_tmp` against `expected_sha256`, sets executable permissions on Unix,
/// and atomically replaces `exe_path` (using the `.old` rename dance on Windows).
pub fn replace_executable_verified(
    exe_path: &Path,
    downloaded_tmp: &Path,
    expected_sha256: [u8; 32],
) -> Result<(), String> {
    let actual = sha256_file(downloaded_tmp)
        .map_err(|e| format!("failed to hash downloaded binary: {e}"))?;
    if actual != expected_sha256 {
        let _ = fs::remove_file(downloaded_tmp);
        return Err("SHA-256 checksum mismatch — aborted update".to_owned());
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(downloaded_tmp, fs::Permissions::from_mode(0o755))
            .map_err(|e| format!("failed to chmod downloaded binary: {e}"))?;
        fs::rename(downloaded_tmp, exe_path)
            .map_err(|e| format!("failed to replace {}: {e}", exe_path.display()))?;
    }

    #[cfg(windows)]
    {
        let backup = exe_path.with_extension("exe.old");
        let _ = fs::remove_file(&backup);
        fs::rename(exe_path, &backup)
            .map_err(|e| format!("failed to move running binary aside: {e}"))?;
        if let Err(e) = fs::rename(downloaded_tmp, exe_path) {
            let _ = fs::rename(&backup, exe_path);
            let _ = fs::remove_file(downloaded_tmp);
            return Err(format!("failed to install updated binary: {e}"));
        }
    }

    Ok(())
}

fn resolve_latest_release_tag() -> Result<String, String> {
    resolve_latest_release_tag_with_timeout("30")
}

fn resolve_latest_release_tag_with_timeout(max_secs: &str) -> Result<String, String> {
    let url = format!("https://github.com/{REPO}/releases/latest");
    let out = Command::new("curl")
        .args([
            "--fail",
            "--silent",
            "--show-error",
            "--location",
            "--head",
            "--proto",
            "=https",
            "--proto-redir",
            "=https",
            "--tlsv1.2",
            "--max-time",
            max_secs,
            "--write-out",
            "%{url_effective}",
            "--output",
            if cfg!(windows) { "NUL" } else { "/dev/null" },
            "-H",
            "User-Agent: dream-tui-updater",
            &url,
        ])
        .output()
        .map_err(|e| format!("failed to run curl (is curl installed?): {e}"))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(format!("failed to check latest release: {}", stderr.trim()));
    }
    let effective_url = String::from_utf8_lossy(&out.stdout);
    parse_tag_from_redirect_url(&effective_url).ok_or_else(|| {
        format!(
            "could not determine latest release tag from redirect URL: {}",
            effective_url.trim()
        )
    })
}

fn curl_get_small_text(url: &str, max_bytes: &str) -> Result<String, String> {
    let out = Command::new("curl")
        .args([
            "--fail",
            "--silent",
            "--show-error",
            "--location",
            "--proto",
            "=https",
            "--proto-redir",
            "=https",
            "--tlsv1.2",
            "--max-time",
            "60",
            "--max-filesize",
            max_bytes,
            "-H",
            "User-Agent: dream-tui-updater",
            url,
        ])
        .output()
        .map_err(|e| format!("failed to run curl (is curl installed?): {e}"))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(format!("download failed for {url}: {}", stderr.trim()));
    }
    if out.stdout.len() > 1024 * 1024 {
        return Err("downloaded checksum manifest exceeded 1 MiB limit".to_owned());
    }
    String::from_utf8(out.stdout).map_err(|_| "invalid UTF-8 in downloaded manifest".to_owned())
}

/// Creates a unique `O_EXCL` (`create_new`) temp file in `parent` (never follows a
/// pre-planted symlink) and streams `curl` stdout directly into it.
fn curl_download_exclusive(url: &str, parent: &Path) -> Result<PathBuf, String> {
    let pid = std::process::id();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(0);

    let mut chosen: Option<(PathBuf, fs::File)> = None;
    for attempt in 0..16u32 {
        let candidate = parent.join(format!(".dream-tui-update-{pid}-{nanos}-{attempt}"));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(f) => {
                chosen = Some((candidate, f));
                break;
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(format!("failed to create temp file in {}: {e}", parent.display())),
        }
    }
    let (tmp_path, tmp_file) =
        chosen.ok_or_else(|| "could not allocate unique temp file for update".to_owned())?;

    let status = Command::new("curl")
        .args([
            "--fail",
            "--silent",
            "--show-error",
            "--location",
            "--proto",
            "=https",
            "--proto-redir",
            "=https",
            "--tlsv1.2",
            "--max-time",
            "120",
            "--max-filesize",
            MAX_BINARY_BYTES,
            "-H",
            "User-Agent: dream-tui-updater",
            url,
        ])
        .stdout(Stdio::from(tmp_file))
        .status()
        .map_err(|e| {
            let _ = fs::remove_file(&tmp_path);
            format!("failed to run curl (is curl installed?): {e}")
        })?;

    if !status.success() {
        let _ = fs::remove_file(&tmp_path);
        return Err(format!("download failed for {url} (exit {status})"));
    }
    Ok(tmp_path)
}

/// Executes `<binary_name> --update`: resolves the public GitHub `releases/latest` redirect
/// (zero auth tokens), refuses downgrades relative to `current_version`, verifies
/// `SHA256SUMS.txt`, and atomically replaces the current executable with the matching
/// release asset for `binary_name` (`"dream"` or `"dream-tui"`).
pub fn run_self_update_with_version(
    binary_name: &str,
    current_version: &str,
) -> Result<(), String> {
    let current_tag = normalize_version_tag(current_version);
    eprintln!("Checking for updates (current: {current_tag})...");

    let latest_tag = resolve_latest_release_tag()?;
    if !is_newer_tag(&current_tag, &latest_tag) {
        println!("{binary_name} is already up to date ({current_tag}; latest: {latest_tag}).");
        return Ok(());
    }

    let asset =
        asset_name_for_binary(binary_name, &latest_tag, std::env::consts::OS, std::env::consts::ARCH)
            .ok_or_else(|| {
                format!(
                    "no prebuilt {binary_name} binary for {}/{}; build from source",
                    std::env::consts::OS,
                    std::env::consts::ARCH
                )
            })?;

    let sums_url = format!("https://github.com/{REPO}/releases/download/{latest_tag}/SHA256SUMS.txt");
    let sums_txt = curl_get_small_text(&sums_url, MAX_SUMS_BYTES)?;
    let expected_sha = parse_sha256sum_for_asset(&sums_txt, &asset)
        .ok_or_else(|| format!("SHA256SUMS.txt does not contain checksum for {asset}"))?;

    let exe_path = std::env::current_exe()
        .and_then(fs::canonicalize)
        .map_err(|e| format!("cannot locate current executable: {e}"))?;
    let parent = exe_path
        .parent()
        .ok_or_else(|| "current executable has no parent directory".to_owned())?;

    let bin_url = format!("https://github.com/{REPO}/releases/download/{latest_tag}/{asset}");
    eprintln!("Downloading {asset}...");
    let tmp_path = curl_download_exclusive(&bin_url, parent)?;

    replace_executable_verified(&exe_path, &tmp_path, expected_sha)?;
    println!(
        "Updated {binary_name} {current_tag} -> {latest_tag} ({})",
        exe_path.display()
    );
    // Best-effort refresh of OS desktop integration (launcher icon + "Open with Dream").
    // Never fails or rolls back an already-succeeded binary update.
    if binary_name == "dream" {
        let _ = Command::new(&exe_path)
            .arg("--install-desktop")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    Ok(())
}

/// Executes `<binary_name> --update` comparing against `dream-tui`'s crate version.
pub fn run_self_update_for(binary_name: &str) -> Result<(), String> {
    run_self_update_with_version(binary_name, env!("CARGO_PKG_VERSION"))
}

/// Executes `dream-tui --update`: resolves the public GitHub `releases/latest` redirect
/// (zero auth tokens), refuses downgrades, verifies `SHA256SUMS.txt`, and atomically
/// replaces the current executable.
pub fn run_self_update() -> Result<(), String> {
    run_self_update_for("dream-tui")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_update_tag_semver_downgrade_asset_and_checksum_verification() {
        assert_eq!(
            parse_tag_from_redirect_url("https://github.com/magi8101/Dream/releases/tag/v0.3.1"),
            Some("v0.3.1".to_owned())
        );
        // Reject path-traversal or malformed tags
        assert_eq!(
            parse_tag_from_redirect_url("https://github.com/magi8101/Dream/releases/tag/../evil"),
            None
        );
        assert_eq!(parse_semver_tag("v0.3.1/bad"), None);

        // Strict SemVer comparison refuses downgrades and equal versions
        assert!(is_newer_tag("v0.3.0", "v0.3.1"));
        assert!(is_newer_tag("v0.3.1", "v0.10.0"));
        assert!(!is_newer_tag("v0.3.0", "v0.3.0"));
        assert!(!is_newer_tag("v0.3.0", "v0.2.4"));
        assert!(!is_newer_tag("v1.0.0", "v0.9.9"));

        assert_eq!(
            asset_name_for_target("v0.3.1", "linux", "x86_64").as_deref(),
            Some("dream-tui-v0.3.1-x86_64-linux")
        );
        assert_eq!(
            asset_name_for_target("v0.3.1", "macos", "aarch64").as_deref(),
            Some("dream-tui-v0.3.1-aarch64-macos")
        );
        assert_eq!(
            asset_name_for_target("v0.3.1", "windows", "x86_64").as_deref(),
            Some("dream-tui-v0.3.1-x86_64-windows.exe")
        );
        assert_eq!(
            asset_name_for_binary("dream", "v0.5.1", "linux", "x86_64").as_deref(),
            Some("dream-v0.5.1-x86_64-linux")
        );
        assert_eq!(
            asset_name_for_binary("dream", "v0.5.1", "windows", "x86_64").as_deref(),
            Some("dream-v0.5.1-x86_64-windows.exe")
        );
        assert_eq!(asset_name_for_binary("../evil", "v0.5.1", "linux", "x86_64"), None);

        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("dream-tui");
        let tmp = dir.path().join(".dream-tui-tmp");
        fs::write(&exe, b"old-binary").unwrap();
        fs::write(&tmp, b"new-binary-v0.3.1").unwrap();

        let good_sha = sha256_file(&tmp).unwrap();
        let hex: String = good_sha.iter().map(|b| format!("{b:02x}")).collect();
        let sums = format!("{hex}  dream-tui-v0.3.1-x86_64-linux\n");
        assert_eq!(
            parse_sha256sum_for_asset(&sums, "dream-tui-v0.3.1-x86_64-linux"),
            Some(good_sha)
        );

        // Tampered checksum must fail and leave old binary intact
        let mut bad_sha = good_sha;
        bad_sha[0] ^= 0xFF;
        assert!(replace_executable_verified(&exe, &tmp, bad_sha).is_err());
        assert_eq!(fs::read(&exe).unwrap(), b"old-binary");
        assert!(!tmp.exists());

        // Valid checksum atomically replaces binary
        fs::write(&tmp, b"new-binary-v0.3.1").unwrap();
        replace_executable_verified(&exe, &tmp, good_sha).unwrap();
        assert_eq!(fs::read(&exe).unwrap(), b"new-binary-v0.3.1");

        // UpdatePrefs: non-recurring ignore + disable + roundtrip
        let prefs_path = dir.path().join("update-prefs");
        let default_prefs = load_update_prefs(&prefs_path);
        assert!(should_notify_update("v0.3.1", "v0.3.2", &default_prefs));
        assert!(!should_notify_update("v0.3.1", "v0.3.0", &default_prefs));

        let ignored = UpdatePrefs {
            disabled: false,
            ignored_tag: Some("v0.3.2".to_owned()),
        };
        save_update_prefs(&prefs_path, &ignored).unwrap();
        let loaded = load_update_prefs(&prefs_path);
        assert_eq!(loaded, ignored);
        assert!(!should_notify_update("v0.3.1", "v0.3.2", &loaded)); // won't nag again for v0.3.2
        assert!(should_notify_update("v0.3.1", "v0.3.3", &loaded)); // asks once when v0.3.3 ships

        let disabled = UpdatePrefs {
            disabled: true,
            ignored_tag: None,
        };
        save_update_prefs(&prefs_path, &disabled).unwrap();
        assert!(!should_notify_update(
            "v0.3.1",
            "v0.9.0",
            &load_update_prefs(&prefs_path)
        ));
    }
}
