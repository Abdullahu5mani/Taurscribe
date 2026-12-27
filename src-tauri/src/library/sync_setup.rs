//! One-click syncing: Taurscribe sets up Syncthing to move the sync folder
//! between your computers.
//!
//! - **Install**: downloads a pinned Syncthing release from its GitHub page and
//!   checks it against the published SHA-256 (kept here) before running it.
//!   It runs as you, from Taurscribe's data folder: no admin password. Usage
//!   reports and crash reports are turned off.
//! - **Run**: a background helper with its own settings, its web page on
//!   127.0.0.1 only, behind a random key. Taurscribe stops it when it quits.
//!   It syncs on a port of its own (chosen once, never Syncthing's 22000) and
//!   announces itself on Taurscribe's local discovery port (21136, not
//!   Syncthing's 21027), so a Syncthing you run yourself keeps its ports.
//! - **Find**: every Taurscribe with syncing on says hello on the local network
//!   (a small UDP broadcast with its name and Syncthing ID), so the other
//!   computers can list it. macOS asks once to allow finding local devices.
//! - **Pair**: you press Pair on one computer; the other shows "… wants to
//!   sync" and you press Accept there. Strangers on the same Wi-Fi can't join
//!   without that. After that they sync wherever they are (Syncthing relays,
//!   end-to-end encrypted).
use crate::app::error::AppResult;
use crate::app::lock::Recover as _;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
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

mod helper;

pub use helper::stop;
use helper::{
    api, asset, binary, ensure_installed_and_started, load, running, start, stop_async, stop_generation, update_config,
    HelperConfig, FOLDER_ID,
};

#[cfg(test)]
use helper::{
    extract_binary, finish_starting, is_our_helper, load_in, root, run_serialized_start, sha256_hex, stop_leftovers,
    stop_with, update_config_in, HelperState, Running, HELPER, VERSION,
};

/// Tests that start, stop or replace the process-wide helper take this first,
/// so one test's stop() can't end another's helper.
#[cfg(test)]
pub(crate) static HELPER_TEST_SERIAL: Mutex<()> = Mutex::new(());

/// Lets tests elsewhere in the crate put a stand-in process in the helper slot.
#[cfg(test)]
pub(crate) mod test_helper {
    use super::*;

    pub(crate) fn set_running(child: std::process::Child) {
        *HELPER.lock_or_recover() = Some(HelperState::Running(Running {
            child,
            port: 0,
            api_key: "test".into(),
            my_id: "TEST-ID".into(),
        }));
    }

    pub(crate) fn running_port() -> Option<u16> {
        running().map(|(port, _, _)| port)
    }

    pub(crate) fn is_recorded() -> bool {
        HELPER.lock_or_recover().is_some()
    }

    pub(crate) async fn enable_with_folder(
        folder: &Path,
        start_helper: impl std::future::Future<Output = AppResult<()>>,
        save_enabled: impl FnOnce() -> AppResult<()>,
    ) -> AppResult<()> {
        super::enable_with_folder(folder, start_helper, |_| Ok(()), save_enabled).await
    }
}

/// The folder synced between computers when Taurscribe sets it up.
pub fn default_folder() -> Option<PathBuf> {
    dirs::home_dir().map(|h| h.join("Taurscribe Sync"))
}

/// A Syncthing device ID as Syncthing writes it: 56 base32 characters, or
/// those in eight dash-separated groups of seven. IDs go into REST paths and
/// queries, so nothing else (no '/', '.', '?', '#', '&' or spaces) is allowed.
pub(crate) fn is_valid_device_id(id: &str) -> bool {
    let base32 = |c: char| c.is_ascii_uppercase() || ('2'..='7').contains(&c);
    match id.len() {
        56 => id.chars().all(base32),
        63 => id.split('-').count() == 8 && id.split('-').all(|g| g.len() == 7 && g.chars().all(base32)),
        _ => false,
    }
}

fn check_device_id(id: &str) -> AppResult<()> {
    if is_valid_device_id(id) {
        Ok(())
    } else {
        Err("That isn't a Syncthing device ID.".into())
    }
}

// ── Finding each other ───────────────────────────────────────────────────────

pub(crate) mod beacon {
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
        (hello.taurscribe == 1 && is_valid_device_id(&hello.st) && !hello.name.trim().is_empty()).then_some(hello)
    }

    static SEEN: Mutex<Option<HashMap<String, (Hello, Instant)>>> = Mutex::new(None);
    /// At most this many computers are remembered, so a flood of hellos on
    /// the network can't grow the list without end.
    const SEEN_MAX: usize = 64;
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
        let mut seen = SEEN.lock_or_recover();
        let map = seen.get_or_insert_with(HashMap::new);
        map.retain(|_, (_, at)| at.elapsed() < NEARBY_FOR);
        if map.len() >= SEEN_MAX && !map.contains_key(&hello.st) {
            return;
        }
        map.insert(hello.st.clone(), (hello, Instant::now()));
    }

    /// Whether this call may start the beacon thread: none is running.
    pub(super) fn claim_start() -> bool {
        RUNNING
            .compare_exchange(
                false,
                true,
                std::sync::atomic::Ordering::SeqCst,
                std::sync::atomic::Ordering::SeqCst,
            )
            .is_ok()
    }

    /// The beacon thread has stopped; the next start may run a new one.
    pub(super) fn finished() {
        RUNNING.store(false, std::sync::atomic::Ordering::SeqCst);
    }

    #[cfg(test)]
    pub(super) fn is_running() -> bool {
        RUNNING.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Says hello every few seconds and listens for the others.
    pub fn start(my_id: String, name: String, platform: String) {
        start_on(BEACON_PORT, my_id, name, platform);
    }

    pub(super) fn start_on(port: u16, my_id: String, name: String, platform: String) -> bool {
        if !claim_start() {
            return false;
        }
        let hello = serde_json::to_vec(&Hello {
            taurscribe: 1,
            st: my_id.clone(),
            name,
            platform,
        })
        .unwrap_or_default();
        std::thread::spawn(move || {
            /// Gives the claim back however the thread ends (a panic included),
            /// so discovery can start again; only while this thread holds it.
            struct Claim {
                held: bool,
            }
            impl Drop for Claim {
                fn drop(&mut self) {
                    if self.held {
                        finished();
                    }
                }
            }
            let mut claim = Claim { held: true };
            let Ok(socket) = std::net::UdpSocket::bind(("0.0.0.0", port)) else {
                log::warn!("[SYNC] Couldn't listen for nearby computers on port {port}");
                return;
            };
            let _ = socket.set_broadcast(true);
            let _ = socket.set_read_timeout(Some(Duration::from_millis(500)));
            // None: say hello at once. (Subtracting from Instant::now() panics
            // when the computer started less than BEACON_EVERY ago.)
            let mut last: Option<Instant> = None;
            let mut buf = [0u8; 2048];
            loop {
                while running().is_some() {
                    if last.is_none_or(|t| t.elapsed() >= BEACON_EVERY) {
                        last = Some(Instant::now());
                        if port != 0 {
                            let _ = socket.send_to(&hello, ("255.255.255.255", port));
                        }
                    }
                    if let Ok((n, _)) = socket.recv_from(&mut buf) {
                        if let Some(h) = parse(&buf[..n]) {
                            note(h, &my_id);
                        }
                    }
                }
                claim.held = false;
                finished();
                // Sync was turned on again while this loop was ending: that
                // start saw this beacon still claimed and didn't start one,
                // so keep serving rather than leave none.
                if running().is_none() || !claim_start() {
                    break;
                }
                claim.held = true;
            }
        });
        true
    }

    /// Tests that use the shared nearby list take this first.
    #[cfg(test)]
    pub(crate) static TEST_SERIAL: Mutex<()> = Mutex::new(());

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
    status_with(running(), &load()).await
}

async fn status_with(running_helper: Option<(u16, String, String)>, config: &HelperConfig) -> SetupStatus {
    let mut s = SetupStatus {
        available: asset().is_some(),
        installed: binary().map(|b| b.is_file()).unwrap_or(false),
        folder: default_folder().map(|f| f.to_string_lossy().into_owned()),
        ..Default::default()
    };
    let Some((port, key, _my_id)) = running_helper else {
        return s;
    };
    s.running = true;
    let db_path = format!("/rest/db/status?folder={FOLDER_ID}");
    let errors_path = format!("/rest/folder/errors?folder={FOLDER_ID}");
    let (connections_res, stats_res, db_res, errors_res, pending_res) = tokio::join!(
        api(port, &key, reqwest::Method::GET, "/rest/system/connections", None),
        api(port, &key, reqwest::Method::GET, "/rest/stats/device", None),
        api(port, &key, reqwest::Method::GET, &db_path, None),
        api(port, &key, reqwest::Method::GET, &errors_path, None),
        api(port, &key, reqwest::Method::GET, "/rest/cluster/pending/devices", None),
    );
    let nearby = beacon::nearby();

    match (connections_res, stats_res) {
        (Ok(connections), Ok(stats)) => {
            let paired_entries: Vec<(&String, &String)> = config.paired.iter().collect();
            let completions = futures_util::future::join_all(paired_entries.iter().map(|(id, _)| {
                let connected = connections["connections"][*id]["connected"].as_bool() == Some(true);
                let path = format!("/rest/db/completion?folder={FOLDER_ID}&device={id}");
                let key = key.clone();
                async move {
                    if connected {
                        api(port, &key, reqwest::Method::GET, &path, None)
                            .await
                            .unwrap_or_default()
                    } else {
                        serde_json::Value::Null
                    }
                }
            }))
            .await;

            for ((id, name), completion) in paired_entries.into_iter().zip(completions) {
                let connection = &connections["connections"][id];
                let last_seen = seen_at(&stats[id]);
                let hello = nearby.iter().find(|h| &h.st == id);
                s.paired.push(Peer {
                    state: peer_state(connection, &completion, last_seen.as_deref()).to_string(),
                    need_items: completion["needItems"].as_u64().unwrap_or(0),
                    last_seen,
                    id: id.clone(),
                    name: hello.map(|h| h.name.clone()).unwrap_or_else(|| name.clone()),
                    platform: hello.map(|h| h.platform.clone()).unwrap_or_default(),
                    paired: true,
                    connected: connection["connected"].as_bool().unwrap_or(false),
                });
            }
        }
        (Err(e), _) | (_, Err(e)) => {
            s.error = Some(e.to_string());
            for (id, name) in &config.paired {
                let hello = nearby.iter().find(|h| &h.st == id);
                s.paired.push(Peer {
                    id: id.clone(),
                    name: hello.map(|h| h.name.clone()).unwrap_or_else(|| name.clone()),
                    platform: hello.map(|h| h.platform.clone()).unwrap_or_default(),
                    paired: true,
                    ..Default::default()
                });
            }
        }
    }

    match (db_res, errors_res) {
        (Ok(db), Ok(errors)) => {
            s.folder_state = db["state"].as_str().unwrap_or("").to_string();
            s.receiving = db["needTotalItems"].as_u64().unwrap_or(0);
            s.folder_errors = folder_errors(&db, &errors);
        }
        (Err(e), _) | (_, Err(e)) => {
            s.error.get_or_insert_with(|| e.to_string());
        }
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
    if let Ok(pending) = pending_res {
        s.requests = requests_from(&pending, config, &nearby);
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
            let _ = app.emit(crate::app::events::SYNC_PAIR_REQUESTS, &now);
            if !fresh.is_empty() {
                log::info!("[SYNC] {} computer(s) asking to pair", fresh.len());
                if let Some(w) = tauri::Manager::get_webview_window(app, "main") {
                    let _ = w.request_user_attention(Some(tauri::UserAttentionType::Informational));
                }
            }
        }
    });
}

fn peer_lock() -> &'static tokio::sync::Mutex<()> {
    static LOCK: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| tokio::sync::Mutex::new(()))
}

/// Adds a computer and shares the folder with it (Pair, or Accept).
async fn add_peer(id: &str, name: &str) -> AppResult<()> {
    let _peer_guard = peer_lock().lock().await;
    let (port, key, my_id) = running().ok_or("Syncing isn't running.")?;
    check_device_id(id)?;
    if id == my_id {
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
    update_config(|config| {
        config.paired.insert(id.to_string(), name.to_string());
        config.ignored.retain(|x| x != id);
    })?;
    Ok(())
}

async fn enable_with_folder<F>(
    folder: &Path,
    start_helper: impl std::future::Future<Output = AppResult<()>>,
    use_folder_fn: F,
    save_enabled: impl FnOnce() -> AppResult<()>,
) -> AppResult<()>
where
    F: FnOnce(&Path) -> AppResult<()> + Send + 'static,
{
    let generation = stop_generation();
    start_helper.await?;
    // Pointing sync at the folder waits for a running pass; keep that off the async workers.
    let owned = folder.to_path_buf();
    let used = tauri::async_runtime::spawn_blocking(move || use_folder_fn(&owned))
        .await
        .map_err(crate::app::error::AppError::from)
        .and_then(|r| r);
    if let Err(e) = used {
        stop_async().await;
        return Err(e);
    }
    // Turned off (or the app quit) while this was starting: stay off.
    if stop_generation() != generation {
        return Err("Syncing was turned off before it finished starting.".into());
    }
    if let Err(e) = save_enabled() {
        stop_async().await;
        return Err(e);
    }
    Ok(())
}

/// Installs Syncthing if needed, starts it, and points Taurscribe's sync
/// folder at the folder it shares.
#[tauri::command]
pub async fn sync_setup_enable(app: AppHandle) -> AppResult<SetupStatus> {
    let _ = APP.set(app.clone());
    let folder = default_folder().ok_or("Couldn't find your home folder.")?;
    let generation = stop_generation();
    enable_with_folder(
        &folder,
        ensure_installed_and_started(&app, &folder),
        crate::library::meeting_sync::use_folder,
        // Checked again under the config lock: a stop that lands after the
        // check above leaves this off (and sync_setup_disable saves off after it stops).
        move || update_config(|c| c.enabled = stop_generation() == generation).map(|_| ()),
    )
    .await?;
    Ok(status().await)
}

/// Syncing was pointed at `folder` by hand. One-click syncing only shares its
/// own folder, so pointing elsewhere stops the helper and turns it off;
/// otherwise it would go on syncing the old folder while Settings shows its
/// computers as up to date. Blocking: call off the async workers.
pub(crate) fn folder_chosen(folder: &Path) -> AppResult<()> {
    let canon = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    if default_folder().is_some_and(|d| canon(&d) == canon(folder)) {
        return Ok(());
    }
    // Only while one-click syncing is on (the helper runs only then).
    if !load().enabled {
        return Ok(());
    }
    log::info!("[SYNC] Sync folder changed by hand; turning one-click syncing off");
    stop();
    update_config(|config| config.enabled = false)?;
    Ok(())
}

/// Stops the helper and turns one-click syncing off. The folder and the
/// meetings in it stay where they are.
#[tauri::command]
pub async fn sync_setup_disable() -> AppResult<SetupStatus> {
    stop_async().await;
    update_config(|config| config.enabled = false)?;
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
    check_device_id(id)?;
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
    crate::library::meeting_sync::request_sync();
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
    crate::library::meeting_sync::request_sync();
    Ok(status().await)
}

/// Turn down a request; it isn't shown again.
#[tauri::command]
pub async fn sync_setup_ignore(id: String) -> AppResult<SetupStatus> {
    check_device_id(&id)?;
    update_config(|config| {
        if !config.ignored.contains(&id) {
            config.ignored.push(id);
        }
    })?;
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
        // A busy machine can take a while to start a program, or to end one.
        let within_10_s = |done: &mut dyn FnMut() -> bool| {
            (0..200).any(|_| {
                done() || {
                    std::thread::sleep(Duration::from_millis(50));
                    false
                }
            })
        };
        let pid = sysinfo::Pid::from_u32(leftover.id());
        let mut sys = sysinfo::System::new().unwrap();
        let refresh = sysinfo::ProcessRefreshKind::nothing().with_exe(sysinfo::UpdateKind::Always);
        assert!(
            within_10_s(&mut || {
                sys.refresh_processes_specifics(sysinfo::ProcessesToUpdate::Some(&[pid]), true, refresh);
                is_our_helper(sys.process(pid).and_then(|p| p.exe()), &bin)
            }),
            "the leftover helper should be running"
        );
        stop_leftovers(&bin);
        assert!(
            within_10_s(&mut || leftover.try_wait().unwrap().is_some()),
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
        let _serial = beacon::TEST_SERIAL.lock_or_recover();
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
            id('A'): { "name": "Sam's MacBook Air", "address": "192.168.1.20:22000" },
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
                ("Sam's MacBook Air".to_string(), String::new()),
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
            crate::app::test_profile::identifier().unwrap().is_some(),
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
        let _ = std::fs::remove_dir_all(crate::library::storage::app_data_root().unwrap());
        let _ = std::fs::remove_dir_all(crate::app::test_profile::settings_dir().unwrap());
        let _ = std::fs::remove_dir_all(folder);
    }

    #[test]
    fn status_fetches_endpoints_and_peer_completions_concurrently() {
        use std::io::{Read, Write};
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;

        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let in_flight = Arc::new(AtomicUsize::new(0));
        let max_in_flight = Arc::new(AtomicUsize::new(0));
        let in_flight_srv = Arc::clone(&in_flight);
        let max_srv = Arc::clone(&max_in_flight);

        let peer_a = "A".repeat(56);
        let peer_b = "B".repeat(56);
        let connections_body = serde_json::json!({
            "connections": {
                peer_a.clone(): { "connected": true, "paused": false },
                peer_b.clone(): { "connected": true, "paused": false },
            }
        })
        .to_string();

        std::thread::spawn(move || {
            for mut conn in listener.incoming().flatten().take(7) {
                let in_flight = Arc::clone(&in_flight_srv);
                let max_in_flight = Arc::clone(&max_srv);
                let connections_body = connections_body.clone();
                std::thread::spawn(move || {
                    let mut buf = [0u8; 4096];
                    let _ = conn.set_read_timeout(Some(Duration::from_secs(2)));
                    let n = conn.read(&mut buf).unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let path = req.split_whitespace().nth(1).unwrap_or("");
                    let active = in_flight.fetch_add(1, Ordering::SeqCst) + 1;
                    max_in_flight.fetch_max(active, Ordering::SeqCst);
                    std::thread::sleep(Duration::from_millis(150));
                    in_flight.fetch_sub(1, Ordering::SeqCst);

                    let body = if path.starts_with("/rest/system/connections") {
                        connections_body
                    } else if path.starts_with("/rest/db/status") {
                        r#"{"state":"idle","needTotalItems":0}"#.to_string()
                    } else if path.starts_with("/rest/db/completion") {
                        r#"{"remoteState":"valid","needItems":0}"#.to_string()
                    } else {
                        "{}".to_string()
                    };
                    let reply = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = conn.write_all(reply.as_bytes());
                });
            }
        });

        let mut cfg = HelperConfig::default();
        cfg.paired.insert(peer_a, "Desk Mac".into());
        cfg.paired.insert(peer_b, "Laptop".into());
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let started = Instant::now();
        let s = rt.block_on(status_with(Some((port, "k".into(), "me".into())), &cfg));
        let elapsed = started.elapsed();

        assert!(s.running);
        assert_eq!(s.folder_state, "idle");
        assert_eq!(s.paired.len(), 2);
        assert!(s.paired.iter().all(|p| p.connected && p.state == "up_to_date"));
        assert!(
            max_in_flight.load(Ordering::SeqCst) >= 3,
            "expected concurrent status GETs, max_in_flight={}",
            max_in_flight.load(Ordering::SeqCst)
        );
        assert!(
            elapsed < Duration::from_millis(900),
            "7 requests at 150ms took {:?} (expected ~300ms concurrently, not >=1050ms sequentially)",
            elapsed
        );
    }

    #[test]
    fn failed_status_calls_report_error_instead_of_never_connected() {
        use std::io::{Read, Write};

        let run_with = |expected: usize, fail_prefix: &'static str, peer_id: String| -> SetupStatus {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let port = listener.local_addr().unwrap().port();
            let connections_body = serde_json::json!({
                "connections": {
                    peer_id.clone(): { "connected": true, "paused": false },
                }
            })
            .to_string();

            let server = std::thread::spawn(move || {
                for mut conn in listener.incoming().flatten().take(expected) {
                    let mut buf = [0u8; 4096];
                    let _ = conn.set_read_timeout(Some(Duration::from_secs(2)));
                    let n = conn.read(&mut buf).unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let path = req.split_whitespace().nth(1).unwrap_or("");
                    let reply = if path.starts_with(fail_prefix) {
                        "HTTP/1.1 500 Internal Server Error\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                            .to_string()
                    } else {
                        let body = if path.starts_with("/rest/system/connections") {
                            connections_body.as_str()
                        } else if path.starts_with("/rest/db/status") {
                            r#"{"state":"syncing","needTotalItems":3,"error":"disk full"}"#
                        } else if path.starts_with("/rest/db/completion") {
                            r#"{"remoteState":"valid","needItems":0}"#
                        } else {
                            "{}"
                        };
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            body.len(),
                            body
                        )
                    };
                    let _ = conn.write_all(reply.as_bytes());
                }
            });

            let mut cfg = HelperConfig::default();
            cfg.paired.insert(peer_id, "Desk Mac".into());
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            let status = rt.block_on(status_with(Some((port, "k".into(), "me".into())), &cfg));
            server.join().unwrap();
            status
        };

        for fail_prefix in ["/rest/system/connections", "/rest/stats/device"] {
            let s = run_with(5, fail_prefix, "P".repeat(56));
            assert!(s.running);
            assert!(
                s.error.as_deref().is_some_and(|e| e.contains("500")),
                "expected error for {fail_prefix}, got {:?}",
                s.error
            );
            assert_eq!(s.paired.len(), 1);
            assert_eq!(s.paired[0].name, "Desk Mac");
            assert!(s.paired[0].paired);
            assert!(!s.paired[0].connected);
            assert_eq!(s.paired[0].state, "");
            assert_eq!(s.paired[0].last_seen, None);
            assert_eq!(s.paired[0].need_items, 0);
        }

        for fail_prefix in ["/rest/db/status", "/rest/folder/errors"] {
            let s = run_with(6, fail_prefix, "Q".repeat(56));
            assert!(s.running);
            assert!(
                s.error.as_deref().is_some_and(|e| e.contains("500")),
                "expected error for {fail_prefix}, got {:?}",
                s.error
            );
            assert!(s.folder_state.is_empty());
            assert_eq!(s.receiving, 0);
            assert!(s.folder_errors.is_empty());
            assert_eq!(s.paired.len(), 1);
            assert!(s.paired[0].connected);
            assert_eq!(s.paired[0].state, "up_to_date");
        }
    }
}

#[cfg(test)]
mod helper_lifecycle_tests {
    use super::*;

    /// These tests share the process-wide HELPER and beacon flag (and so do
    /// tests elsewhere that stop the helper).
    use super::HELPER_TEST_SERIAL as SERIAL;

    #[cfg(unix)]
    fn spawn_dummy_child() -> std::process::Child {
        Command::new("/bin/sleep").arg("30").spawn().unwrap()
    }

    #[cfg(windows)]
    fn spawn_dummy_child() -> std::process::Child {
        // By full path: a full test run does not always find it by name.
        let windows = std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into());
        Command::new(std::path::Path::new(&windows).join("System32\\PING.EXE"))
            .args(["-n", "30", "127.0.0.1"])
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap()
    }

    /// A stand-in for a Syncthing child: never Syncthing.
    fn dummy_helper() -> Running {
        Running {
            child: spawn_dummy_child(),
            port: 0,
            api_key: "test".into(),
            my_id: "TEST-ID".into(),
        }
    }

    fn wait_beacon_stopped() {
        let deadline = Instant::now() + Duration::from_secs(3);
        while beacon::is_running() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn the_beacon_starts_again_after_sync_is_turned_off_and_on_but_never_twice() {
        let _serial = SERIAL.lock_or_recover();
        stop();
        wait_beacon_stopped();
        assert!(!beacon::is_running());

        *HELPER.lock_or_recover() = Some(HelperState::Running(dummy_helper()));
        // Turning sync on starts the real beacon thread on an ephemeral port; a second start doesn't.
        assert!(beacon::start_on(0, "TEST-ID".into(), "This Mac".into(), "macos".into()));
        assert!(beacon::is_running());
        assert!(
            !beacon::start_on(0, "TEST-ID".into(), "This Mac".into(), "macos".into()),
            "two beacons at once"
        );
        // Turning sync off ends the beacon thread's loop, which clears RUNNING naturally.
        stop();
        wait_beacon_stopped();
        assert!(
            !beacon::is_running(),
            "beacon thread did not exit and clear RUNNING after stop()"
        );
        // Turning it on again starts a new beacon thread.
        *HELPER.lock_or_recover() = Some(HelperState::Running(dummy_helper()));
        assert!(
            beacon::start_on(0, "TEST-ID".into(), "This Mac".into(), "macos".into()),
            "discovery stays off after re-enabling sync"
        );
        stop();
        wait_beacon_stopped();
        assert!(!beacon::is_running());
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
                let _ = conn
                    .write_all(b"HTTP/1.1 500 Internal Server Error\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
            }
        });
        port
    }

    #[test]
    fn a_failed_configuration_stops_the_helper_so_a_retry_sets_everything_up() {
        let _serial = SERIAL.lock_or_recover();
        let port = failing_api();
        let child = spawn_dummy_child();
        let pid = child.id();
        *HELPER.lock_or_recover() = Some(HelperState::Starting(child));
        let folder = std::env::temp_dir().join(format!("taurscribe-sync-cfg-{:016x}", rand::random::<u64>()));
        let result = tauri::async_runtime::block_on(finish_starting(
            port,
            "test".into(),
            "TEST-ID".into(),
            "This Mac",
            &folder,
            &HelperConfig::default(),
            pid,
        ));
        let _ = std::fs::remove_dir_all(&folder);
        assert!(result.is_err(), "Syncthing's 500 is reported");
        assert!(running().is_none(), "a half-set-up helper is left recorded as running");
        assert!(HELPER.lock_or_recover().is_none());
        #[cfg(unix)]
        {
            let alive = std::process::Command::new("/bin/kill")
                .args(["-0", &pid.to_string()])
                .status()
                .unwrap();
            assert!(!alive.success(), "the helper process is still running");
        }
        let _ = pid;
    }

    #[test]
    fn stopping_the_helper_ends_its_process() {
        // What every exit runs (lib.rs release_outside_resources, also the
        // Windows factory reset's own exit): the child must be gone.
        let _serial = SERIAL.lock_or_recover();
        let helper = dummy_helper();
        let pid = helper.child.id();
        *HELPER.lock_or_recover() = Some(HelperState::Running(helper));
        stop();
        assert!(running().is_none());
        #[cfg(unix)]
        {
            let alive = std::process::Command::new("/bin/kill")
                .args(["-0", &pid.to_string()])
                .status()
                .unwrap();
            assert!(!alive.success(), "the helper process is still running");
        }
        let _ = pid;
    }

    #[test]
    fn starting_helper_is_hidden_from_running_but_reaped_by_stop() {
        let _serial = SERIAL.lock_or_recover();
        let child = spawn_dummy_child();
        let pid = child.id();
        *HELPER.lock_or_recover() = Some(HelperState::Starting(child));
        assert!(running().is_none(), "Starting helper must not be exposed as running");
        stop();
        assert!(HELPER.lock_or_recover().is_none());
        #[cfg(unix)]
        {
            let alive = std::process::Command::new("/bin/kill")
                .args(["-0", &pid.to_string()])
                .status()
                .unwrap();
            assert!(!alive.success(), "Starting child process was not reaped by stop()");
        }
        let _ = pid;
    }

    #[test]
    fn stop_does_not_hold_helper_mutex_while_reaping_child() {
        let _serial = SERIAL.lock_or_recover();
        *HELPER.lock_or_recover() = Some(HelperState::Running(dummy_helper()));
        stop_with(|mut child| {
            let (tx, rx) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let _ = tx.send(running());
            });
            let observed = rx
                .recv_timeout(Duration::from_secs(2))
                .expect("HELPER mutex was held across child reaping");
            assert!(observed.is_none());
            let _ = child.kill();
            let _ = child.wait();
        });
        assert!(HELPER.lock_or_recover().is_none());
    }

    #[test]
    fn concurrent_start_calls_serialize_and_spawn_only_one_helper() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;

        let _serial = SERIAL.lock_or_recover();
        stop();
        let spawns = Arc::new(AtomicUsize::new(0));
        let make_start = || {
            let spawns = Arc::clone(&spawns);
            async move {
                run_serialized_start(|| async move {
                    spawns.fetch_add(1, Ordering::SeqCst);
                    let child = spawn_dummy_child();
                    *HELPER.lock_or_recover() = Some(HelperState::Starting(child));
                    tokio::time::sleep(Duration::from_millis(80)).await;
                    let mut guard = HELPER.lock_or_recover();
                    if let Some(HelperState::Starting(child)) = guard.take() {
                        *guard = Some(HelperState::Running(Running {
                            child,
                            port: 12345,
                            api_key: "k".into(),
                            my_id: "ID".into(),
                        }));
                    }
                    Ok(())
                })
                .await
            }
        };

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let (r1, r2) = rt.block_on(async { tokio::join!(make_start(), make_start()) });
        assert!(r1.is_ok());
        assert!(r2.is_ok());
        assert_eq!(
            spawns.load(Ordering::SeqCst),
            1,
            "concurrent starts spawned more than one helper"
        );
        assert!(running().is_some());
        stop();
        assert!(running().is_none());
    }

    #[test]
    fn enable_stops_helper_and_leaves_disabled_when_use_folder_fails() {
        let _serial = SERIAL.lock_or_recover();
        stop();
        let dir = std::env::temp_dir().join(format!("taurscribe-st-enable-{:016x}", rand::random::<u64>()));
        std::fs::create_dir_all(&dir).unwrap();
        let helper = dummy_helper();
        let pid = helper.child.id();
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let res = rt.block_on(enable_with_folder(
            &dir,
            async move {
                *HELPER.lock_or_recover() = Some(HelperState::Running(helper));
                Ok(())
            },
            |_| Err("folder not writable".into()),
            || update_config_in(&dir, |c| c.enabled = true).map(|_| ()),
        ));
        assert!(res.is_err());
        assert!(
            !load_in(&dir).enabled,
            "config.enabled must not be persisted when use_folder fails"
        );
        assert!(running().is_none(), "helper must be stopped when use_folder fails");
        #[cfg(unix)]
        {
            let alive = std::process::Command::new("/bin/kill")
                .args(["-0", &pid.to_string()])
                .status()
                .unwrap();
            assert!(!alive.success(), "helper process must be killed when use_folder fails");
        }
        let _ = pid;
        let _ = std::fs::remove_dir_all(dir);
    }
}
