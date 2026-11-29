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
use std::collections::HashMap;
use std::path::PathBuf;
#[cfg(test)]
use std::path::Path;
#[cfg(test)]
use std::process::Command;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter};

/// Where computers say hello (UDP broadcast).
const BEACON_PORT: u16 = 21135;
const BEACON_EVERY: Duration = Duration::from_secs(5);
/// A computer not heard from for this long drops off the nearby list.
const NEARBY_FOR: Duration = Duration::from_secs(20);

#[path = "syncthing_helper.rs"]
mod helper;

pub use helper::stop;
use helper::{api, asset, binary, download, load, running, save, start, FOLDER_ID, HelperConfig};

#[cfg(test)]
use helper::{
    configure_or_stop, extract_binary, is_our_helper, root, sha256_hex, stop_leftovers, Running, HELPER,
    VERSION,
};

/// The folder synced between computers when Taurscribe sets it up.
pub fn default_folder() -> Option<PathBuf> {
    dirs::home_dir().map(|h| h.join("Taurscribe Sync"))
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
    /// A beacon thread is running. Cleared when it stops (sync turned off),
    /// so turning sync on again starts a new one, but never two at once.
    static RUNNING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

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

    /// Whether this call may start the beacon thread: none is running.
    pub(super) fn claim_start() -> bool {
        RUNNING
            .compare_exchange(false, true, std::sync::atomic::Ordering::SeqCst, std::sync::atomic::Ordering::SeqCst)
            .is_ok()
    }

    /// The beacon thread has stopped; the next start may run a new one.
    pub(super) fn finished() {
        RUNNING.store(false, std::sync::atomic::Ordering::SeqCst);
    }

    /// Says hello every few seconds and listens for the others.
    pub fn start(my_id: String, name: String, platform: String) {
        if !claim_start() {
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
                finished();
                return;
            };
            let _ = socket.set_broadcast(true);
            let _ = socket.set_read_timeout(Some(Duration::from_millis(500)));
            let mut last = Instant::now() - BEACON_EVERY;
            let mut buf = [0u8; 2048];
            loop {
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
                finished();
                // Sync was turned on again while this loop was ending: that
                // start saw this beacon still claimed and didn't start one,
                // so keep serving rather than leave none.
                if running().is_none() || !claim_start() {
                    break;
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
    /// Paired computers only (see `peer_state`): "up_to_date", "sending",
    /// "waiting" (it hasn't accepted yet), "never" (never connected),
    /// "unreachable" or "paused".
    pub state: String,
    /// When Syncthing last had it connected (RFC 3339); None if never.
    pub last_seen: Option<String>,
    /// Items it still needs from this computer.
    pub need_items: u64,
}

/// What a paired computer is doing, from Syncthing's connection, stats and
/// completion answers for it.
fn peer_state(connection: &serde_json::Value, completion: &serde_json::Value, last_seen: Option<&str>) -> &'static str {
    if connection["paused"].as_bool() == Some(true) {
        return "paused";
    }
    if connection["connected"].as_bool() != Some(true) {
        return if last_seen.is_some() { "unreachable" } else { "never" };
    }
    if completion["remoteState"].as_str() == Some("notSharing") {
        return "waiting";
    }
    if completion["needItems"].as_u64().unwrap_or(0) > 0 {
        return "sending";
    }
    "up_to_date"
}

/// Syncthing's lastSeen, or None for its "never" (the Unix epoch).
fn seen_at(stats: &serde_json::Value) -> Option<String> {
    let at = stats["lastSeen"].as_str()?;
    let t = chrono::DateTime::parse_from_rfc3339(at).ok()?;
    (t.timestamp() > 86_400).then(|| t.with_timezone(&chrono::Utc).to_rfc3339())
}

/// The folder's own errors, as "file: why" lines (at most 20).
fn folder_errors(db_status: &serde_json::Value, errors: &serde_json::Value) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    if let Some(e) = db_status["error"].as_str().filter(|e| !e.is_empty()) {
        out.push(e.to_string());
    }
    for e in errors["errors"].as_array().into_iter().flatten().take(20) {
        let path = e["path"].as_str().unwrap_or("");
        let why = e["error"].as_str().unwrap_or("");
        out.push(if path.is_empty() {
            why.to_string()
        } else {
            format!("{path}: {why}")
        });
    }
    out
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
    /// Syncthing's state for the shared folder: "idle", "scanning", "syncing", "error"…
    pub folder_state: String,
    /// Items this computer is still receiving.
    pub receiving: u64,
    /// Files Syncthing couldn't sync, and why.
    pub folder_errors: Vec<String>,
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
    let stats = api(port, &key, reqwest::Method::GET, "/rest/stats/device", None)
        .await
        .unwrap_or_default();
    let get = |path: String| {
        let key = key.clone();
        async move {
            api(port, &key, reqwest::Method::GET, &path, None)
                .await
                .unwrap_or_default()
        }
    };
    let db = get(format!("/rest/db/status?folder={FOLDER_ID}")).await;
    let errors = get(format!("/rest/folder/errors?folder={FOLDER_ID}")).await;
    s.folder_state = db["state"].as_str().unwrap_or("").to_string();
    s.receiving = db["needTotalItems"].as_u64().unwrap_or(0);
    s.folder_errors = folder_errors(&db, &errors);
    let nearby = beacon::nearby();
    for (id, name) in &config.paired {
        let connection = &connections["connections"][id];
        let last_seen = seen_at(&stats[id]);
        let completion = if connection["connected"].as_bool() == Some(true) {
            get(format!("/rest/db/completion?folder={FOLDER_ID}&device={id}")).await
        } else {
            serde_json::Value::Null
        };
        s.paired.push(Peer {
            state: peer_state(connection, &completion, last_seen.as_deref()).to_string(),
            need_items: completion["needItems"].as_u64().unwrap_or(0),
            last_seen,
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
            connected: connection["connected"].as_bool().unwrap_or(false),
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
        s.requests = requests_from(&pending, &config, &nearby);
    }
    s
}

/// The computers asking to pair, from Syncthing's pending-devices answer:
/// leaves out ones already paired or that the user said "Not now" to.
fn requests_from(pending: &serde_json::Value, config: &HelperConfig, nearby: &[beacon::Hello]) -> Vec<Peer> {
    let Some(map) = pending.as_object() else {
        return Vec::new();
    };
    map.iter()
        .filter(|(id, _)| !config.paired.contains_key(*id) && !config.ignored.contains(*id))
        .map(|(id, info)| {
            let hello = nearby.iter().find(|h| &h.st == id);
            Peer {
                id: id.clone(),
                name: hello
                    .map(|h| h.name.clone())
                    .or_else(|| {
                        info["name"]
                            .as_str()
                            .filter(|n| !n.trim().is_empty())
                            .map(str::to_string)
                    })
                    .unwrap_or_else(|| format!("Computer {}", &id[..7.min(id.len())])),
                platform: hello.map(|h| h.platform.clone()).unwrap_or_default(),
                ..Default::default()
            }
        })
        .collect()
}

/// Set at launch so the request watcher can tell the window.
static APP: OnceLock<AppHandle> = OnceLock::new();

/// Request ids the watcher has already announced, so each one is told once.
fn newly_asking(seen: &mut std::collections::HashSet<String>, now: &[Peer]) -> Vec<Peer> {
    let fresh: Vec<Peer> = now.iter().filter(|p| !seen.contains(&p.id)).cloned().collect();
    seen.retain(|id| now.iter().any(|p| &p.id == id));
    seen.extend(fresh.iter().map(|p| p.id.clone()));
    fresh
}

/// Watches for other computers asking to pair while syncing runs, and tells
/// the window (`sync-pair-requests`, the full current list) whenever the list
/// changes, so the user sees the request without opening Settings → Sync.
fn watch_requests() {
    static STARTED: OnceLock<()> = OnceLock::new();
    if STARTED.set(()).is_err() {
        return;
    }
    tauri::async_runtime::spawn(async {
        let mut seen = std::collections::HashSet::new();
        let mut last: Vec<String> = Vec::new();
        loop {
            tokio::time::sleep(Duration::from_secs(4)).await;
            let Some((port, key, _)) = running() else {
                continue;
            };
            let Ok(pending) = api(port, &key, reqwest::Method::GET, "/rest/cluster/pending/devices", None).await else {
                continue;
            };
            let now = requests_from(&pending, &load(), &beacon::nearby());
            let fresh = newly_asking(&mut seen, &now);
            let ids: Vec<String> = now.iter().map(|p| p.id.clone()).collect();
            if ids == last {
                continue;
            }
            last = ids;
            let Some(app) = APP.get() else { continue };
            let _ = app.emit(crate::events::SYNC_PAIR_REQUESTS, &now);
            if !fresh.is_empty() {
                log::info!("[SYNC] {} computer(s) asking to pair", fresh.len());
                if let Some(w) = tauri::Manager::get_webview_window(app, "main") {
                    let _ = w.request_user_attention(Some(tauri::UserAttentionType::Informational));
                }
            }
        }
    });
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
    let _ = APP.set(app.clone());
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

/// Makes Syncthing try a paired computer again now instead of after its
/// back-off: pausing and resuming a device drops its wait and dials it.
/// Waits up to 10 s for it to connect.
async fn redial(port: u16, key: &str, id: &str) -> AppResult<bool> {
    let connected = |c: &serde_json::Value| c["connections"][id]["connected"].as_bool() == Some(true);
    let now = api(port, key, reqwest::Method::GET, "/rest/system/connections", None).await?;
    if connected(&now) {
        return Ok(true);
    }
    api(
        port,
        key,
        reqwest::Method::POST,
        &format!("/rest/system/pause?device={id}"),
        None,
    )
    .await?;
    tokio::time::sleep(Duration::from_millis(300)).await;
    api(
        port,
        key,
        reqwest::Method::POST,
        &format!("/rest/system/resume?device={id}"),
        None,
    )
    .await?;
    for _ in 0..20 {
        tokio::time::sleep(Duration::from_millis(500)).await;
        let now = api(port, key, reqwest::Method::GET, "/rest/system/connections", None).await?;
        if connected(&now) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Reconnect: try to reach one paired computer now.
#[tauri::command]
pub async fn sync_setup_reconnect(id: String) -> AppResult<SetupStatus> {
    let (port, key, _) = running().ok_or("Syncing isn't running.")?;
    let name = load().paired.get(&id).cloned().ok_or("That computer isn't paired.")?;
    if !redial(port, &key, &id).await? {
        return Err(
            format!("Couldn't reach {name}. Check that it's turned on, online, and has Taurscribe open.").into(),
        );
    }
    crate::meeting_sync::request_sync();
    Ok(status().await)
}

/// Refresh: look over the folder again, try every paired computer that
/// isn't connected, and run a meeting sync pass.
#[tauri::command]
pub async fn sync_setup_refresh() -> AppResult<SetupStatus> {
    let (port, key, _) = running().ok_or("Syncing isn't running.")?;
    api(
        port,
        &key,
        reqwest::Method::POST,
        &format!("/rest/db/scan?folder={FOLDER_ID}"),
        None,
    )
    .await?;
    let ids: Vec<String> = load().paired.into_keys().collect();
    let tries = ids.iter().map(|id| redial(port, &key, id));
    let _ = futures_util::future::join_all(tries).await;
    crate::meeting_sync::request_sync();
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
pub fn resume_at_launch(app: AppHandle) {
    let _ = APP.set(app);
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
    fn only_our_own_syncthing_binary_counts_as_a_leftover() {
        let dir = std::env::temp_dir().join(format!("taurscribe-st-{:016x}", rand::random::<u64>()));
        std::fs::create_dir_all(&dir).unwrap();
        let bin = dir.join("syncthing");
        std::fs::write(&bin, b"").unwrap();
        assert!(is_our_helper(Some(&bin), &bin));
        // The same file reached through a different spelling of its path.
        assert!(is_our_helper(Some(&dir.join(".").join("syncthing")), &bin));
        // A Syncthing the user installed themselves is left alone.
        assert!(!is_our_helper(Some(Path::new("/opt/homebrew/bin/syncthing")), &bin));
        assert!(!is_our_helper(None, &bin));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_leftover_helper_is_stopped_before_a_new_one_starts() {
        let dir = std::env::temp_dir().join(format!("taurscribe-st-{:016x}", rand::random::<u64>()));
        std::fs::create_dir_all(&dir).unwrap();
        let bin = dir.join("syncthing");
        std::fs::copy("/bin/sleep", &bin).unwrap();
        let mut leftover = Command::new(&bin).arg("30").spawn().unwrap();
        let mut other = Command::new("/bin/sleep").arg("30").spawn().unwrap();
        std::thread::sleep(Duration::from_millis(200));
        stop_leftovers(&bin);
        assert!(
            leftover.try_wait().unwrap().is_some(),
            "the leftover helper should be stopped"
        );
        assert!(other.try_wait().unwrap().is_none(), "other processes are left alone");
        let _ = other.kill();
        let _ = other.wait();
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_download_that_doesnt_match_its_checksum_is_refused() {
        let dir = std::env::temp_dir().join(format!("taurscribe-st-{:016x}", rand::random::<u64>()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut zip_bytes = Vec::new();
        {
            let mut w = zip::ZipWriter::new(std::io::Cursor::new(&mut zip_bytes));
            w.start_file("pkg/syncthing", zip::write::SimpleFileOptions::default())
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
    fn a_paired_computer_reads_as_what_it_is_doing() {
        use serde_json::json;
        let on = json!({ "connected": true, "paused": false });
        let off = json!({ "connected": false, "paused": false });
        let seen = Some("2026-11-23T16:10:07+00:00");
        let done = json!({ "remoteState": "valid", "needItems": 0 });
        assert_eq!(peer_state(&on, &done, seen), "up_to_date");
        assert_eq!(
            peer_state(&on, &json!({ "remoteState": "valid", "needItems": 12 }), seen),
            "sending"
        );
        // Connected, but it hasn't accepted the folder on its side yet.
        assert_eq!(
            peer_state(&on, &json!({ "remoteState": "notSharing", "needItems": 40 }), seen),
            "waiting"
        );
        assert_eq!(peer_state(&off, &serde_json::Value::Null, seen), "unreachable");
        assert_eq!(peer_state(&off, &serde_json::Value::Null, None), "never");
        assert_eq!(
            peer_state(
                &json!({ "connected": false, "paused": true }),
                &serde_json::Value::Null,
                seen
            ),
            "paused"
        );
        // No answer for it at all (Syncthing restarting): not reachable, not a crash.
        assert_eq!(
            peer_state(&serde_json::Value::Null, &serde_json::Value::Null, None),
            "never"
        );
    }

    #[test]
    fn syncthings_never_seen_date_reads_as_never() {
        use serde_json::json;
        assert_eq!(seen_at(&json!({ "lastSeen": "1969-12-31T19:00:00-05:00" })), None);
        assert_eq!(
            seen_at(&json!({ "lastSeen": "2026-11-23T16:10:07-05:00" })).as_deref(),
            Some("2026-11-23T21:10:07+00:00")
        );
        assert_eq!(seen_at(&serde_json::Value::Null), None);
    }

    #[test]
    fn folder_errors_name_the_file_and_the_reason() {
        use serde_json::json;
        let db = json!({ "state": "error", "error": "folder marker missing" });
        let errors = json!({ "errors": [
            { "path": "meetings/m1/audio.ogg", "error": "permission denied" },
            { "path": "", "error": "disk full" },
        ] });
        assert_eq!(
            folder_errors(&db, &errors),
            [
                "folder marker missing",
                "meetings/m1/audio.ogg: permission denied",
                "disk full"
            ]
        );
        assert!(folder_errors(&json!({ "error": "" }), &json!({ "errors": null })).is_empty());
    }

    #[test]
    fn pair_requests_leave_out_paired_and_turned_down_computers() {
        let id = |c: char| std::iter::repeat_n(c, 56).collect::<String>();
        let pending = serde_json::json!({
            id('A'): { "name": "Abdullah's MacBook Air", "address": "10.0.0.72:22000" },
            id('B'): { "name": "Already paired" },
            id('C'): { "name": "Turned down" },
            id('D'): { "name": "" },
        });
        let mut config = HelperConfig::default();
        config.paired.insert(id('B'), "Desk".into());
        config.ignored.push(id('C'));
        let nearby = [beacon::Hello {
            taurscribe: 1,
            st: id('D'),
            name: "Windows laptop".into(),
            platform: "windows".into(),
        }];
        let mut got: Vec<(String, String)> = requests_from(&pending, &config, &nearby)
            .into_iter()
            .map(|p| (p.name, p.platform))
            .collect();
        got.sort();
        assert_eq!(
            got,
            [
                ("Abdullah's MacBook Air".to_string(), String::new()),
                ("Windows laptop".to_string(), "windows".to_string()),
            ]
        );
        assert!(requests_from(&serde_json::Value::Null, &config, &nearby).is_empty());
    }

    #[test]
    fn each_pair_request_is_announced_once() {
        let peer = |id: &str| Peer {
            id: id.into(),
            name: id.into(),
            ..Default::default()
        };
        let mut seen = std::collections::HashSet::new();
        let ids = |v: Vec<Peer>| v.into_iter().map(|p| p.id).collect::<Vec<_>>();
        assert_eq!(ids(newly_asking(&mut seen, &[peer("air")])), ["air"]);
        // Still asking a few seconds later: not announced again.
        assert!(newly_asking(&mut seen, &[peer("air")]).is_empty());
        assert_eq!(ids(newly_asking(&mut seen, &[peer("air"), peer("pc")])), ["pc"]);
        // Once a request goes away (accepted or withdrawn), asking again is news.
        assert!(newly_asking(&mut seen, &[]).is_empty());
        assert_eq!(ids(newly_asking(&mut seen, &[peer("air")])), ["air"]);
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
            // The folder's health comes from Syncthing's own answers.
            assert!(!s.folder_state.is_empty(), "no folder state");
            assert!(s.folder_errors.is_empty(), "{:?}", s.folder_errors);
            // Refresh with no paired computers just looks the folder over again.
            let s = sync_setup_refresh().await.unwrap();
            assert!(s.running && s.paired.is_empty());
            assert!(sync_setup_reconnect("X".repeat(56)).await.is_err());
        });
        stop();
        assert!(running().is_none());
        let _ = std::fs::remove_dir_all(crate::storage::app_data_root().unwrap());
        let _ = std::fs::remove_dir_all(crate::test_profile::settings_dir().unwrap());
        let _ = std::fs::remove_dir_all(folder);
    }
}

#[cfg(test)]
mod helper_lifecycle_tests {
    use super::*;

    /// These tests share the process-wide HELPER and beacon flag.
    static SERIAL: Mutex<()> = Mutex::new(());

    /// A stand-in for a Syncthing child: a local `sleep`, never Syncthing.
    #[cfg(unix)]
    fn dummy_helper() -> Running {
        Running {
            child: Command::new("/bin/sleep").arg("30").spawn().unwrap(),
            port: 0,
            api_key: "test".into(),
            my_id: "TEST-ID".into(),
        }
    }

    #[test]
    fn the_beacon_starts_again_after_sync_is_turned_off_and_on_but_never_twice() {
        let _serial = SERIAL.lock_or_recover();
        beacon::finished();
        // Turning sync on starts the beacon; a second start meanwhile doesn't.
        assert!(beacon::claim_start());
        assert!(!beacon::claim_start(), "two beacons at once");
        // Turning sync off ends the beacon thread's loop, which clears the claim.
        stop();
        beacon::finished();
        // Turning it on again starts a new one.
        assert!(beacon::claim_start(), "discovery stays off after re-enabling sync");
        beacon::finished();
    }

    /// A local server that answers every request with 500, standing in for a
    /// Syncthing that rejects a config change. Bound to 127.0.0.1 only.
    fn failing_api() -> u16 {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            use std::io::{Read, Write};
            for mut conn in listener.incoming().flatten() {
                let mut buf = [0u8; 4096];
                let _ = conn.set_read_timeout(Some(Duration::from_secs(2)));
                let _ = conn.read(&mut buf);
                let _ = conn.write_all(b"HTTP/1.1 500 Internal Server Error\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
            }
        });
        port
    }

    #[cfg(unix)]
    #[test]
    fn a_failed_configuration_stops_the_helper_so_a_retry_sets_everything_up() {
        let _serial = SERIAL.lock_or_recover();
        let port = failing_api();
        let mut helper = dummy_helper();
        helper.port = port;
        let pid = helper.child.id();
        *HELPER.lock_or_recover() = Some(helper);
        let folder = std::env::temp_dir().join(format!("taurscribe-sync-cfg-{:016x}", rand::random::<u64>()));
        let result = tauri::async_runtime::block_on(configure_or_stop(
            port,
            "test",
            "TEST-ID",
            "This Mac",
            &folder,
            &HelperConfig::default(),
        ));
        let _ = std::fs::remove_dir_all(&folder);
        assert!(result.is_err(), "Syncthing's 500 is reported");
        assert!(running().is_none(), "a half-set-up helper is left recorded as running");
        // Its process is gone too (stop() kills and waits for it).
        let alive = std::process::Command::new("/bin/kill").args(["-0", &pid.to_string()]).status().unwrap();
        assert!(!alive.success(), "the helper process is still running");
    }

    #[cfg(unix)]
    #[test]
    fn stopping_the_helper_ends_its_process() {
        // What every exit runs (lib.rs release_outside_resources, also the
        // Windows factory reset's own exit): the child must be gone.
        let _serial = SERIAL.lock_or_recover();
        let helper = dummy_helper();
        let pid = helper.child.id();
        *HELPER.lock_or_recover() = Some(helper);
        stop();
        assert!(running().is_none());
        let alive = std::process::Command::new("/bin/kill").args(["-0", &pid.to_string()]).status().unwrap();
        assert!(!alive.success(), "the helper process is still running");
    }
}
