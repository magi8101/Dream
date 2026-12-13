//! Self-updater (`dream-tui --update`) that fetches the newest OS/arch release binary
//! from GitHub Releases, verifies its SHA-256 against `SHA256SUMS.txt`, and atomically
//! replaces the running executable (zero extra crates, `#![forbid(unsafe_code)]`, zero `cc`).

use dream_kernel::Sha256;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;

const REPO: &str = "magi8101/Dream";

/// Validates a GitHub release tag (strictly `v<major>.<minor>.<patch>`) to prevent
/// URL / path injection from malformed API responses.
pub fn is_valid_release_tag(tag: &str) -> bool {
    let Some(rest) = tag.strip_prefix('v') else {
        return false;
    };
    let mut parts = rest.split('.');
    let Some(a) = parts.next() else { return false };
    let Some(b) = parts.next() else { return false };
    let Some(c) = parts.next() else { return false };
    if parts.next().is_some() {
        return false;
    }
    [a, b, c]
        .iter()
        .all(|p| !p.is_empty() && p.len() <= 8 && p.bytes().all(|ch| ch.is_ascii_digit()))
}

/// Extracts `"tag_name"` from the GitHub Releases API JSON response and validates it.
pub fn parse_latest_tag(json: &str) -> Option<String> {
    let key = "\"tag_name\"";
    let idx = json.find(key)?;
    let after_key = &json[idx + key.len()..];
    let colon = after_key.find(':')?;
    let after_colon = after_key[colon + 1..].trim_start();
    let rest = after_colon.strip_prefix('"')?;
    let end = rest.find('"')?;
    let tag = &rest[..end];
    if is_valid_release_tag(tag) {
        Some(tag.to_owned())
    } else {
        None
    }
}

/// Returns the release asset filename matching `(os, arch)` for `tag`.
pub fn asset_name_for_target(tag: &str, os: &str, arch: &str) -> Option<String> {
    if !is_valid_release_tag(tag) {
        return None;
    }
    match (os, arch) {
        ("linux", "x86_64") => Some(format!("dream-tui-{tag}-x86_64-linux")),
        ("macos", "aarch64") => Some(format!("dream-tui-{tag}-aarch64-macos")),
        ("macos", "x86_64") => Some(format!("dream-tui-{tag}-x86_64-macos")),
        ("windows", "x86_64") => Some(format!("dream-tui-{tag}-x86_64-windows.exe")),
        _ => None,
    }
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

fn auth_token() -> Option<String> {
    std::env::var("GH_TOKEN")
        .ok()
        .filter(|s| !s.is_empty())
        .or_else(|| std::env::var("GITHUB_TOKEN").ok().filter(|s| !s.is_empty()))
}

fn curl_get_bytes(url: &str, accept: Option<&str>) -> Result<Vec<u8>, String> {
    let mut cmd = Command::new("curl");
    cmd.args([
        "--fail",
        "--silent",
        "--show-error",
        "--location",
        "--proto",
        "=https",
        "--tlsv1.2",
        "--max-time",
        "60",
        "-H",
        "User-Agent: dream-tui-updater",
    ]);
    if let Some(a) = accept {
        cmd.args(["-H", &format!("Accept: {a}")]);
    }
    if let Some(tok) = auth_token() {
        cmd.args(["-H", &format!("Authorization: Bearer {tok}")]);
    }
    cmd.arg(url);
    let out = cmd
        .output()
        .map_err(|e| format!("failed to run curl (is curl installed?): {e}"))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(format!("download failed for {url}: {}", stderr.trim()));
    }
    Ok(out.stdout)
}

fn curl_download_to(url: &str, dest: &Path) -> Result<(), String> {
    let mut cmd = Command::new("curl");
    cmd.args([
        "--fail",
        "--silent",
        "--show-error",
        "--location",
        "--proto",
        "=https",
        "--tlsv1.2",
        "--max-time",
        "120",
        "-H",
        "User-Agent: dream-tui-updater",
    ]);
    if let Some(tok) = auth_token() {
        cmd.args(["-H", &format!("Authorization: Bearer {tok}")]);
    }
    cmd.arg("--output").arg(dest).arg(url);
    let out = cmd
        .output()
        .map_err(|e| format!("failed to run curl (is curl installed?): {e}"))?;
    if !out.status.success() {
        let _ = fs::remove_file(dest);
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(format!("download failed for {url}: {}", stderr.trim()));
    }
    Ok(())
}

/// Executes `dream-tui --update`: checks GitHub Releases for a newer version, verifies
/// `SHA256SUMS.txt`, and atomically replaces the current executable.
pub fn run_self_update() -> Result<(), String> {
    let current_tag = format!("v{}", env!("CARGO_PKG_VERSION"));
    let api_url = format!("https://api.github.com/repos/{REPO}/releases/latest");
    eprintln!("Checking for updates (current: {current_tag})...");

    let api_bytes = curl_get_bytes(&api_url, Some("application/vnd.github+json"))?;
    let api_json = String::from_utf8(api_bytes)
        .map_err(|_| "invalid UTF-8 from GitHub Releases API".to_owned())?;
    let latest_tag = parse_latest_tag(&api_json)
        .ok_or_else(|| "could not parse latest release tag from GitHub API".to_owned())?;

    if latest_tag == current_tag {
        println!("dream-tui is already up to date ({current_tag}).");
        return Ok(());
    }

    let asset = asset_name_for_target(&latest_tag, std::env::consts::OS, std::env::consts::ARCH)
        .ok_or_else(|| {
            format!(
                "no prebuilt binary for {}/{}; build from source with `cargo build --release -p dream-tui`",
                std::env::consts::OS,
                std::env::consts::ARCH
            )
        })?;

    let sums_url = format!("https://github.com/{REPO}/releases/download/{latest_tag}/SHA256SUMS.txt");
    let sums_bytes = curl_get_bytes(&sums_url, None)?;
    let sums_txt = String::from_utf8(sums_bytes)
        .map_err(|_| "invalid UTF-8 in SHA256SUMS.txt".to_owned())?;
    let expected_sha = parse_sha256sum_for_asset(&sums_txt, &asset)
        .ok_or_else(|| format!("SHA256SUMS.txt does not contain checksum for {asset}"))?;

    let exe_path = std::env::current_exe()
        .and_then(fs::canonicalize)
        .map_err(|e| format!("cannot locate current executable: {e}"))?;
    let parent = exe_path
        .parent()
        .ok_or_else(|| "current executable has no parent directory".to_owned())?;
    let tmp_path: PathBuf = parent.join(format!(".dream-tui-update-{}", std::process::id()));

    let bin_url = format!("https://github.com/{REPO}/releases/download/{latest_tag}/{asset}");
    eprintln!("Downloading {asset}...");
    curl_download_to(&bin_url, &tmp_path)?;

    replace_executable_verified(&exe_path, &tmp_path, expected_sha)?;
    println!(
        "Updated dream-tui {current_tag} -> {latest_tag} ({})",
        exe_path.display()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_update_tag_asset_and_checksum_verification() {
        assert_eq!(
            parse_latest_tag(r#"{"id":1,"tag_name":"v0.2.6","draft":false}"#),
            Some("v0.2.6".to_owned())
        );
        // Reject path-traversal or malformed tags
        assert_eq!(parse_latest_tag(r#"{"tag_name":"../evil"}"#), None);
        assert_eq!(parse_latest_tag(r#"{"tag_name":"v0.2.6/bad"}"#), None);

        assert_eq!(
            asset_name_for_target("v0.2.6", "linux", "x86_64").as_deref(),
            Some("dream-tui-v0.2.6-x86_64-linux")
        );
        assert_eq!(
            asset_name_for_target("v0.2.6", "macos", "aarch64").as_deref(),
            Some("dream-tui-v0.2.6-aarch64-macos")
        );
        assert_eq!(
            asset_name_for_target("v0.2.6", "windows", "x86_64").as_deref(),
            Some("dream-tui-v0.2.6-x86_64-windows.exe")
        );

        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("dream-tui");
        let tmp = dir.path().join(".dream-tui-tmp");
        fs::write(&exe, b"old-binary").unwrap();
        fs::write(&tmp, b"new-binary-v0.2.6").unwrap();

        let good_sha = sha256_file(&tmp).unwrap();
        let hex: String = good_sha.iter().map(|b| format!("{b:02x}")).collect();
        let sums = format!("{hex}  dream-tui-v0.2.6-x86_64-linux\n");
        assert_eq!(
            parse_sha256sum_for_asset(&sums, "dream-tui-v0.2.6-x86_64-linux"),
            Some(good_sha)
        );

        // Tampered checksum must fail and leave old binary intact
        let mut bad_sha = good_sha;
        bad_sha[0] ^= 0xFF;
        assert!(replace_executable_verified(&exe, &tmp, bad_sha).is_err());
        assert_eq!(fs::read(&exe).unwrap(), b"old-binary");
        assert!(!tmp.exists());

        // Valid checksum atomically replaces binary
        fs::write(&tmp, b"new-binary-v0.2.6").unwrap();
        replace_executable_verified(&exe, &tmp, good_sha).unwrap();
        assert_eq!(fs::read(&exe).unwrap(), b"new-binary-v0.2.6");
    }
}
