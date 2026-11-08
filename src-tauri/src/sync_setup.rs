//! One-click syncing: Taurscribe sets up Syncthing to move the sync folder
//! between your computers.
//!
//! - **Install**: downloads a pinned Syncthing release from its GitHub page and
//!   checks it against the published SHA-256 (kept here) before running it.
//!   It runs as you, from Taurscribe's data folder: no admin password. Usage
//!   reports and crash reports are turned off.
//! - **Run**: a background helper with its own settings, its web page on
//!   127.0.0.1 only, behind a random key. Taurscribe stops it when it quits.
//! - **Find**: every Taurscribe with syncing on says hello on the local network
//!   (a small UDP broadcast with its name and Syncthing ID), so the other
//!   computers can list it. macOS asks once to allow finding local devices.
//! - **Pair**: you press Pair on one computer; the other shows "… wants to
//!   sync" and you press Accept there. Strangers on the same Wi-Fi can't join
//!   without that. After that they sync wherever they are (Syncthing relays,
//!   end-to-end encrypted).
use crate::error::AppResult;
use crate::lock::Recover as _;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter};

const VERSION: &str = "v2.1.7";
/// Shared by every Taurscribe computer, so paired computers meet in it.
const FOLDER_ID: &str = "taurscribe";
/// Where computers say hello (UDP broadcast).
const BEACON_PORT: u16 = 21135;
const BEACON_EVERY: Duration = Duration::from_secs(5);
/// A computer not heard from for this long drops off the nearby list.
const NEARBY_FOR: Duration = Duration::from_secs(20);

/// The release file for this computer and its published SHA-256
/// (github.com/syncthing/syncthing/releases/tag/v2.1.7, sha256sum.txt.asc).
fn asset() -> Option<(&'static str, &'static str, &'static str)> {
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

fn root() -> AppResult<PathBuf> {
    Ok(crate::storage::app_data_root()?.join("syncthing"))
}
fn binary() -> AppResult<PathBuf> {
    Ok(root()?.join(if cfg!(windows) { "syncthing.exe" } else { "syncthing" }))
}

/// The folder synced between computers when Taurscribe sets it up.
pub fn default_folder() -> Option<PathBuf> {
    dirs::home_dir().map(|h| h.join("Taurscribe Sync"))
}

#[derive(Serialize, Deserialize, Clone, Default)]
struct HelperConfig {
    enabled: bool,
    api_key: String,
    /// Computers paired with (Syncthing IDs) and their names.
    #[serde(default)]
    paired: HashMap<String, String>,
    /// Requests you turned down.
    #[serde(default)]
    ignored: Vec<String>,
}

fn load() -> HelperConfig {
    root()
        .ok()
        .and_then(|r| std::fs::read(r.join("taurscribe.json")).ok())
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}
fn save(config: &HelperConfig) -> AppResult<()> {
    let dir = root()?;
    std::fs::create_dir_all(&dir)?;
    std::fs::write(
        dir.join("taurscribe.json"),
        serde_json::to_vec_pretty(config).map_err(|e| e.to_string())?,
    )?;
    Ok(())
}

// ── Download ─────────────────────────────────────────────────────────────────

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect()
}

/// Checks the download and pulls the one program out of it.
fn extract_binary(zip_bytes: &[u8], expected_sha: &str, inner: &str, to: &Path) -> AppResult<()> {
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

async fn download(app: &AppHandle) -> AppResult<()> {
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

struct Running {
    child: Child,
    port: u16,
    api_key: String,
    my_id: String,
}

static HELPER: Mutex<Option<Running>> = Mutex::new(None);

fn free_port() -> AppResult<u16> {
    Ok(std::net::TcpListener::bind("127.0.0.1:0")?.local_addr()?.port())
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

async fn api(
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
    let text = res.text().await.unwrap_or_default();
    if !status.is_success() {
        return Err(format!("Syncthing said {status}: {text}").into());
    }
    Ok(serde_json::from_str(&text).unwrap_or(serde_json::Value::Null))
}

fn running() -> Option<(u16, String, String)> {
    HELPER
        .lock_or_recover()
        .as_ref()
        .map(|r| (r.port, r.api_key.clone(), r.my_id.clone()))
}

/// Starts the helper (if installed and on) and makes sure its settings are ours.
async fn start(folder: &Path) -> AppResult<()> {
    if running().is_some() {
        return Ok(());
    }
    let bin = binary()?;
    if !bin.is_file() {
        return Err("Syncthing isn't installed yet.".into());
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
    // Private, quiet and ours to update.
    api(
        port,
        &key,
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
    let me = crate::meeting_sync::this_device();
    api(
        port,
        &key,
        reqwest::Method::PATCH,
        &format!("/rest/config/devices/{my_id}"),
        Some(serde_json::json!({ "name": me.name })),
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
        &key,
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
    beacon::start(my_id, me.name, me.platform);
    Ok(())
}

/// Stops the helper (when Taurscribe quits or syncing is turned off).
pub fn stop() {
    if let Some(mut r) = HELPER.lock_or_recover().take() {
        let _ = r.child.kill();
        let _ = r.child.wait();
    }
}

// ── Finding each other ───────────────────────────────────────────────────────

mod beacon {
    use super::*;

    #[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
    pub struct Hello {
        pub taurscribe: u32,
        /// Syncthing ID.
        pub st: String,
        pub name: String,
        pub platform: String,
    }

    pub fn parse(bytes: &[u8]) -> Option<Hello> {
        let hello: Hello = serde_json::from_slice(bytes).ok()?;
        (hello.taurscribe == 1 && hello.st.len() >= 50 && hello.st.len() <= 70 && !hello.name.trim().is_empty())
            .then_some(hello)
    }

    static SEEN: Mutex<Option<HashMap<String, (Hello, Instant)>>> = Mutex::new(None);
    static STARTED: OnceLock<()> = OnceLock::new();

    pub fn nearby() -> Vec<Hello> {
        let mut seen = SEEN.lock_or_recover();
        let map = seen.get_or_insert_with(HashMap::new);
        map.retain(|_, (_, at)| at.elapsed() < NEARBY_FOR);
        let mut out: Vec<_> = map.values().map(|(h, _)| h.clone()).collect();
        out.sort_by(|a, b| a.name.cmp(&b.name));
        out
    }

    pub fn note(hello: Hello, my_id: &str) {
        if hello.st == my_id {
            return;
        }
        SEEN.lock_or_recover()
            .get_or_insert_with(HashMap::new)
            .insert(hello.st.clone(), (hello, Instant::now()));
    }

    /// Says hello every few seconds and listens for the others.
    pub fn start(my_id: String, name: String, platform: String) {
        if STARTED.set(()).is_err() {
            return;
        }
        let hello = serde_json::to_vec(&Hello {
            taurscribe: 1,
            st: my_id.clone(),
            name,
            platform,
        })
        .unwrap_or_default();
        std::thread::spawn(move || {
            let Ok(socket) = std::net::UdpSocket::bind(("0.0.0.0", BEACON_PORT)) else {
                log::warn!("[SYNC] Couldn't listen for nearby computers on port {BEACON_PORT}");
                return;
            };
            let _ = socket.set_broadcast(true);
            let _ = socket.set_read_timeout(Some(Duration::from_millis(500)));
            let mut last = Instant::now() - BEACON_EVERY;
            let mut buf = [0u8; 2048];
            while running().is_some() {
                if last.elapsed() >= BEACON_EVERY {
                    last = Instant::now();
                    let _ = socket.send_to(&hello, ("255.255.255.255", BEACON_PORT));
                }
                if let Ok((n, _)) = socket.recv_from(&mut buf) {
                    if let Some(h) = parse(&buf[..n]) {
                        note(h, &my_id);
                    }
                }
            }
        });
    }

    #[cfg(test)]
    pub fn reset() {
        *SEEN.lock_or_recover() = None;
    }
}

// ── Status and commands ──────────────────────────────────────────────────────

#[derive(Serialize, Clone, Debug, Default)]
pub struct Peer {
    pub id: String,
    pub name: String,
    pub platform: String,
    pub paired: bool,
    pub connected: bool,
}

#[derive(Serialize, Clone, Debug, Default)]
pub struct SetupStatus {
    /// One-click setup works on this computer.
    pub available: bool,
    pub installed: bool,
    pub running: bool,
    pub folder: Option<String>,
    /// Paired computers, connected or not.
    pub paired: Vec<Peer>,
    /// Taurscribe computers on this network not paired yet.
    pub nearby: Vec<Peer>,
    /// Computers asking to sync with this one.
    pub requests: Vec<Peer>,
    pub error: Option<String>,
}

async fn status() -> SetupStatus {
    let config = load();
    let mut s = SetupStatus {
        available: asset().is_some(),
        installed: binary().map(|b| b.is_file()).unwrap_or(false),
        folder: default_folder().map(|f| f.to_string_lossy().into_owned()),
        ..Default::default()
    };
    let Some((port, key, _my_id)) = running() else {
        return s;
    };
    s.running = true;
    let connections = api(port, &key, reqwest::Method::GET, "/rest/system/connections", None)
        .await
        .unwrap_or_default();
    let nearby = beacon::nearby();
    let name_of = |id: &str| -> String {
        config
            .paired
            .get(id)
            .cloned()
            .or_else(|| nearby.iter().find(|h| h.st == id).map(|h| h.name.clone()))
            .unwrap_or_else(|| format!("Computer {}", &id[..7.min(id.len())]))
    };
    for (id, name) in &config.paired {
        s.paired.push(Peer {
            id: id.clone(),
            name: nearby
                .iter()
                .find(|h| &h.st == id)
                .map(|h| h.name.clone())
                .unwrap_or_else(|| name.clone()),
            platform: nearby
                .iter()
                .find(|h| &h.st == id)
                .map(|h| h.platform.clone())
                .unwrap_or_default(),
            paired: true,
            connected: connections["connections"][id]["connected"].as_bool().unwrap_or(false),
        });
    }
    for h in &nearby {
        if !config.paired.contains_key(&h.st) {
            s.nearby.push(Peer {
                id: h.st.clone(),
                name: h.name.clone(),
                platform: h.platform.clone(),
                ..Default::default()
            });
        }
    }
    if let Ok(pending) = api(port, &key, reqwest::Method::GET, "/rest/cluster/pending/devices", None).await {
        if let Some(map) = pending.as_object() {
            for id in map.keys() {
                if config.paired.contains_key(id) || config.ignored.contains(id) {
                    continue;
                }
                s.requests.push(Peer {
                    id: id.clone(),
                    name: name_of(id),
                    platform: nearby
                        .iter()
                        .find(|h| &h.st == id)
                        .map(|h| h.platform.clone())
                        .unwrap_or_default(),
                    ..Default::default()
                });
            }
        }
    }
    s
}

/// Adds a computer and shares the folder with it (Pair, or Accept).
async fn add_peer(id: &str, name: &str) -> AppResult<()> {
    let (port, key, my_id) = running().ok_or("Syncing isn't running.")?;
    if id == my_id || id.len() < 50 {
        return Err("That isn't another computer.".into());
    }
    api(
        port,
        &key,
        reqwest::Method::PUT,
        &format!("/rest/config/devices/{id}"),
        Some(serde_json::json!({ "deviceID": id, "name": name, "addresses": ["dynamic"] })),
    )
    .await?;
    let folder = api(
        port,
        &key,
        reqwest::Method::GET,
        &format!("/rest/config/folders/{FOLDER_ID}"),
        None,
    )
    .await?;
    let mut devices = folder["devices"].as_array().cloned().unwrap_or_default();
    if !devices.iter().any(|d| d["deviceID"] == id) {
        devices.push(serde_json::json!({ "deviceID": id }));
        api(
            port,
            &key,
            reqwest::Method::PATCH,
            &format!("/rest/config/folders/{FOLDER_ID}"),
            Some(serde_json::json!({ "devices": devices })),
        )
        .await?;
    }
    let mut config = load();
    config.paired.insert(id.to_string(), name.to_string());
    config.ignored.retain(|x| x != id);
    save(&config)?;
    Ok(())
}

/// Installs Syncthing if needed, starts it, and points Taurscribe's sync
/// folder at the folder it shares.
#[tauri::command]
pub async fn sync_setup_enable(app: AppHandle) -> AppResult<SetupStatus> {
    if !binary()?.is_file() {
        download(&app).await?;
    }
    let folder = default_folder().ok_or("Couldn't find your home folder.")?;
    start(&folder).await?;
    let mut config = load();
    config.enabled = true;
    save(&config)?;
    crate::meeting_sync::use_folder(&folder)?;
    Ok(status().await)
}

/// Stops the helper and turns one-click syncing off. The folder and the
/// meetings in it stay where they are.
#[tauri::command]
pub async fn sync_setup_disable() -> AppResult<SetupStatus> {
    stop();
    let mut config = load();
    config.enabled = false;
    save(&config)?;
    Ok(status().await)
}

#[tauri::command]
pub async fn sync_setup_status() -> SetupStatus {
    status().await
}

/// Pair with a computer nearby; it shows a request to accept.
#[tauri::command]
pub async fn sync_setup_pair(id: String, name: String) -> AppResult<SetupStatus> {
    add_peer(&id, &name).await?;
    Ok(status().await)
}

/// Accept a computer's request to sync.
#[tauri::command]
pub async fn sync_setup_accept(id: String, name: String) -> AppResult<SetupStatus> {
    add_peer(&id, &name).await?;
    Ok(status().await)
}

/// Turn down a request; it isn't shown again.
#[tauri::command]
pub async fn sync_setup_ignore(id: String) -> AppResult<SetupStatus> {
    let mut config = load();
    if !config.ignored.contains(&id) {
        config.ignored.push(id);
    }
    save(&config)?;
    Ok(status().await)
}

/// At launch: starts the helper again if one-click syncing is on.
pub fn resume_at_launch() {
    if !load().enabled {
        return;
    }
    tauri::async_runtime::spawn(async {
        if let Some(folder) = default_folder() {
            if let Err(e) = start(&folder).await {
                log::warn!("[SYNC] Couldn't start Syncthing: {e}");
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_download_that_doesnt_match_its_checksum_is_refused() {
        let dir = std::env::temp_dir().join(format!("taurscribe-st-{:016x}", rand::random::<u64>()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut zip_bytes = Vec::new();
        {
            let mut w = zip::ZipWriter::new(std::io::Cursor::new(&mut zip_bytes));
            w.start_file("pkg/syncthing", zip::write::FileOptions::default())
                .unwrap();
            std::io::Write::write_all(&mut w, b"#!/bin/sh\necho ok\n").unwrap();
            w.finish().unwrap();
        }
        let good = sha256_hex(&zip_bytes);
        let to = dir.join("syncthing");
        assert!(extract_binary(&zip_bytes, &"0".repeat(64), "pkg/syncthing", &to).is_err());
        assert!(!to.exists());
        assert!(extract_binary(&zip_bytes, &good, "pkg/missing", &to).is_err());
        extract_binary(&zip_bytes, &good, "pkg/syncthing", &to).unwrap();
        assert_eq!(std::fs::read(&to).unwrap(), b"#!/bin/sh\necho ok\n");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&to).unwrap().permissions().mode() & 0o111, 0o111);
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn hellos_from_other_taurscribes_are_listed_and_others_ignored() {
        beacon::reset();
        let id = |c: char| std::iter::repeat_n(c, 56).collect::<String>();
        let hello =
            |st: &str, name: &str| format!(r#"{{"taurscribe":1,"st":"{st}","name":"{name}","platform":"windows"}}"#);
        for bytes in [
            hello(&id('A'), "Windows laptop"),
            hello(&id('M'), "This Mac"),
            hello(&id('B'), " "),
            hello("short", "Bad id"),
            "not json".into(),
            r#"{"taurscribe":2,"st":"x","name":"Future"}"#.into(),
        ] {
            if let Some(h) = beacon::parse(bytes.as_bytes()) {
                beacon::note(h, &id('M'));
            }
        }
        let names: Vec<_> = beacon::nearby().into_iter().map(|h| h.name).collect();
        assert_eq!(names, ["Windows laptop"]);
        beacon::reset();
    }

    #[test]
    fn every_supported_platform_has_a_pinned_checksum() {
        if let Some((file, sha, inner)) = asset() {
            assert!(file.contains(VERSION) && inner.contains(VERSION));
            assert_eq!(sha.len(), 64);
            assert!(sha.chars().all(|c| c.is_ascii_hexdigit()));
        }
    }

    /// Real Syncthing: `TAURSCRIBE_TEST_MODE=1 TAURSCRIBE_TEST_PROFILE=<name>
    /// TAURSCRIBE_SYNCTHING_BIN=<syncthing binary>`. Starts the helper in that
    /// throwaway profile, checks its settings, and stops it.
    #[test]
    #[ignore]
    fn the_helper_starts_private_with_the_shared_folder() {
        let Ok(bin) = std::env::var("TAURSCRIBE_SYNCTHING_BIN") else {
            return;
        };
        assert!(
            crate::test_profile::identifier().unwrap().is_some(),
            "needs a test profile"
        );
        let dir = root().unwrap();
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::copy(bin, binary().unwrap()).unwrap();
        let folder = std::env::temp_dir().join(format!("taurscribe-st-folder-{:016x}", rand::random::<u64>()));
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            start(&folder).await.unwrap();
            let (port, key, my_id) = running().unwrap();
            assert!(my_id.len() > 50);
            let options = api(port, &key, reqwest::Method::GET, "/rest/config/options", None)
                .await
                .unwrap();
            assert_eq!(options["urAccepted"], -1);
            assert_eq!(options["crashReportingEnabled"], false);
            let f = api(
                port,
                &key,
                reqwest::Method::GET,
                &format!("/rest/config/folders/{FOLDER_ID}"),
                None,
            )
            .await
            .unwrap();
            assert_eq!(f["path"].as_str().unwrap(), folder.to_string_lossy());
            // Starting again is a no-op; a stranger's ID can't be "this computer".
            start(&folder).await.unwrap();
            assert!(add_peer(&my_id, "me").await.is_err());
            let s = status().await;
            assert!(s.running && s.installed);
        });
        stop();
        assert!(running().is_none());
        let _ = std::fs::remove_dir_all(crate::storage::app_data_root().unwrap());
        let _ = std::fs::remove_dir_all(crate::test_profile::settings_dir().unwrap());
        let _ = std::fs::remove_dir_all(folder);
    }
}
