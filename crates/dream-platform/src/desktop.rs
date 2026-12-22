//! Cross-OS zero-privilege desktop integration (app launchers, icons, and file-manager
//! "Open with <App>" context menus) for Linux, macOS, and Windows.
//!
//! All paths are user-scoped (no `sudo` / no Administrator UAC required), idempotent,
//! and cleanly reversible via [`uninstall_desktop_integration`].

use std::io;
use std::path::{Path, PathBuf};

/// Application metadata used to register desktop launchers and file-manager context menus.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DesktopAppSpec {
    /// Human-visible application name (e.g. `"Dream"`).
    pub app_name: String,
    /// Executable / icon basename (e.g. `"dream"`).
    pub binary_name: String,
    /// Reverse-DNS bundle identifier for macOS (e.g. `"dev.magi8101.dream"`).
    pub bundle_id: String,
    /// Short desktop description / tooltip.
    pub comment: String,
    /// Scalable SVG icon markup (installed on Linux/macOS).
    pub icon_svg: String,
}

impl DesktopAppSpec {
    /// Default specification for the unified **Dream** IDE & terminal editor.
    #[must_use]
    pub fn dream() -> Self {
        Self {
            app_name: "Dream".to_owned(),
            binary_name: "dream".to_owned(),
            bundle_id: "dev.magi8101.dream".to_owned(),
            comment: "Pure-Rust Desktop IDE & Terminal Editor".to_owned(),
            icon_svg: DREAM_ICON_SVG.to_owned(),
        }
    }

    fn safe_key_name(&self) -> String {
        let cleaned: String = self
            .app_name
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
            .collect();
        if cleaned.is_empty() {
            "Dream".to_owned()
        } else {
            cleaned
        }
    }
}

/// Summary returned by [`install_desktop_integration`] and [`uninstall_desktop_integration`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DesktopInstallReport {
    /// Files, bundles, or registry keys created or removed.
    pub touched: Vec<String>,
    /// Non-fatal informational notes (e.g. headless skip or optional tool missing).
    pub notes: Vec<String>,
    /// `true` when installation was intentionally skipped on a headless Linux/Unix host.
    pub skipped_headless: bool,
}

/// Minimal crisp Dream emblem SVG (dark rounded square + bold geometric "D" glyph).
pub const DREAM_ICON_SVG: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 128 128" width="128" height="128">
  <rect x="6" y="6" width="116" height="116" rx="24" fill="#141417" stroke="#3b82f6" stroke-width="5"/>
  <path d="M38 30h26c22 0 36 14 36 34s-14 34-36 34H38V30zm18 15v38h8c12 0 18-7 18-19s-6-19-18-19h-8z" fill="#f4f4f5"/>
</svg>
"##;

fn escape_posix_single_quoted(s: &str) -> String {
    s.replace('\'', "'\\''")
}

fn escape_desktop_exec_arg(path: &Path) -> String {
    let raw = path.to_string_lossy();
    let mut out = String::with_capacity(raw.len() + 2);
    out.push('"');
    for ch in raw.chars() {
        match ch {
            '"' | '\\' | '$' | '`' => {
                out.push('\\');
                out.push(ch);
            }
            _ => out.push(ch),
        }
    }
    out.push('"');
    out
}

fn escape_xml(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// Escapes a string for embedding inside a PowerShell single-quoted literal (`'...'`).
#[must_use]
pub fn escape_powershell_single_quoted(s: &str) -> String {
    s.replace('\'', "''")
}

/// Renders the Linux XDG `.desktop` entry for `spec` and `exe_path`.
#[must_use]
pub fn render_linux_desktop_entry(spec: &DesktopAppSpec, exe_path: &Path) -> String {
    let exec = escape_desktop_exec_arg(exe_path);
    format!(
        "[Desktop Entry]\n\
Type=Application\n\
Name={name}\n\
Comment={comment}\n\
Exec={exec} %F\n\
Icon={icon}\n\
Terminal=false\n\
Categories=Development;IDE;TextEditor;\n\
MimeType=text/plain;inode/directory;\n\
StartupNotify=true\n",
        name = spec.app_name,
        comment = spec.comment,
        exec = exec,
        icon = spec.binary_name,
    )
}

/// Renders a KDE Dolphin user ServiceMenu (`~/.local/share/kio/servicemenus/<bin>.desktop`).
#[must_use]
pub fn render_linux_dolphin_servicemenu(spec: &DesktopAppSpec, exe_path: &Path) -> String {
    let exec = escape_desktop_exec_arg(exe_path);
    format!(
        "[Desktop Entry]\n\
Type=Service\n\
MimeType=inode/directory;all/allfiles;\n\
Actions=openWithDream;\n\
X-KDE-Priority=TopLevel\n\
\n\
[Desktop Action openWithDream]\n\
Name=Open with {name}\n\
Icon={icon}\n\
Exec={exec} %F\n",
        name = spec.app_name,
        icon = spec.binary_name,
        exec = exec,
    )
}

/// Renders a GNOME Files (Nautilus) user right-click script.
#[must_use]
pub fn render_linux_nautilus_script(exe_path: &Path) -> String {
    let escaped = escape_posix_single_quoted(&exe_path.to_string_lossy());
    format!(
        "#!/bin/sh\n\
# Installed by Dream desktop integration\n\
if [ -n \"${{NAUTILUS_SCRIPT_SELECTED_FILE_PATHS:-}}\" ]; then\n\
  OLD_IFS=\"$IFS\"\n\
  IFS='\n'\n\
  set -- $NAUTILUS_SCRIPT_SELECTED_FILE_PATHS\n\
  IFS=\"$OLD_IFS\"\n\
  exec '{escaped}' \"$@\"\n\
else\n\
  exec '{escaped}' .\n\
fi\n"
    )
}

/// Renders a macOS `Contents/Info.plist` for `~/Applications/<AppName>.app`.
#[must_use]
pub fn render_macos_info_plist(spec: &DesktopAppSpec) -> String {
    let name = escape_xml(&spec.app_name);
    let bundle_id = escape_xml(&spec.bundle_id);
    let bin = escape_xml(&spec.binary_name);
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleDevelopmentRegion</key>
  <string>en</string>
  <key>CFBundleExecutable</key>
  <string>{bin}-launcher</string>
  <key>CFBundleIdentifier</key>
  <string>{bundle_id}</string>
  <key>CFBundleInfoDictionaryVersion</key>
  <string>6.0</string>
  <key>CFBundleName</key>
  <string>{name}</string>
  <key>CFBundleDisplayName</key>
  <string>{name}</string>
  <key>CFBundlePackageType</key>
  <string>APPL</string>
  <key>CFBundleShortVersionString</key>
  <string>1.0</string>
  <key>LSMinimumSystemVersion</key>
  <string>11.0</string>
  <key>NSHighResolutionCapable</key>
  <true/>
  <key>CFBundleDocumentTypes</key>
  <array>
    <dict>
      <key>CFBundleTypeName</key>
      <string>Text &amp; Source Document</string>
      <key>CFBundleTypeRole</key>
      <string>Editor</string>
      <key>LSHandlerRank</key>
      <string>Alternate</string>
      <key>LSItemContentTypes</key>
      <array>
        <string>public.text</string>
        <string>public.source-code</string>
        <string>public.data</string>
        <string>public.folder</string>
      </array>
    </dict>
  </array>
</dict>
</plist>
"#
    )
}

/// Renders the POSIX launcher script inside `~/Applications/<AppName>.app/Contents/MacOS/`.
#[must_use]
pub fn render_macos_launcher_script(exe_path: &Path) -> String {
    let escaped = escape_posix_single_quoted(&exe_path.to_string_lossy());
    format!("#!/bin/sh\nexec '{escaped}' \"$@\"\n")
}

/// Renders the macOS Finder Quick Action `Info.plist`.
#[must_use]
pub fn render_macos_quick_action_info_plist(spec: &DesktopAppSpec) -> String {
    let name = escape_xml(&spec.app_name);
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>NSServices</key>
  <array>
    <dict>
      <key>NSMenuItem</key>
      <dict>
        <key>default</key>
        <string>Open with {name}</string>
      </dict>
      <key>NSMessage</key>
      <string>runWorkflowAsService</string>
      <key>NSSendFileTypes</key>
      <array>
        <string>public.item</string>
      </array>
    </dict>
  </array>
</dict>
</plist>
"#
    )
}

/// Renders the macOS Finder Quick Action Automator `document.wflow`.
#[must_use]
pub fn render_macos_quick_action_wflow(exe_path: &Path) -> String {
    let escaped = escape_xml(&escape_posix_single_quoted(&exe_path.to_string_lossy()));
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>AMApplicationBuild</key>
  <string>523</string>
  <key>AMApplicationVersion</key>
  <string>2.10</string>
  <key>AMDocumentVersion</key>
  <string>2</string>
  <key>actions</key>
  <array>
    <dict>
      <key>action</key>
      <dict>
        <key>AMAccepts</key>
        <dict>
          <key>Container</key>
          <string>List</string>
          <key>Optional</key>
          <true/>
          <key>Types</key>
          <array>
            <string>com.apple.cocoa.path</string>
          </array>
        </dict>
        <key>AMActionVersion</key>
        <string>2.0.3</string>
        <key>AMApplication</key>
        <array>
          <string>Automator</string>
        </array>
        <key>AMParameterProperties</key>
        <dict>
          <key>COMMAND_STRING</key>
          <dict/>
          <key>inputMethod</key>
          <dict/>
          <key>shell</key>
          <dict/>
        </dict>
        <key>ActionBundlePath</key>
        <string>/System/Library/Automator/Run Shell Script.action</string>
        <key>ActionName</key>
        <string>Run Shell Script</string>
        <key>ActionParameters</key>
        <dict>
          <key>COMMAND_STRING</key>
          <string>'{escaped}' "$@"</string>
          <key>CheckedForUserDefaultShell</key>
          <true/>
          <key>inputMethod</key>
          <integer>1</integer>
          <key>shell</key>
          <string>/bin/sh</string>
        </dict>
        <key>BundleIdentifier</key>
        <string>com.apple.RunShellScript</string>
        <key>CFBundleVersion</key>
        <string>2.0.3</string>
      </dict>
    </dict>
  </array>
  <key>workflowMetaData</key>
  <dict>
    <key>applicationBundleID</key>
    <string>com.apple.finder</string>
    <key>applicationBundleIDsByPath</key>
    <dict>
      <key>/System/Library/CoreServices/Finder.app</key>
      <string>com.apple.finder</string>
    </dict>
    <key>serviceApplicationGroupName</key>
    <string>Finder</string>
    <key>serviceApplicationPath</key>
    <string>/System/Library/CoreServices/Finder.app</string>
    <key>serviceInputTypeIdentifier</key>
    <string>com.apple.Automator.fileSystemObject</string>
    <key>workflowTypeIdentifier</key>
    <string>com.apple.Automator.servicesMenu</string>
  </dict>
</dict>
</plist>
"#
    )
}

/// Returns the exact 3 user-scoped `HKCU\Software\Classes` registry keys managed on Windows.
///
/// Uninstall deletes **only** these 3 exact keys (never touching parent keys).
#[must_use]
pub fn windows_registry_keys(spec: &DesktopAppSpec) -> [String; 3] {
    let key = spec.safe_key_name();
    [
        format!(r"HKCU\Software\Classes\*\shell\{key}"),
        format!(r"HKCU\Software\Classes\Directory\shell\{key}"),
        format!(r"HKCU\Software\Classes\Directory\Background\shell\{key}"),
    ]
}

/// Builds a PowerShell one-liner that creates a Windows Start Menu `.lnk` shortcut via
/// `WScript.Shell` (avoiding fragile hand-rolled binary ShellLink generation).
#[must_use]
pub fn windows_lnk_powershell_command(
    lnk_path: &Path,
    exe_path: &Path,
    comment: &str,
) -> String {
    let lnk = escape_powershell_single_quoted(&lnk_path.to_string_lossy());
    let exe = escape_powershell_single_quoted(&exe_path.to_string_lossy());
    let desc = escape_powershell_single_quoted(comment);
    format!(
        "$ws = New-Object -ComObject WScript.Shell; \
$s = $ws.CreateShortcut('{lnk}'); \
$s.TargetPath = '{exe}'; \
$s.IconLocation = '{exe},0'; \
$s.Description = '{desc}'; \
$s.Save()"
    )
}

/// Installs user-scoped desktop integration (app launcher, icon, and file-manager
/// "Open with <App>" entries) for `exe_path`.
///
/// On headless Linux hosts without a graphical display and without an existing
/// `~/.local/share/applications` directory, returns `skipped_headless = true` unless
/// `force` is `true`.
pub fn install_desktop_integration(
    spec: &DesktopAppSpec,
    exe_path: &Path,
    force: bool,
) -> io::Result<DesktopInstallReport> {
    #[cfg(target_os = "linux")]
    {
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "HOME is not set"))?;
        install_linux_in(&home, spec, exe_path, force)
    }

    #[cfg(target_os = "macos")]
    {
        let _ = force;
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "HOME is not set"))?;
        install_macos_in(&home, spec, exe_path)
    }

    #[cfg(target_os = "windows")]
    {
        let _ = force;
        install_windows(spec, exe_path)
    }

    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    {
        let _ = (spec, exe_path, force);
        Ok(DesktopInstallReport {
            touched: Vec::new(),
            notes: vec!["desktop integration is not supported on this OS".to_owned()],
            skipped_headless: false,
        })
    }
}

/// Removes all user-scoped desktop integration artifacts created by [`install_desktop_integration`].
pub fn uninstall_desktop_integration(spec: &DesktopAppSpec) -> io::Result<DesktopInstallReport> {
    #[cfg(target_os = "linux")]
    {
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "HOME is not set"))?;
        uninstall_linux_in(&home, spec)
    }

    #[cfg(target_os = "macos")]
    {
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "HOME is not set"))?;
        uninstall_macos_in(&home, spec)
    }

    #[cfg(target_os = "windows")]
    {
        uninstall_windows(spec)
    }

    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    {
        let _ = spec;
        Ok(DesktopInstallReport::default())
    }
}

#[cfg(any(target_os = "linux", test))]
fn install_linux_in(
    home: &Path,
    spec: &DesktopAppSpec,
    exe_path: &Path,
    force: bool,
) -> io::Result<DesktopInstallReport> {
    let mut report = DesktopInstallReport::default();
    let app_dir = home.join(".local/share/applications");
    if !force && !app_dir.exists() && !crate::probe_display().is_graphical() {
        report.skipped_headless = true;
        report
            .notes
            .push("headless environment detected; skipped Linux desktop integration".to_owned());
        return Ok(report);
    }

    let icon_dir = home.join(".local/share/icons/hicolor/scalable/apps");
    std::fs::create_dir_all(&icon_dir)?;
    let icon_path = icon_dir.join(format!("{}.svg", spec.binary_name));
    crate::atomic_write_bytes(&icon_path, spec.icon_svg.as_bytes())
        .map_err(|e| io::Error::other(e.to_string()))?;
    report.touched.push(icon_path.display().to_string());

    std::fs::create_dir_all(&app_dir)?;
    let desktop_path = app_dir.join(format!("{}.desktop", spec.binary_name));
    let desktop_content = render_linux_desktop_entry(spec, exe_path);
    crate::atomic_write_bytes(&desktop_path, desktop_content.as_bytes())
        .map_err(|e| io::Error::other(e.to_string()))?;
    report.touched.push(desktop_path.display().to_string());

    // GNOME Files (Nautilus) user right-click script
    let nautilus_dir = home.join(".local/share/nautilus/scripts");
    std::fs::create_dir_all(&nautilus_dir)?;
    let nautilus_script = nautilus_dir.join(format!("Open with {}", spec.app_name));
    crate::atomic_write_bytes(
        &nautilus_script,
        render_linux_nautilus_script(exe_path).as_bytes(),
    )
    .map_err(|e| io::Error::other(e.to_string()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&nautilus_script, std::fs::Permissions::from_mode(0o755));
    }
    report.touched.push(nautilus_script.display().to_string());

    // KDE Dolphin ServiceMenu
    let kio_dir = home.join(".local/share/kio/servicemenus");
    std::fs::create_dir_all(&kio_dir)?;
    let kio_path = kio_dir.join(format!("{}.desktop", spec.binary_name));
    crate::atomic_write_bytes(
        &kio_path,
        render_linux_dolphin_servicemenu(spec, exe_path).as_bytes(),
    )
    .map_err(|e| io::Error::other(e.to_string()))?;
    report.touched.push(kio_path.display().to_string());

    // Best-effort refresh of XDG desktop database
    #[cfg(target_os = "linux")]
    {
        let _ = std::process::Command::new("update-desktop-database")
            .arg(&app_dir)
            .status();
    }

    Ok(report)
}

#[cfg(any(target_os = "linux", test))]
fn uninstall_linux_in(home: &Path, spec: &DesktopAppSpec) -> io::Result<DesktopInstallReport> {
    let mut report = DesktopInstallReport::default();
    let targets = [
        home.join(".local/share/applications")
            .join(format!("{}.desktop", spec.binary_name)),
        home.join(".local/share/icons/hicolor/scalable/apps")
            .join(format!("{}.svg", spec.binary_name)),
        home.join(".local/share/nautilus/scripts")
            .join(format!("Open with {}", spec.app_name)),
        home.join(".local/share/kio/servicemenus")
            .join(format!("{}.desktop", spec.binary_name)),
    ];
    for path in targets {
        if path.exists() {
            std::fs::remove_file(&path)?;
            report.touched.push(path.display().to_string());
        }
    }
    Ok(report)
}

#[cfg(any(target_os = "macos", test))]
fn install_macos_in(
    home: &Path,
    spec: &DesktopAppSpec,
    exe_path: &Path,
) -> io::Result<DesktopInstallReport> {
    let mut report = DesktopInstallReport::default();
    let app_bundle = home
        .join("Applications")
        .join(format!("{}.app", spec.app_name));
    let contents = app_bundle.join("Contents");
    let macos_dir = contents.join("MacOS");
    let resources_dir = contents.join("Resources");
    std::fs::create_dir_all(&macos_dir)?;
    std::fs::create_dir_all(&resources_dir)?;

    let plist_path = contents.join("Info.plist");
    crate::atomic_write_bytes(&plist_path, render_macos_info_plist(spec).as_bytes())
        .map_err(|e| io::Error::other(e.to_string()))?;

    let launcher_path = macos_dir.join(format!("{}-launcher", spec.binary_name));
    crate::atomic_write_bytes(
        &launcher_path,
        render_macos_launcher_script(exe_path).as_bytes(),
    )
    .map_err(|e| io::Error::other(e.to_string()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&launcher_path, std::fs::Permissions::from_mode(0o755));
    }

    let icon_path = resources_dir.join(format!("{}.svg", spec.binary_name));
    crate::atomic_write_bytes(&icon_path, spec.icon_svg.as_bytes())
        .map_err(|e| io::Error::other(e.to_string()))?;
    report.touched.push(app_bundle.display().to_string());

    // Finder Quick Action workflow (`~/Library/Services/Open with <App>.workflow`)
    let workflow_dir = home
        .join("Library/Services")
        .join(format!("Open with {}.workflow", spec.app_name));
    let wf_contents = workflow_dir.join("Contents");
    std::fs::create_dir_all(&wf_contents)?;
    crate::atomic_write_bytes(
        &wf_contents.join("Info.plist"),
        render_macos_quick_action_info_plist(spec).as_bytes(),
    )
    .map_err(|e| io::Error::other(e.to_string()))?;
    crate::atomic_write_bytes(
        &wf_contents.join("document.wflow"),
        render_macos_quick_action_wflow(exe_path).as_bytes(),
    )
    .map_err(|e| io::Error::other(e.to_string()))?;
    report.touched.push(workflow_dir.display().to_string());

    // Best-effort LaunchServices registration (non-fatal; local user bundle has no quarantine)
    #[cfg(target_os = "macos")]
    {
        let lsregister = "/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister";
        if Path::new(lsregister).exists() {
            let _ = std::process::Command::new(lsregister)
                .args(["-f", &app_bundle.to_string_lossy()])
                .status();
        }
    }

    Ok(report)
}

#[cfg(any(target_os = "macos", test))]
fn uninstall_macos_in(home: &Path, spec: &DesktopAppSpec) -> io::Result<DesktopInstallReport> {
    let mut report = DesktopInstallReport::default();
    let targets = [
        home.join("Applications")
            .join(format!("{}.app", spec.app_name)),
        home.join("Library/Services")
            .join(format!("Open with {}.workflow", spec.app_name)),
    ];
    for path in targets {
        if path.exists() {
            std::fs::remove_dir_all(&path)?;
            report.touched.push(path.display().to_string());
        }
    }
    Ok(report)
}

#[cfg(target_os = "windows")]
fn install_windows(spec: &DesktopAppSpec, exe_path: &Path) -> io::Result<DesktopInstallReport> {
    let mut report = DesktopInstallReport::default();
    let exe_str = exe_path.to_string_lossy();

    // 1. Start Menu shortcut (.lnk) via WScript.Shell COM (zero hand-rolled ShellLink binary)
    if let Some(appdata) = std::env::var_os("APPDATA") {
        let start_menu = PathBuf::from(appdata).join(r"Microsoft\Windows\Start Menu\Programs");
        std::fs::create_dir_all(&start_menu)?;
        let lnk_path = start_menu.join(format!("{}.lnk", spec.app_name));
        let ps_cmd = windows_lnk_powershell_command(&lnk_path, exe_path, &spec.comment);
        let status = std::process::Command::new("powershell.exe")
            .args(["-NoProfile", "-NonInteractive", "-Command", &ps_cmd])
            .status();
        match status {
            Ok(s) if s.success() => report.touched.push(lnk_path.display().to_string()),
            _ => report
                .notes
                .push("Start Menu shortcut creation skipped (powershell.exe failed)".to_owned()),
        }
    }

    // 2. Exact user-scoped HKCU\Software\Classes context-menu keys (zero Admin required)
    let keys = windows_registry_keys(spec);
    let label = format!("Open with {}", spec.app_name);
    let icon_val = format!("{exe_str},0");
    let specs: [(&str, String); 3] = [
        (&keys[0], format!("\"{exe_str}\" \"%1\"")),
        (&keys[1], format!("\"{exe_str}\" \"%V\"")),
        (&keys[2], format!("\"{exe_str}\" \"%V\"")),
    ];
    for (reg_key, cmd_val) in specs {
        let cmd_key = format!(r"{reg_key}\command");
        let _ = std::process::Command::new("reg.exe")
            .args(["add", reg_key, "/ve", "/t", "REG_SZ", "/d", &label, "/f"])
            .status();
        let _ = std::process::Command::new("reg.exe")
            .args(["add", reg_key, "/v", "Icon", "/t", "REG_SZ", "/d", &icon_val, "/f"])
            .status();
        let status = std::process::Command::new("reg.exe")
            .args(["add", &cmd_key, "/ve", "/t", "REG_SZ", "/d", &cmd_val, "/f"])
            .status();
        if matches!(status, Ok(s) if s.success()) {
            report.touched.push(reg_key.to_owned());
        }
    }

    Ok(report)
}

#[cfg(target_os = "windows")]
fn uninstall_windows(spec: &DesktopAppSpec) -> io::Result<DesktopInstallReport> {
    let mut report = DesktopInstallReport::default();

    if let Some(appdata) = std::env::var_os("APPDATA") {
        let lnk_path = PathBuf::from(appdata)
            .join(r"Microsoft\Windows\Start Menu\Programs")
            .join(format!("{}.lnk", spec.app_name));
        if lnk_path.exists() {
            std::fs::remove_file(&lnk_path)?;
            report.touched.push(lnk_path.display().to_string());
        }
    }

    // Delete ONLY the 3 exact keys we own; never touch parent keys.
    for reg_key in windows_registry_keys(spec) {
        let status = std::process::Command::new("reg.exe")
            .args(["delete", &reg_key, "/f"])
            .status();
        if matches!(status, Ok(s) if s.success()) {
            report.touched.push(reg_key);
        }
    }

    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn linux_desktop_install_and_uninstall_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let spec = DesktopAppSpec::dream();
        let exe = Path::new("/home/tester/.local/bin/dream");

        let installed = install_linux_in(dir.path(), &spec, exe, true).unwrap();
        assert!(!installed.skipped_headless);
        assert_eq!(installed.touched.len(), 4);

        let desktop_file = dir.path().join(".local/share/applications/dream.desktop");
        let content = std::fs::read_to_string(&desktop_file).unwrap();
        assert!(content.contains("Exec=\"/home/tester/.local/bin/dream\" %F"));
        assert!(content.contains("Icon=dream"));
        assert!(content.contains("MimeType=text/plain;inode/directory;"));

        let dolphin = dir
            .path()
            .join(".local/share/kio/servicemenus/dream.desktop");
        assert!(
            std::fs::read_to_string(&dolphin)
                .unwrap()
                .contains("Name=Open with Dream")
        );

        let nautilus = dir
            .path()
            .join(".local/share/nautilus/scripts/Open with Dream");
        assert!(
            std::fs::read_to_string(&nautilus)
                .unwrap()
                .contains("NAUTILUS_SCRIPT_SELECTED_FILE_PATHS")
        );

        let removed = uninstall_linux_in(dir.path(), &spec).unwrap();
        assert_eq!(removed.touched.len(), 4);
        assert!(!desktop_file.exists());
        assert!(!dolphin.exists());
        assert!(!nautilus.exists());
    }

    #[test]
    fn macos_bundle_and_quick_action_install_and_uninstall_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let spec = DesktopAppSpec::dream();
        let exe = Path::new("/Users/tester/.local/bin/dream");

        let installed = install_macos_in(dir.path(), &spec, exe).unwrap();
        assert_eq!(installed.touched.len(), 2);

        let plist = dir.path().join("Applications/Dream.app/Contents/Info.plist");
        let plist_str = std::fs::read_to_string(&plist).unwrap();
        assert!(plist_str.contains("dev.magi8101.dream"));
        assert!(plist_str.contains("public.folder"));

        let wflow = dir
            .path()
            .join("Library/Services/Open with Dream.workflow/Contents/document.wflow");
        assert!(
            std::fs::read_to_string(&wflow)
                .unwrap()
                .contains("/Users/tester/.local/bin/dream")
        );

        let removed = uninstall_macos_in(dir.path(), &spec).unwrap();
        assert_eq!(removed.touched.len(), 2);
        assert!(!plist.exists());
        assert!(!wflow.exists());
    }

    #[test]
    fn windows_registry_keys_and_lnk_script_are_exact_and_escaped() {
        let spec = DesktopAppSpec::dream();
        let keys = windows_registry_keys(&spec);
        assert_eq!(
            keys,
            [
                r"HKCU\Software\Classes\*\shell\Dream",
                r"HKCU\Software\Classes\Directory\shell\Dream",
                r"HKCU\Software\Classes\Directory\Background\shell\Dream",
            ]
        );

        let ps = windows_lnk_powershell_command(
            Path::new(r"C:\Users\O'Brien\AppData\Roaming\Dream.lnk"),
            Path::new(r"C:\Users\O'Brien\AppData\Local\Programs\Dream\dream.exe"),
            "Pure-Rust IDE",
        );
        assert!(ps.contains("WScript.Shell"));
        assert!(ps.contains("O''Brien"));
    }
}
