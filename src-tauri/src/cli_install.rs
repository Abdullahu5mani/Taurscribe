//! Putting the `taurscribe` command on PATH.
use serde::Serialize;
#[cfg(unix)]
use std::path::Path;
#[cfg(target_os = "linux")]
use std::path::PathBuf;

// ── install ─────────────────────────────────────────────────────────────────

#[derive(Serialize)]
pub struct InstallStatus {
    pub installed: bool,
    /// Where the command lives (or would live) on PATH.
    pub location: String,
    /// Shown next to the button, e.g. "~/.local/bin is not on your PATH".
    pub note: Option<String>,
    /// Put on PATH by a system package (Linux .deb): nothing to install or remove here.
    pub managed: bool,
}

#[cfg(target_os = "macos")]
const LINK: &str = "/usr/local/bin/taurscribe";

#[cfg(target_os = "linux")]
fn link_path() -> Option<PathBuf> {
    Some(dirs::home_dir()?.join(".local/bin/taurscribe"))
}

/// Whether the command can go at `link`: nothing there, or a symlink (ours or
/// a stale one, replaced). A real file or folder someone put there is never
/// overwritten, and a symlink to a folder is replaced, not written into.
#[cfg(unix)]
pub(crate) fn check_link_slot(link: &Path) -> Result<(), String> {
    match std::fs::symlink_metadata(link) {
        Ok(meta) if meta.file_type().is_symlink() => Ok(()),
        Ok(meta) if meta.is_dir() => Err(format!(
            "{} is a folder; move it away to install the taurscribe command",
            link.display()
        )),
        Ok(_) => Err(format!(
            "{} already exists and isn't a link to Taurscribe; move it away to install the command",
            link.display()
        )),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("could not check {}: {e}", link.display())),
    }
}

/// Refuses a path with control characters (a newline would end the
/// AppleScript string and the shell command run with admin rights).
#[cfg(unix)]
pub(crate) fn refuse_control_chars(path: &str) -> Result<(), String> {
    if path.chars().any(|c| c.is_control()) {
        Err("The Taurscribe app's path contains a control character; move the app and try again".into())
    } else {
        Ok(())
    }
}

#[cfg(unix)]
fn points_to_us(link: &Path) -> bool {
    match (std::fs::canonicalize(link), super::app_exe()) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

pub fn install_status() -> InstallStatus {
    #[cfg(target_os = "macos")]
    {
        let installed = points_to_us(Path::new(LINK));
        let note = if installed {
            None
        } else {
            match check_link_slot(Path::new(LINK)) {
                Err(why) => Some(why),
                Ok(()) => Path::new(LINK)
                    .exists()
                    .then(|| format!("{LINK} already exists and points somewhere else; installing replaces it")),
            }
        };
        InstallStatus {
            installed,
            location: LINK.into(),
            note,
            managed: false,
        }
    }
    #[cfg(target_os = "linux")]
    {
        // Distro packages already put the binary in /usr/bin.
        if let Ok(exe) = super::app_exe() {
            if exe.parent() == Some(Path::new("/usr/bin")) {
                return InstallStatus {
                    installed: true,
                    location: exe.display().to_string(),
                    note: Some("Installed by your package manager".into()),
                    managed: true,
                };
            }
        }
        let link = link_path().unwrap_or_default();
        let on_path = link.parent().is_some_and(dir_on_path);
        InstallStatus {
            installed: points_to_us(&link),
            location: link.display().to_string(),
            note: (!on_path).then(|| "~/.local/bin is not on your PATH; add it in your shell profile".into()),
            managed: false,
        }
    }
    #[cfg(windows)]
    {
        let bin = super::app_exe()
            .ok()
            .and_then(|e| e.parent().map(|dir| dir.join(SHIM_DIR)))
            .unwrap_or_default();
        let bin_entry = bin.to_string_lossy();
        let installed = bin.join(SHIM_NAME).is_file()
            && windows_user_path().is_ok_and(|p| p.split(';').any(|d| same_dir(d, &bin_entry)));
        InstallStatus {
            installed,
            location: bin.display().to_string(),
            note: installed.then(|| "open a new terminal to pick up the PATH change".into()),
            managed: false,
        }
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
    InstallStatus {
        installed: false,
        location: String::new(),
        note: Some("not supported on this platform".into()),
        managed: false,
    }
}

pub fn install() -> Result<String, String> {
    let exe = super::app_exe()?;
    #[cfg(target_os = "macos")]
    {
        let link = Path::new(LINK);
        let dir = link.parent().unwrap();
        check_link_slot(link)?;
        refuse_control_chars(&exe.to_string_lossy())?;
        // Homebrew on Intel Macs makes /usr/local/bin user-writable; otherwise ask for admin rights.
        let direct = std::fs::create_dir_all(dir).is_ok() && {
            let _ = std::fs::remove_file(link);
            std::os::unix::fs::symlink(&exe, link).is_ok()
        };
        if !direct {
            // Full paths, and -n so a link to a folder is replaced rather than
            // a new link made inside that folder.
            let sh = format!(
                "/bin/mkdir -p {} && /bin/ln -sfn {} {}",
                sh_quote(&dir.to_string_lossy()),
                sh_quote(&exe.to_string_lossy()),
                sh_quote(LINK)
            );
            let script = format!(
                "do shell script \"{}\" with prompt \"Taurscribe wants to install the taurscribe command.\" with administrator privileges",
                sh.replace('\\', "\\\\").replace('"', "\\\"")
            );
            let out = std::process::Command::new("/usr/bin/osascript")
                .arg("-e")
                .arg(script)
                .output()
                .map_err(|e| e.to_string())?;
            if !out.status.success() {
                let err = String::from_utf8_lossy(&out.stderr);
                return Err(if err.contains("-128") {
                    "Cancelled.".into()
                } else {
                    format!("Could not install: {}", err.trim())
                });
            }
        }
        Ok(format!(
            "Installed: {LINK} → {}. Open a new terminal and run `taurscribe help`.",
            exe.display()
        ))
    }
    #[cfg(target_os = "linux")]
    {
        if exe.parent() == Some(Path::new("/usr/bin")) {
            return Ok("Already on your PATH (installed by the package).".into());
        }
        let link = link_path().ok_or("no home directory")?;
        check_link_slot(&link)?;
        std::fs::create_dir_all(link.parent().unwrap()).map_err(|e| e.to_string())?;
        let _ = std::fs::remove_file(&link);
        std::os::unix::fs::symlink(&exe, &link).map_err(|e| format!("could not create {}: {e}", link.display()))?;
        let mut msg = format!("Installed: {} → {}.", link.display(), exe.display());
        if !link.parent().is_some_and(dir_on_path) {
            msg.push_str(" Add ~/.local/bin to your PATH, then open a new terminal.");
        }
        Ok(msg)
    }
    #[cfg(windows)]
    {
        // PATH gets a folder holding only a taurscribe.cmd shim, never the
        // app folder itself: that holds uninstall.exe and the app's DLLs
        // (llama, ggml, onnxruntime, CUDA), which other programs would then
        // find on PATH.
        let dir = exe.parent().ok_or("no install folder")?.to_path_buf();
        let exe_name = exe
            .file_name()
            .ok_or("no executable name")?
            .to_string_lossy()
            .to_string();
        let bin = dir.join(SHIM_DIR);
        let bin_entry = bin.to_string_lossy().to_string();
        check_path_entry(&bin_entry)?;
        check_path_entry(&exe_name)?;
        // An unreadable PATH must stop the install: treating it as empty would
        // write back a PATH holding only our folder.
        let current = windows_user_path()?;
        std::fs::create_dir_all(&bin).map_err(|e| format!("could not create {}: {e}", bin.display()))?;
        std::fs::write(bin.join(SHIM_NAME), windows_shim_text(&exe_name))
            .map_err(|e| format!("could not write {}: {e}", bin.join(SHIM_NAME).display()))?;
        // Earlier versions put the app folder itself on PATH: take it off.
        let legacy = dir.to_string_lossy().to_string();
        let Some(updated) = updated_path(&current, Some(&bin_entry), &[&legacy]) else {
            return Ok("Already on your PATH. Open a new terminal and run `taurscribe help`.".into());
        };
        set_windows_user_path(&updated)?;
        Ok(format!(
            "Added {} to your PATH. Open a new terminal and run `taurscribe help`.",
            bin.display()
        ))
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
    {
        let _ = exe;
        Err("not supported on this platform".into())
    }
}

pub fn uninstall() -> Result<String, String> {
    #[cfg(target_os = "macos")]
    {
        let link = Path::new(LINK);
        if !points_to_us(link) {
            return Ok("Nothing to remove.".into());
        }
        if std::fs::remove_file(link).is_err() {
            let script = format!(
                "do shell script \"/bin/rm -f {}\" with prompt \"Taurscribe wants to remove the taurscribe command.\" with administrator privileges",
                sh_quote(LINK).replace('\\', "\\\\").replace('"', "\\\"")
            );
            let out = std::process::Command::new("/usr/bin/osascript")
                .arg("-e")
                .arg(script)
                .output()
                .map_err(|e| e.to_string())?;
            if !out.status.success() {
                return Err(format!(
                    "Could not remove {LINK}: {}",
                    String::from_utf8_lossy(&out.stderr).trim()
                ));
            }
        }
        Ok(format!("Removed {LINK}."))
    }
    #[cfg(target_os = "linux")]
    {
        if super::app_exe()?.parent() == Some(Path::new("/usr/bin")) {
            return Ok("Installed by your package manager; remove the package to uninstall it.".into());
        }
        let link = link_path().ok_or("no home directory")?;
        if !points_to_us(&link) {
            return Ok("Nothing to remove.".into());
        }
        std::fs::remove_file(&link).map_err(|e| e.to_string())?;
        Ok(format!("Removed {}.", link.display()))
    }
    #[cfg(windows)]
    {
        let dir = super::app_exe()?.parent().ok_or("no install folder")?.to_path_buf();
        let bin = dir.join(SHIM_DIR);
        let current = windows_user_path()?;
        let _ = std::fs::remove_file(bin.join(SHIM_NAME));
        let _ = std::fs::remove_dir(&bin);
        // The shim folder, and the app folder an earlier version added.
        let (bin_entry, legacy) = (bin.to_string_lossy().to_string(), dir.to_string_lossy().to_string());
        let Some(updated) = updated_path(&current, None, &[&bin_entry, &legacy]) else {
            return Ok("Nothing to remove.".into());
        };
        set_windows_user_path(&updated)?;
        Ok(format!("Removed {} from your PATH.", bin.display()))
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
    Err("not supported on this platform".into())
}

#[cfg(any(target_os = "macos", test))]
pub(crate) fn sh_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

#[cfg(target_os = "linux")]
fn dir_on_path(dir: &Path) -> bool {
    std::env::var_os("PATH").is_some_and(|p| std::env::split_paths(&p).any(|d| d == dir))
}

/// The folder under the app folder that goes on PATH, and the shim in it.
#[cfg(any(windows, test))]
pub(crate) const SHIM_DIR: &str = "bin";
#[cfg(any(windows, test))]
pub(crate) const SHIM_NAME: &str = "taurscribe.cmd";

/// `bin\taurscribe.cmd`: runs the app one folder up with every argument.
#[cfg(any(windows, test))]
pub(crate) fn windows_shim_text(exe_name: &str) -> String {
    format!("@\"%~dp0..\\{exe_name}\" %*\r\n")
}

/// Refuses what can't go into PATH (or the shim) as is: ';' splits PATH
/// entries, '%' is expanded in a REG_EXPAND_SZ value, '"' and control
/// characters break the entry or the .cmd line.
#[cfg(any(windows, test))]
pub(crate) fn check_path_entry(entry: &str) -> Result<(), String> {
    if entry
        .chars()
        .any(|c| c == ';' || c == '%' || c == '"' || c.is_control())
    {
        Err(format!(
            "Taurscribe's folder ({entry}) has a ';', '%' or '\"' in its path, which PATH can't hold; move it and try again"
        ))
    } else {
        Ok(())
    }
}

/// Whether PATH `entry` names `dir`: case-insensitive, ignoring quotes,
/// surrounding spaces and trailing slashes.
#[cfg(any(windows, test))]
pub(crate) fn same_dir(entry: &str, dir: &str) -> bool {
    let tidy = |s: &str| s.trim().trim_matches('"').trim_end_matches(['\\', '/']).to_string();
    tidy(entry).eq_ignore_ascii_case(&tidy(dir))
}

/// `current` with every entry naming a folder in `remove` dropped and `add`
/// appended unless already there. None when that changes nothing. Other
/// entries (and %VARIABLES% in them) are kept exactly.
#[cfg(any(windows, test))]
pub(crate) fn updated_path(current: &str, add: Option<&str>, remove: &[&str]) -> Option<String> {
    let entries: Vec<&str> = current.split(';').filter(|e| !e.trim().is_empty()).collect();
    let mut kept: Vec<&str> = entries
        .iter()
        .copied()
        .filter(|e| !remove.iter().any(|r| same_dir(e, r)))
        .collect();
    if let Some(add) = add {
        if !kept.iter().any(|e| same_dir(e, add)) {
            kept.push(add);
        }
    }
    (kept != entries).then(|| kept.join(";"))
}

/// The user's own PATH (not the merged system + user value), read from
/// HKCU\Environment as UTF-16 and unexpanded, so non-ASCII folders and
/// entries like %USERPROFILE%\bin survive being written back. Empty when the
/// user has no PATH of their own; an error for anything else, so a failed read
/// is never mistaken for an empty PATH.
#[cfg(windows)]
fn windows_user_path() -> Result<String, String> {
    use windows::core::w;
    use windows::Win32::Foundation::ERROR_FILE_NOT_FOUND;
    use windows::Win32::System::Registry::{
        RegGetValueW, HKEY_CURRENT_USER, RRF_NOEXPAND, RRF_RT_REG_EXPAND_SZ, RRF_RT_REG_SZ,
    };
    let flags = RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ | RRF_NOEXPAND;
    let fail = |e: windows::Win32::Foundation::WIN32_ERROR| {
        format!("could not read your PATH ({})", windows::core::Error::from(e))
    };
    unsafe {
        let mut bytes = 0u32;
        match RegGetValueW(
            HKEY_CURRENT_USER,
            w!("Environment"),
            w!("Path"),
            flags,
            None,
            None,
            Some(&mut bytes),
        ) {
            e if e == ERROR_FILE_NOT_FOUND => return Ok(String::new()),
            e if e.is_err() => return Err(fail(e)),
            _ => {}
        }
        let mut buf = vec![0u16; (bytes as usize).div_ceil(2)];
        let mut bytes = (buf.len() * 2) as u32;
        let e = RegGetValueW(
            HKEY_CURRENT_USER,
            w!("Environment"),
            w!("Path"),
            flags,
            None,
            Some(buf.as_mut_ptr().cast()),
            Some(&mut bytes),
        );
        if e.is_err() {
            return Err(fail(e));
        }
        let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        Ok(String::from_utf16_lossy(&buf[..len]))
    }
}

/// Writes the user PATH (as REG_EXPAND_SZ, like Windows' own editor) and
/// broadcasts WM_SETTINGCHANGE so new terminals see it.
#[cfg(windows)]
fn set_windows_user_path(value: &str) -> Result<(), String> {
    use windows::core::w;
    use windows::Win32::Foundation::{LPARAM, WPARAM};
    use windows::Win32::System::Registry::{RegSetKeyValueW, HKEY_CURRENT_USER, REG_EXPAND_SZ};
    use windows::Win32::UI::WindowsAndMessaging::{
        SendMessageTimeoutW, HWND_BROADCAST, SMTO_ABORTIFHUNG, WM_SETTINGCHANGE,
    };
    let data: Vec<u16> = value.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        RegSetKeyValueW(
            HKEY_CURRENT_USER,
            w!("Environment"),
            w!("Path"),
            REG_EXPAND_SZ.0,
            Some(data.as_ptr().cast()),
            (data.len() * 2) as u32,
        )
        .ok()
        .map_err(|e| format!("could not update your PATH: {e}"))?;
        let _ = SendMessageTimeoutW(
            HWND_BROADCAST,
            WM_SETTINGCHANGE,
            WPARAM(0),
            LPARAM(w!("Environment").as_ptr() as isize),
            SMTO_ABORTIFHUNG,
            5000,
            None,
        );
    }
    Ok(())
}
