//! The Syncthing helper: download it, run it, and talk to its API.
//! Pairing and the status sentences live in the parent module.
use crate::app::error::AppResult;
use crate::app::lock::Recover as _;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::sync::{Mutex, OnceLock};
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
    Ok(crate::library::storage::app_data_root()?.join("syncthing"))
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
    /// The TCP/QUIC port this helper syncs on (0: not chosen yet, as in
    /// configs from before it was chosen). Never Syncthing's own 22000.
    #[serde(default)]
    pub(crate) sync_port: u16,
}

// ── Ports ────────────────────────────────────────────────────────────────────
//
// A Syncthing the user runs themselves keeps Syncthing's defaults: syncing on
// 22000 (TCP and QUIC) and local discovery on 21027 (UDP). Ours stays off both,
// so the two never fight over a port.

/// Syncthing's own sync port.
const SYNCTHING_SYNC_PORT: u16 = 22000;
/// Syncthing's own local discovery port.
const SYNCTHING_DISCOVERY_PORT: u16 = 21027;
/// Where Taurscribe helpers announce themselves to each other on the local
/// network (Syncthing local discovery: IPv4 broadcast and IPv6 multicast).
/// The same on every Taurscribe computer, so they keep finding each other.
pub(super) const LOCAL_DISCOVERY_PORT: u16 = 21136;
/// Syncthing's IPv6 local discovery group, on our port.
const LOCAL_DISCOVERY_MC_GROUP: &str = "[ff12::8384]";
/// Syncthing's public relay pool, which its default listen addresses include.
const RELAYS: &str = "dynamic+https://relays.syncthing.net/endpoint";
/// Where a sync port is picked from: near Syncthing's but clear of it and of
/// its relay (22067) and discovery server (22070) ports.
const SYNC_PORT_RANGE: std::ops::RangeInclusive<u16> = 22100..=22999;

/// A port our helper may sync on: not one a Syncthing uses by default, nor
/// Taurscribe's own discovery ports.
fn usable_sync_port(port: u16) -> bool {
    port >= 1024
        && ![
            SYNCTHING_SYNC_PORT,
            SYNCTHING_DISCOVERY_PORT,
            8384, // Syncthing's web page
            22067,
            22070,
            LOCAL_DISCOVERY_PORT,
            super::BEACON_PORT,
        ]
        .contains(&port)
}

/// Nothing on this computer holds the port for TCP or UDP (QUIC).
fn port_is_free(port: u16) -> bool {
    use std::net::Ipv4Addr;
    std::net::TcpListener::bind((Ipv4Addr::UNSPECIFIED, port)).is_ok()
        && std::net::UdpSocket::bind((Ipv4Addr::UNSPECIFIED, port)).is_ok()
}

/// Keeps the port already chosen while it's still free, so paired computers
/// find this one where they last saw it; otherwise the first free usable
/// candidate.
pub(super) fn choose_sync_port(
    current: u16,
    is_free: impl Fn(u16) -> bool,
    candidates: impl IntoIterator<Item = u16>,
) -> Option<u16> {
    std::iter::once(current)
        .chain(candidates)
        .find(|&p| usable_sync_port(p) && is_free(p))
}

/// Random ports from `SYNC_PORT_RANGE`, then a few the system hands out.
fn sync_port_candidates() -> impl Iterator<Item = u16> {
    let random = std::iter::repeat_with(|| {
        let span = SYNC_PORT_RANGE.end() - SYNC_PORT_RANGE.start() + 1;
        SYNC_PORT_RANGE.start() + rand::random::<u16>() % span
    })
    .take(64);
    let from_system = std::iter::repeat_with(|| {
        std::net::TcpListener::bind("0.0.0.0:0")
            .and_then(|l| l.local_addr())
            .map(|a| a.port())
            .unwrap_or(0)
    })
    .take(8);
    random.chain(from_system)
}

pub(super) fn listen_addresses(port: u16) -> Vec<String> {
    vec![
        format!("tcp://0.0.0.0:{port}"),
        format!("quic://0.0.0.0:{port}"),
        RELAYS.to_string(),
    ]
}

fn local_discovery_mc_addr() -> String {
    format!("{LOCAL_DISCOVERY_MC_GROUP}:{LOCAL_DISCOVERY_PORT}")
}

/// The network part of the helper's settings, for Syncthing's REST API.
/// Global discovery, relays and NAT stay at Syncthing's defaults (on).
pub(super) fn network_options(port: u16) -> serde_json::Value {
    serde_json::json!({
        "listenAddresses": listen_addresses(port),
        "localAnnouncePort": LOCAL_DISCOVERY_PORT,
        "localAnnounceMCAddr": local_discovery_mc_addr(),
    })
}

/// The helper's config.xml with our ports in place of Syncthing's, written
/// before it starts so it never listens on 22000 or 21027 even briefly.
/// None when the file doesn't look as expected; the REST settings applied
/// after start still take over (Syncthing saves them for the next start).
pub(super) fn with_network_settings(xml: &str, port: u16) -> Option<String> {
    let mut out = String::with_capacity(xml.len() + 128);
    let (mut in_options, mut listen, mut ann_port, mut mc_addr) = (false, false, false, false);
    for line in xml.split_inclusive('\n') {
        let trimmed = line.trim();
        let indent = &line[..line.len() - line.trim_start().len()];
        let ending = &line[line.trim_end().len()..];
        if trimmed.starts_with("<options>") || trimmed.starts_with("<options ") {
            in_options = true;
        } else if trimmed.starts_with("</options>") {
            in_options = false;
        } else if in_options && trimmed.starts_with("<listenAddress>") {
            if !listen {
                listen = true;
                for address in listen_addresses(port) {
                    out.push_str(&format!("{indent}<listenAddress>{address}</listenAddress>{ending}"));
                }
            }
            continue;
        } else if in_options && trimmed.starts_with("<localAnnouncePort>") {
            ann_port = true;
            out.push_str(&format!(
                "{indent}<localAnnouncePort>{LOCAL_DISCOVERY_PORT}</localAnnouncePort>{ending}"
            ));
            continue;
        } else if in_options && trimmed.starts_with("<localAnnounceMCAddr>") {
            mc_addr = true;
            out.push_str(&format!(
                "{indent}<localAnnounceMCAddr>{}</localAnnounceMCAddr>{ending}",
                local_discovery_mc_addr()
            ));
            continue;
        }
        out.push_str(line);
    }
    (listen && ann_port && mc_addr).then_some(out)
}

/// Puts our ports into the helper's config.xml (see `with_network_settings`).
fn write_network_settings(home: &Path, port: u16) -> AppResult<()> {
    let path = home.join("config.xml");
    let xml = std::fs::read_to_string(&path)?;
    match with_network_settings(&xml, port) {
        // Syncthing keeps this file owner-only: it holds the API key.
        Some(updated) if updated != xml => crate::library::storage::write_atomic_private(&path, updated.as_bytes())?,
        Some(_) => {}
        None => {
            log::warn!("[SYNC] Syncthing's config.xml looks different than expected; setting its ports after it starts")
        }
    }
    Ok(())
}

/// Syncthing variables (STHOMEDIR, STCONFDIR, STGUIAPIKEY, STMONITORED…) a
/// user's own Syncthing setup may export. Ours is started without them, so it
/// can't pick up that setup's folders, keys or addresses.
fn is_syncthing_env(name: &str) -> bool {
    name.len() > 2 && name.starts_with("ST") && name.bytes().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
}

static CONFIG_LOCK: Mutex<()> = Mutex::new(());
static LIFECYCLE: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();
static HTTP_CLIENT: OnceLock<reqwest::Client> = OnceLock::new();

fn lifecycle_lock() -> &'static tokio::sync::Mutex<()> {
    LIFECYCLE.get_or_init(|| tokio::sync::Mutex::new(()))
}

fn http_client() -> &'static reqwest::Client {
    // Only ever 127.0.0.1: a proxy must never see the API key.
    HTTP_CLIENT.get_or_init(|| reqwest::Client::builder().no_proxy().build().unwrap_or_default())
}

/// The download runs while the lifecycle lock is held, so a stalled
/// connection must give up instead of blocking start and stop forever.
fn download_client() -> &'static reqwest::Client {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(30))
            .read_timeout(Duration::from_secs(60))
            .build()
            .unwrap_or_default()
    })
}

pub(super) fn load_in(dir: &Path) -> HelperConfig {
    std::fs::read(dir.join("taurscribe.json"))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

pub(super) fn load() -> HelperConfig {
    root().map(|r| load_in(&r)).unwrap_or_default()
}

pub(super) fn save_in(dir: &Path, config: &HelperConfig) -> AppResult<()> {
    std::fs::create_dir_all(dir)?;
    let bytes = serde_json::to_vec_pretty(config)?;
    // Holds the helper's API key: this user only.
    crate::library::storage::write_atomic_private(&dir.join("taurscribe.json"), &bytes)?;
    Ok(())
}

fn update_config_if_in(dir: &Path, mutate: impl FnOnce(&mut HelperConfig) -> bool) -> AppResult<HelperConfig> {
    let _guard = CONFIG_LOCK.lock_or_recover();
    let mut config = load_in(dir);
    if mutate(&mut config) {
        save_in(dir, &config)?;
    }
    Ok(config)
}

pub(super) fn update_config_in(dir: &Path, mutate: impl FnOnce(&mut HelperConfig)) -> AppResult<HelperConfig> {
    update_config_if_in(dir, |c| {
        mutate(c);
        true
    })
}

pub(super) fn update_config(mutate: impl FnOnce(&mut HelperConfig)) -> AppResult<HelperConfig> {
    update_config_in(&root()?, mutate)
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
    let file_name = to.file_name().and_then(|n| n.to_str()).unwrap_or("syncthing");
    let temp = to.with_file_name(format!("{file_name}.part-{:016x}", rand::random::<u64>()));
    let write_result = (|| -> AppResult<()> {
        {
            let mut out = std::fs::File::create(&temp)?;
            std::io::copy(&mut file, &mut out)?;
            out.sync_all()?;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&temp, std::fs::Permissions::from_mode(0o755))?;
        }
        std::fs::rename(&temp, to)?;
        Ok(())
    })();
    if write_result.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    write_result
}

async fn download_locked(app: &AppHandle) -> AppResult<()> {
    let (file, sha, inner) = asset()
        .ok_or("One-click syncing isn't available on this computer yet. Choose a folder you sync yourself instead.")?;
    let url = format!("https://github.com/syncthing/syncthing/releases/download/{VERSION}/{file}");
    let response = download_client()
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
            let _ = app.emit(crate::app::events::SYNC_SETUP_PROGRESS, (bytes.len() as u64, total));
        }
    }
    let dir = root()?;
    std::fs::create_dir_all(&dir)?;
    let to = binary()?;
    tauri::async_runtime::spawn_blocking(move || extract_binary(&bytes, sha, inner, &to)).await??;
    Ok(())
}

pub(super) async fn ensure_installed_and_started(app: &AppHandle, folder: &Path) -> AppResult<()> {
    let generation = stop_generation();
    let _lifecycle = lifecycle_lock().lock().await;
    if !binary()?.is_file() {
        download_locked(app).await?;
    }
    if running().is_some() {
        return Ok(());
    }
    start_locked(folder, generation).await
}

// ── The helper process ───────────────────────────────────────────────────────

pub(super) struct Running {
    pub(crate) child: Child,
    pub(crate) port: u16,
    pub(crate) api_key: String,
    pub(crate) my_id: String,
}

pub(super) enum HelperState {
    Starting(Child),
    Running(Running),
}

impl HelperState {
    fn pid(&self) -> u32 {
        match self {
            Self::Starting(child) => child.id(),
            Self::Running(r) => r.child.id(),
        }
    }

    fn into_child(self) -> Child {
        match self {
            Self::Starting(child) => child,
            Self::Running(r) => r.child,
        }
    }
}

pub(super) static HELPER: Mutex<Option<HelperState>> = Mutex::new(None);

/// Advanced by every stop (under the HELPER lock). A start that began before
/// a stop sees it changed and doesn't leave a helper running: turning syncing
/// off or quitting mid-download wins over the start it interrupted.
static STOP_GENERATION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

pub(super) fn stop_generation() -> u64 {
    STOP_GENERATION.load(std::sync::atomic::Ordering::SeqCst)
}

const STOPPED_WHILE_STARTING: &str = "Syncthing was stopped before it finished starting.";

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
        .map(|state| sysinfo::Pid::from_u32(state.pid()));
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
    for (name, _) in std::env::vars_os() {
        if name.to_str().is_some_and(is_syncthing_env) {
            c.env_remove(name);
        }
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
    let mut req = http_client()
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
    let text = res
        .text()
        .await
        .map_err(|e| format!("Syncthing isn't answering: {e}"))?;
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
    let mut guard = HELPER.lock_or_recover();
    match guard.as_mut() {
        Some(HelperState::Running(r)) => {
            // Crashed or killed from outside: reap it and say so, so the next
            // start runs a new one and nothing calls its port with our key.
            if let Ok(Some(status)) = r.child.try_wait() {
                log::warn!("[SYNC] Syncthing stopped on its own ({status})");
                *guard = None;
                return None;
            }
            Some((r.port, r.api_key.clone(), r.my_id.clone()))
        }
        _ => None,
    }
}

fn is_starting_pid(pid: u32) -> bool {
    matches!(
        HELPER.lock_or_recover().as_ref(),
        Some(HelperState::Starting(child)) if child.id() == pid
    )
}

async fn stop_if_pid(pid: u32) {
    let child = {
        let mut guard = HELPER.lock_or_recover();
        match guard.as_ref() {
            Some(state) if state.pid() == pid => guard.take().map(HelperState::into_child),
            _ => None,
        }
    };
    if let Some(mut child) = child {
        let _ = tokio::task::spawn_blocking(move || {
            let _ = child.kill();
            let _ = child.wait();
        })
        .await;
    }
}

pub(super) async fn run_serialized_start<F, Fut>(f: F) -> AppResult<()>
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = AppResult<()>>,
{
    let _lifecycle = lifecycle_lock().lock().await;
    if running().is_some() {
        return Ok(());
    }
    f().await
}

/// Starts the helper (if installed and on) and makes sure its settings are ours.
pub(super) async fn start(folder: &Path) -> AppResult<()> {
    let generation = stop_generation();
    run_serialized_start(|| start_locked(folder, generation)).await
}

/// `generation`: `stop_generation()` when the start was asked for.
async fn start_locked(folder: &Path, generation: u64) -> AppResult<()> {
    let bin = binary()?;
    if !bin.is_file() {
        return Err("Syncthing isn't installed yet.".into());
    }
    {
        let bin = bin.clone();
        let _ = tokio::task::spawn_blocking(move || stop_leftovers(&bin)).await;
    }
    let dir = root()?;
    let config = update_config_if_in(&dir, |c| {
        let mut changed = false;
        if c.api_key.is_empty() {
            c.api_key = format!("{:032x}", rand::random::<u128>());
            changed = true;
        }
        // Moves off 22000 on the first start after upgrading, and off a port
        // something else took since the last start.
        if let Some(port) = choose_sync_port(c.sync_port, port_is_free, sync_port_candidates()) {
            if port != c.sync_port {
                log::info!("[SYNC] Syncthing will sync on port {port}");
                c.sync_port = port;
                changed = true;
            }
        }
        changed
    })?;
    let home = dir.join("home");
    if !home.join("config.xml").is_file() {
        let bin_gen = bin.clone();
        let home_gen = home.clone();
        let status = tokio::task::spawn_blocking(move || {
            command(&bin_gen)
                .arg("generate")
                .arg(format!("--home={}", home_gen.display()))
                .status()
        })
        .await
        .map_err(|e| e.to_string())??;
        if !status.success() {
            return Err("Syncthing couldn't set itself up.".into());
        }
    }
    if config.sync_port != 0 {
        write_network_settings(&home, config.sync_port)?;
    }
    if stop_generation() != generation {
        return Err(STOPPED_WHILE_STARTING.into());
    }
    let port = free_port()?;
    let mut child = command(&bin)
        .arg("serve")
        .arg(format!("--home={}", home.display()))
        .args(["--no-browser", "--no-restart", "--no-upgrade"])
        .arg(format!("--gui-address=127.0.0.1:{port}"))
        // In the environment, not the arguments, which any user can list.
        .env("STGUIAPIKEY", &config.api_key)
        .arg(format!("--log-file={}", home.join("syncthing.log").display()))
        .spawn()?;
    let child_pid = child.id();
    let key = config.api_key.clone();
    {
        let mut guard = HELPER.lock_or_recover();
        if stop_generation() != generation {
            drop(guard);
            let _ = child.kill();
            let _ = tokio::task::spawn_blocking(move || child.wait()).await;
            return Err(STOPPED_WHILE_STARTING.into());
        }
        *guard = Some(HelperState::Starting(child));
    }
    // Wait for it to answer.
    let mut my_id = String::new();
    for _ in 0..60 {
        if !is_starting_pid(child_pid) {
            return Err("Syncthing was stopped before it finished starting.".into());
        }
        if let Ok(v) = api(port, &key, reqwest::Method::GET, "/rest/system/status", None).await {
            my_id = v["myID"].as_str().unwrap_or_default().to_string();
            break;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    if my_id.is_empty() {
        stop_if_pid(child_pid).await;
        return Err("Syncthing didn't start.".into());
    }
    let me = crate::library::meeting_sync::this_device();
    finish_starting(port, key, my_id.clone(), &me.name, folder, &config, child_pid).await?;
    super::beacon::start(my_id, me.name, me.platform);
    super::watch_requests();
    Ok(())
}

/// Applies Syncthing settings to a starting helper and promotes it to `Running`
/// only after configuration succeeds and no concurrent `stop()` cleared it.
pub(super) async fn finish_starting(
    port: u16,
    key: String,
    my_id: String,
    name: &str,
    folder: &Path,
    config: &HelperConfig,
    child_pid: u32,
) -> AppResult<()> {
    if let Err(e) = configure(port, &key, &my_id, name, folder, config).await {
        stop_if_pid(child_pid).await;
        return Err(e);
    }
    let transitioned = {
        let mut guard = HELPER.lock_or_recover();
        match guard.take() {
            Some(HelperState::Starting(child)) if child.id() == child_pid => {
                *guard = Some(HelperState::Running(Running {
                    child,
                    port,
                    api_key: key,
                    my_id,
                }));
                true
            }
            other => {
                *guard = other;
                false
            }
        }
    };
    if !transitioned {
        return Err("Syncthing was stopped before it finished starting.".into());
    }
    Ok(())
}

pub(super) async fn configure(
    port: u16,
    key: &str,
    my_id: &str,
    name: &str,
    folder: &Path,
    config: &HelperConfig,
) -> AppResult<()> {
    // Private, quiet and ours to update, on ports a user's own Syncthing
    // doesn't use.
    let mut options = serde_json::json!({
        "urAccepted": -1,
        "crashReportingEnabled": false,
        "startBrowser": false,
        "autoUpgradeIntervalH": 0
    });
    if config.sync_port != 0 {
        if let (Some(o), serde_json::Value::Object(net)) = (options.as_object_mut(), network_options(config.sync_port))
        {
            o.extend(net);
        }
    }
    api(port, key, reqwest::Method::PATCH, "/rest/config/options", Some(options)).await?;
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

pub(super) fn stop_with(reap: impl FnOnce(Child)) {
    let state = {
        let mut guard = HELPER.lock_or_recover();
        STOP_GENERATION.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        guard.take()
    };
    if let Some(state) = state {
        reap(state.into_child());
    }
}

/// Stops the helper (when Taurscribe quits or syncing is turned off).
pub fn stop() {
    stop_with(|mut child| {
        let _ = child.kill();
        let _ = child.wait();
    });
}

pub(super) async fn stop_async() {
    let _ = tokio::task::spawn_blocking(stop).await;
}

#[cfg(test)]
mod port_tests {
    use super::*;

    /// The options block `syncthing generate` writes (v2.1.x), trimmed.
    const GENERATED: &str = "<configuration version=\"51\">\n    <device id=\"AAA\" name=\"mac\">\n        <address>dynamic</address>\n    </device>\n    <gui enabled=\"true\" tls=\"false\">\n        <address>127.0.0.1:8384</address>\n    </gui>\n    <options>\n        <listenAddress>default</listenAddress>\n        <globalAnnounceServer>default</globalAnnounceServer>\n        <globalAnnounceEnabled>true</globalAnnounceEnabled>\n        <localAnnounceEnabled>true</localAnnounceEnabled>\n        <localAnnouncePort>21027</localAnnouncePort>\n        <localAnnounceMCAddr>[ff12::8384]:21027</localAnnounceMCAddr>\n        <relaysEnabled>true</relaysEnabled>\n    </options>\n</configuration>\n";

    #[test]
    fn a_new_helper_never_picks_a_port_a_syncthing_uses_by_default() {
        for p in [
            0,
            22000,
            21027,
            8384,
            22067,
            22070,
            LOCAL_DISCOVERY_PORT,
            crate::library::sync_setup::BEACON_PORT,
        ] {
            assert_eq!(choose_sync_port(p, |_| true, []), None, "{p}");
        }
        // Upgrading from a config without a port (0) or a helper on 22000.
        assert_eq!(choose_sync_port(0, |_| true, [22000, 22345]), Some(22345));
        assert_eq!(choose_sync_port(22000, |_| true, [21027, 22346]), Some(22346));
    }

    #[test]
    fn the_chosen_port_is_kept_while_free_and_replaced_when_taken() {
        assert_eq!(choose_sync_port(22500, |_| true, [22600]), Some(22500));
        // Something else took it: the next free candidate.
        assert_eq!(
            choose_sync_port(22500, |p| p != 22500 && p != 22600, [22600, 22700]),
            Some(22700)
        );
        assert_eq!(choose_sync_port(22500, |_| false, [22600]), None);
    }

    #[test]
    fn candidates_come_from_the_range_then_the_system() {
        let all: Vec<u16> = sync_port_candidates().collect();
        assert_eq!(all.len(), 72);
        assert!(all[..64].iter().all(|p| SYNC_PORT_RANGE.contains(p)));
        // A real pick on this computer is usable and free.
        let port = choose_sync_port(0, port_is_free, sync_port_candidates()).unwrap();
        assert!(usable_sync_port(port) && port_is_free(port));
        // A port held by another program (TCP or UDP) isn't free.
        let tcp = std::net::TcpListener::bind("0.0.0.0:0").unwrap();
        assert!(!port_is_free(tcp.local_addr().unwrap().port()));
        let udp = std::net::UdpSocket::bind("0.0.0.0:0").unwrap();
        assert!(!port_is_free(udp.local_addr().unwrap().port()));
    }

    #[test]
    fn the_rest_settings_keep_relays_and_use_taurscribes_discovery_port() {
        let o = network_options(22345);
        assert_eq!(
            o["listenAddresses"],
            serde_json::json!([
                "tcp://0.0.0.0:22345",
                "quic://0.0.0.0:22345",
                "dynamic+https://relays.syncthing.net/endpoint"
            ])
        );
        assert_eq!(o["localAnnouncePort"], 21136);
        assert_eq!(o["localAnnounceMCAddr"], "[ff12::8384]:21136");
        // Global discovery, relays and NAT stay at Syncthing's defaults.
        assert!(o.get("globalAnnounceEnabled").is_none() && o.get("relaysEnabled").is_none());
    }

    #[test]
    fn a_generated_config_gets_our_ports_before_the_first_start() {
        let xml = with_network_settings(GENERATED, 22345).unwrap();
        assert!(!xml.contains("22000") && !xml.contains("21027") && !xml.contains(">default</listenAddress>"));
        assert!(xml.contains("        <listenAddress>tcp://0.0.0.0:22345</listenAddress>\n"));
        assert!(xml.contains("        <listenAddress>quic://0.0.0.0:22345</listenAddress>\n"));
        assert!(xml.contains("<listenAddress>dynamic+https://relays.syncthing.net/endpoint</listenAddress>"));
        assert!(xml.contains("        <localAnnouncePort>21136</localAnnouncePort>\n"));
        assert!(xml.contains("<localAnnounceMCAddr>[ff12::8384]:21136</localAnnounceMCAddr>"));
        // Everything else is untouched: device addresses, the web page, the rest.
        assert!(xml.contains("<address>dynamic</address>") && xml.contains("<address>127.0.0.1:8384</address>"));
        assert!(xml.contains("<globalAnnounceServer>default</globalAnnounceServer>"));
        assert!(xml.contains("<relaysEnabled>true</relaysEnabled>"));
        // Applying it again changes nothing.
        assert_eq!(with_network_settings(&xml, 22345).unwrap(), xml);
    }

    #[test]
    fn an_upgraded_config_with_several_listen_addresses_and_crlf_is_rewritten_once() {
        let old = GENERATED
            .replace(
                "<listenAddress>default</listenAddress>",
                "<listenAddress>tcp://0.0.0.0:22000</listenAddress>\n        <listenAddress>quic://0.0.0.0:22000</listenAddress>",
            )
            .replace('\n', "\r\n");
        let xml = with_network_settings(&old, 22400).unwrap();
        assert_eq!(xml.matches("<listenAddress>").count(), 3);
        assert!(xml.contains("<listenAddress>tcp://0.0.0.0:22400</listenAddress>\r\n"));
        assert!(!xml.contains("22000"));
        assert!(!xml.replace("\r\n", "").contains('\n'), "line endings kept");
        // A moved port replaces the earlier one.
        let moved = with_network_settings(&xml, 22401).unwrap();
        assert!(moved.contains(":22401<") && !moved.contains(":22400<"));
    }

    #[test]
    fn an_unexpected_config_is_left_for_the_rest_api() {
        assert_eq!(with_network_settings("", 22345), None);
        let no_mc = GENERATED.replace(
            "        <localAnnounceMCAddr>[ff12::8384]:21027</localAnnounceMCAddr>\n",
            "",
        );
        assert_eq!(with_network_settings(&no_mc, 22345), None);
        // listenAddress outside <options> isn't ours to change.
        let outside = "<configuration>\n<listenAddress>default</listenAddress>\n</configuration>\n";
        assert_eq!(with_network_settings(outside, 22345), None);
    }

    #[test]
    fn write_network_settings_updates_the_helpers_own_config_file() {
        let home = std::env::temp_dir().join(format!("taurscribe-st-net-{:016x}", rand::random::<u64>()));
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(home.join("config.xml"), GENERATED).unwrap();
        write_network_settings(&home, 22345).unwrap();
        let xml = std::fs::read_to_string(home.join("config.xml")).unwrap();
        assert!(xml.contains("tcp://0.0.0.0:22345") && xml.contains("[ff12::8384]:21136"));
        // A file it doesn't understand is left as it is.
        std::fs::write(home.join("config.xml"), "<configuration/>").unwrap();
        write_network_settings(&home, 22345).unwrap();
        assert_eq!(
            std::fs::read_to_string(home.join("config.xml")).unwrap(),
            "<configuration/>"
        );
        let _ = std::fs::remove_dir_all(home);
    }

    #[test]
    fn configs_from_before_the_port_was_chosen_still_load() {
        let dir = std::env::temp_dir().join(format!("taurscribe-st-old-{:016x}", rand::random::<u64>()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("taurscribe.json"),
            br#"{"enabled":true,"api_key":"k","paired":{"PEER-1":"Desk Mac"},"ignored":[]}"#,
        )
        .unwrap();
        let old = load_in(&dir);
        assert!(old.enabled && old.paired.contains_key("PEER-1"));
        assert_eq!(old.sync_port, 0, "an upgraded helper picks a port at its next start");
        update_config_in(&dir, |c| c.sync_port = 22345).unwrap();
        let new = load_in(&dir);
        assert_eq!((new.sync_port, new.api_key.as_str()), (22345, "k"));
        assert!(new.paired.contains_key("PEER-1"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn only_syncthings_own_variables_are_kept_from_the_helper() {
        for name in [
            "STHOMEDIR",
            "STCONFDIR",
            "STDATADIR",
            "STGUIAPIKEY",
            "STGUIADDRESS",
            "STMONITORED",
            "STNOUPGRADE",
        ] {
            assert!(is_syncthing_env(name), "{name}");
        }
        for name in ["ST", "STEAM_RUNTIME", "PATH", "HOME", "Stuff", "TEST_STHOMEDIR"] {
            assert!(!is_syncthing_env(name), "{name}");
        }
    }
}

#[cfg(test)]
mod reply_tests {
    use super::*;

    #[test]
    fn an_empty_reply_to_a_config_change_is_success() {
        assert_eq!(parse_reply("").unwrap(), serde_json::Value::Null);
        assert_eq!(parse_reply(" \n").unwrap(), serde_json::Value::Null);
        assert_eq!(parse_reply("{\"myID\":\"A\"}").unwrap()["myID"], "A");
        assert!(parse_reply("not json").is_err());
    }

    #[test]
    fn save_in_writes_atomically_and_keeps_existing_config_on_error() {
        let dir = std::env::temp_dir().join(format!("taurscribe-st-cfg-{:016x}", rand::random::<u64>()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut initial = HelperConfig {
            enabled: true,
            ..Default::default()
        };
        initial.paired.insert("PEER-1".into(), "Desk Mac".into());
        save_in(&dir, &initial).unwrap();
        let entries: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok().map(|e| e.file_name().to_string_lossy().into_owned()))
            .collect();
        assert_eq!(entries, vec!["taurscribe.json".to_string()]);
        assert_eq!(load_in(&dir).paired.get("PEER-1").map(String::as_str), Some("Desk Mac"));

        // Make the directory read-only (Unix) or pass a file path as dir so the
        // atomic temp-file creation fails before rename, leaving taurscribe.json intact.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut ro = std::fs::metadata(&dir).unwrap().permissions();
            ro.set_mode(0o555);
            std::fs::set_permissions(&dir, ro).unwrap();
            let mut modified = initial.clone();
            modified.paired.insert("PEER-2".into(), "Laptop".into());
            let err = save_in(&dir, &modified);
            let mut rw = std::fs::metadata(&dir).unwrap().permissions();
            rw.set_mode(0o755);
            std::fs::set_permissions(&dir, rw).unwrap();
            assert!(err.is_err());
        }

        // The existing config file stays intact and readable.
        let reloaded = load_in(&dir);
        assert!(reloaded.enabled);
        assert_eq!(reloaded.paired.len(), 1);
        assert_eq!(reloaded.paired.get("PEER-1").map(String::as_str), Some("Desk Mac"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn concurrent_update_config_preserves_all_updates() {
        let dir = std::env::temp_dir().join(format!("taurscribe-st-rmw-{:016x}", rand::random::<u64>()));
        std::fs::create_dir_all(&dir).unwrap();
        let handles: Vec<_> = (0..8)
            .map(|i| {
                let dir = dir.clone();
                std::thread::spawn(move || {
                    update_config_in(&dir, |cfg| {
                        if i < 4 {
                            cfg.paired.insert(format!("peer-{i}"), format!("Mac {i}"));
                        } else {
                            cfg.ignored.push(format!("ign-{i}"));
                        }
                    })
                    .unwrap();
                })
            })
            .collect();
        for h in handles {
            h.join().unwrap();
        }
        let final_cfg = load_in(&dir);
        assert_eq!(final_cfg.paired.len(), 4);
        assert_eq!(final_cfg.ignored.len(), 4);
        for i in 0..4 {
            assert_eq!(
                final_cfg.paired.get(&format!("peer-{i}")).map(String::as_str),
                Some(format!("Mac {i}").as_str())
            );
        }
        for i in 4..8 {
            assert!(final_cfg.ignored.contains(&format!("ign-{i}")));
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn extract_binary_uses_unique_temp_file() {
        let dir = std::env::temp_dir().join(format!("taurscribe-st-part-{:016x}", rand::random::<u64>()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut zip_bytes = Vec::new();
        {
            let mut w = zip::ZipWriter::new(std::io::Cursor::new(&mut zip_bytes));
            w.start_file("pkg/syncthing", zip::write::SimpleFileOptions::default())
                .unwrap();
            std::io::Write::write_all(&mut w, b"binary-body").unwrap();
            w.finish().unwrap();
        }
        let good = sha256_hex(&zip_bytes);
        let to = dir.join("syncthing");
        let fixed_part = to.with_extension("part");
        std::fs::write(&fixed_part, b"sentinel").unwrap();
        extract_binary(&zip_bytes, &good, "pkg/syncthing", &to).unwrap();
        assert_eq!(std::fs::read(&to).unwrap(), b"binary-body");
        assert_eq!(std::fs::read(&fixed_part).unwrap(), b"sentinel");
        let _ = std::fs::remove_dir_all(dir);
    }
}
