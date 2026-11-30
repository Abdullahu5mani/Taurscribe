//! The Syncthing helper: download it, run it, and talk to its API.
//! Pairing and the status sentences live in the parent module.
use crate::error::AppResult;
use crate::lock::Recover as _;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter};

pub(super) const VERSION: &str = "v2.1.7";
/// Shared by every Taurscribe computer, so paired computers meet in it.
pub(super) const FOLDER_ID: &str = "taurscribe";

/// The release file for this computer and its published SHA-256
/// (github.com/syncthing/syncthing/releases/tag/v2.1.7, sha256sum.txt.asc).
pub(super) fn asset() -> Option<(&'static str, &'static str, &'static str)> {
    // (file, sha256, binary inside the zip)
    if cfg!(target_os = "macos") {
        Some((
            "syncthing-macos-universal-v2.1.7.zip",
            "a98fb709c79412e5586c81a1586bfb256b6e5a97b067ddf7447155bcdf6aac3f",
            "syncthing-macos-universal-v2.1.7/syncthing",
        ))
    } else if cfg!(all(target_os = "windows", target_arch = "x86_64")) {
        Some((
            "syncthing-windows-amd64-v2.1.7.zip",
            "3ce7da770f546a8d02b65b2e7ee31f2a3b8b7c3f990ede045590cca4172ecfe1",
            "syncthing-windows-amd64-v2.1.7/syncthing.exe",
        ))
    } else if cfg!(all(target_os = "windows", target_arch = "aarch64")) {
        Some((
            "syncthing-windows-arm64-v2.1.7.zip",
            "d535ffd611b3af223de64bc5dfc60c378881eb13d5c8ecb1431b7407094c15ff",
            "syncthing-windows-arm64-v2.1.7/syncthing.exe",
        ))
    } else {
        None
    }
}

pub(super) fn root() -> AppResult<PathBuf> {
    Ok(crate::storage::app_data_root()?.join("syncthing"))
}
pub(super) fn binary() -> AppResult<PathBuf> {
    Ok(root()?.join(if cfg!(windows) { "syncthing.exe" } else { "syncthing" }))
}
#[derive(Serialize, Deserialize, Clone, Default)]
pub(super) struct HelperConfig {
    pub(crate) enabled: bool,
    api_key: String,
    /// Computers paired with (Syncthing IDs) and their names.
    #[serde(default)]
    pub(crate) paired: HashMap<String, String>,
    /// Requests you turned down.
    #[serde(default)]
    pub(crate) ignored: Vec<String>,
}

pub(super) fn load() -> HelperConfig {
    root()
        .ok()
        .and_then(|r| std::fs::read(r.join("taurscribe.json")).ok())
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}
pub(super) fn save(config: &HelperConfig) -> AppResult<()> {
    let dir = root()?;
    std::fs::create_dir_all(&dir)?;
    std::fs::write(
        dir.join("taurscribe.json"),
        serde_json::to_vec_pretty(config).map_err(|e| e.to_string())?,
    )?;
    Ok(())
}

// ── Download ─────────────────────────────────────────────────────────────────

pub(super) fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect()
}

/// Checks the download and pulls the one program out of it.
pub(super) fn extract_binary(zip_bytes: &[u8], expected_sha: &str, inner: &str, to: &Path) -> AppResult<()> {
    if sha256_hex(zip_bytes) != expected_sha {
        return Err("The Syncthing download didn't match its published checksum, so it wasn't used.".into());
    }
    let mut archive = zip::ZipArchive::new(std::io::Cursor::new(zip_bytes)).map_err(|e| e.to_string())?;
    let mut file = archive
        .by_name(inner)
        .map_err(|_| "The Syncthing download is missing the program.")?;
    let temp = to.with_extension("part");
    {
        let mut out = std::fs::File::create(&temp)?;
        std::io::copy(&mut file, &mut out)?;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&temp, std::fs::Permissions::from_mode(0o755))?;
    }
    std::fs::rename(&temp, to)?;
    Ok(())
}

pub(super) async fn download(app: &AppHandle) -> AppResult<()> {
    let (file, sha, inner) = asset()
        .ok_or("One-click syncing isn't available on this computer yet. Choose a folder you sync yourself instead.")?;
    let url = format!("https://github.com/syncthing/syncthing/releases/download/{VERSION}/{file}");
    let response = reqwest::Client::new()
        .get(&url)
        .send()
        .await
        .map_err(|e| format!("Couldn't download Syncthing: {e}"))?
        .error_for_status()
        .map_err(|e| format!("Couldn't download Syncthing: {e}"))?;
    let total = response.content_length().unwrap_or(0);
    let mut bytes = Vec::with_capacity(total as usize);
    let mut stream = response.bytes_stream();
    use futures_util::StreamExt;
    let mut last = Instant::now();
    while let Some(chunk) = stream.next().await {
        bytes.extend_from_slice(&chunk.map_err(|e| format!("The Syncthing download stopped: {e}"))?);
        if last.elapsed() > Duration::from_millis(200) {
            last = Instant::now();
            let _ = app.emit(crate::events::SYNC_SETUP_PROGRESS, (bytes.len() as u64, total));
        }
    }
    let dir = root()?;
    std::fs::create_dir_all(&dir)?;
    let to = binary()?;
    tauri::async_runtime::spawn_blocking(move || extract_binary(&bytes, sha, inner, &to)).await??;
    Ok(())
}

// ── The helper process ───────────────────────────────────────────────────────

pub(super) struct Running {
    pub(crate) child: Child,
    pub(crate) port: u16,
    pub(crate) api_key: String,
    pub(crate) my_id: String,
}

pub(super) static HELPER: Mutex<Option<Running>> = Mutex::new(None);

fn free_port() -> AppResult<u16> {
    Ok(std::net::TcpListener::bind("127.0.0.1:0")?.local_addr()?.port())
}

/// Whether a running process is a copy of our Syncthing helper.
pub(super) fn is_our_helper(exe: Option<&Path>, bin: &Path) -> bool {
    let Some(exe) = exe else { return false };
    let canon = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    exe == bin || canon(exe) == canon(bin)
}

/// Stops Syncthing copies an earlier Taurscribe left running. That happens
/// when the app was force-quit or replaced by an install while syncing: the
/// leftover holds Syncthing's database lock, so a new one can't start and
/// this computer never shows up to pair. Only one Taurscribe runs at a time,
/// so any copy of our helper not started by this run is a leftover.
pub(super) fn stop_leftovers(bin: &Path) {
    let Ok(mut sys) = sysinfo::System::new() else {
        return;
    };
    let refresh = sysinfo::ProcessRefreshKind::nothing().with_exe(sysinfo::UpdateKind::OnlyIfNotSet);
    sys.refresh_processes_specifics(sysinfo::ProcessesToUpdate::All, true, refresh);
    // One this run already started (two starts racing) isn't a leftover.
    let own = HELPER
        .lock_or_recover()
        .as_ref()
        .map(|r| sysinfo::Pid::from_u32(r.child.id()));
    let leftovers: Vec<sysinfo::Pid> = sys
        .processes()
        .iter()
        .filter(|(pid, p)| own.is_none_or(|own| **pid != own && p.parent() != Some(own)))
        .filter(|(_, p)| is_our_helper(p.exe(), bin))
        .map(|(pid, _)| *pid)
        .collect();
    if leftovers.is_empty() {
        return;
    }
    log::warn!(
        "[SYNC] Stopping {} Syncthing process(es) left by an earlier run",
        leftovers.len()
    );
    for pid in &leftovers {
        if let Some(p) = sys.process(*pid) {
            p.kill();
        }
    }
    // Give them a moment to exit and release the lock.
    for _ in 0..20 {
        sys.refresh_processes_specifics(sysinfo::ProcessesToUpdate::Some(&leftovers), true, refresh);
        if leftovers.iter().all(|pid| sys.process(*pid).is_none()) {
            return;
        }
        std::thread::sleep(Duration::from_millis(150));
    }
    log::warn!("[SYNC] A leftover Syncthing process didn't exit");
}

fn command(bin: &Path) -> Command {
    let mut c = Command::new(bin);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    c.stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    c
}

pub(super) async fn api(
    port: u16,
    key: &str,
    method: reqwest::Method,
    path: &str,
    body: Option<serde_json::Value>,
) -> AppResult<serde_json::Value> {
    let mut req = reqwest::Client::new()
        .request(method, format!("http://127.0.0.1:{port}{path}"))
        .header("X-API-Key", key)
        .timeout(Duration::from_secs(10));
    if let Some(b) = body {
        req = req.json(&b);
    }
    let res = req
        .send()
        .await
        .map_err(|e| format!("Syncthing isn't answering: {e}"))?;
    let status = res.status();
    let text = res.text().await.map_err(|e| format!("Syncthing isn't answering: {e}"))?;
    if !status.is_success() {
        return Err(format!("Syncthing said {status}: {text}").into());
    }
    parse_reply(&text)
}

/// Syncthing answers config changes (PATCH, PUT) with an empty body.
fn parse_reply(text: &str) -> AppResult<serde_json::Value> {
    if text.trim().is_empty() {
        return Ok(serde_json::Value::Null);
    }
    Ok(serde_json::from_str(text)?)
}

pub(super) fn running() -> Option<(u16, String, String)> {
    HELPER
        .lock_or_recover()
        .as_ref()
        .map(|r| (r.port, r.api_key.clone(), r.my_id.clone()))
}

/// Starts the helper (if installed and on) and makes sure its settings are ours.
pub(super) async fn start(folder: &Path) -> AppResult<()> {
    if running().is_some() {
        return Ok(());
    }
    let bin = binary()?;
    if !bin.is_file() {
        return Err("Syncthing isn't installed yet.".into());
    }
    {
        let bin = bin.clone();
        let _ = tokio::task::spawn_blocking(move || stop_leftovers(&bin)).await;
    }
    let mut config = load();
    if config.api_key.is_empty() {
        config.api_key = format!("{:032x}", rand::random::<u128>());
        save(&config)?;
    }
    let home = root()?.join("home");
    if !home.join("config.xml").is_file() {
        let status = command(&bin)
            .arg("generate")
            .arg(format!("--home={}", home.display()))
            .status()?;
        if !status.success() {
            return Err("Syncthing couldn't set itself up.".into());
        }
    }
    let port = free_port()?;
    let child = command(&bin)
        .arg("serve")
        .arg(format!("--home={}", home.display()))
        .args(["--no-browser", "--no-restart", "--no-upgrade"])
        .arg(format!("--gui-address=127.0.0.1:{port}"))
        .arg(format!("--gui-apikey={}", config.api_key))
        .arg(format!("--log-file={}", home.join("syncthing.log").display()))
        .spawn()?;
    let key = config.api_key.clone();
    *HELPER.lock_or_recover() = Some(Running {
        child,
        port,
        api_key: key.clone(),
        my_id: String::new(),
    });
    // Wait for it to answer.
    let mut my_id = String::new();
    for _ in 0..60 {
        if let Ok(v) = api(port, &key, reqwest::Method::GET, "/rest/system/status", None).await {
            my_id = v["myID"].as_str().unwrap_or_default().to_string();
            break;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    if my_id.is_empty() {
        stop();
        return Err("Syncthing didn't start.".into());
    }
    if let Some(r) = HELPER.lock_or_recover().as_mut() {
        r.my_id = my_id.clone();
    }
    let me = crate::meeting_sync::this_device();
    configure_or_stop(port, &key, &my_id, &me.name, folder, &config).await?;
    super::beacon::start(my_id, me.name, me.platform);
    super::watch_requests();
    Ok(())
}

/// Makes a just-started helper ours: quiet options, this computer's name and
/// the shared folder. If any step fails the helper is stopped: left running,
/// a retry would find it "running" and skip this setup, reporting success
/// with no folder shared.
pub(super) async fn configure_or_stop(
    port: u16,
    key: &str,
    my_id: &str,
    name: &str,
    folder: &Path,
    config: &HelperConfig,
) -> AppResult<()> {
    let result = configure(port, key, my_id, name, folder, config).await;
    if result.is_err() {
        stop();
    }
    result
}

pub(super) async fn configure(port: u16, key: &str, my_id: &str, name: &str, folder: &Path, config: &HelperConfig) -> AppResult<()> {
    // Private, quiet and ours to update.
    api(
        port,
        key,
        reqwest::Method::PATCH,
        "/rest/config/options",
        Some(serde_json::json!({
            "urAccepted": -1,
            "crashReportingEnabled": false,
            "startBrowser": false,
            "autoUpgradeIntervalH": 0
        })),
    )
    .await?;
    api(
        port,
        key,
        reqwest::Method::PATCH,
        &format!("/rest/config/devices/{my_id}"),
        Some(serde_json::json!({ "name": name })),
    )
    .await?;
    std::fs::create_dir_all(folder)?;
    let devices: Vec<_> = config
        .paired
        .keys()
        .map(|id| serde_json::json!({ "deviceID": id }))
        .collect();
    api(
        port,
        key,
        reqwest::Method::PUT,
        &format!("/rest/config/folders/{FOLDER_ID}"),
        Some(serde_json::json!({
            "id": FOLDER_ID,
            "label": "Taurscribe",
            "path": folder.to_string_lossy(),
            "type": "sendreceive",
            "devices": devices,
        })),
    )
    .await?;
    Ok(())
}

/// Stops the helper (when Taurscribe quits or syncing is turned off).
pub fn stop() {
    if let Some(mut r) = HELPER.lock_or_recover().take() {
        let _ = r.child.kill();
        let _ = r.child.wait();
    }
}

#[cfg(test)]
mod reply_tests {
    use super::parse_reply;

    #[test]
    fn an_empty_reply_to_a_config_change_is_success() {
        assert_eq!(parse_reply("").unwrap(), serde_json::Value::Null);
        assert_eq!(parse_reply(" \n").unwrap(), serde_json::Value::Null);
        assert_eq!(parse_reply("{\"myID\":\"A\"}").unwrap()["myID"], "A");
        assert!(parse_reply("not json").is_err());
    }
}
