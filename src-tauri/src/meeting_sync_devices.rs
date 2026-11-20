//! The computers sharing a sync folder, and their names.
//!
//! Each computer has a permanent id (`device.json` in its data folder) and a
//! file `<folder>/devices/<id>.json` with its name and platform. The name
//! starts as the computer's own name; renaming it on any computer rewrites
//! that file, so the new name shows everywhere. Meetings and dictations
//! record the id of the computer that made them (`origin_device`).
use super::*;

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct DeviceInfo {
    pub id: String,
    pub name: String,
    /// "macos", "windows" or "linux".
    pub platform: String,
    #[serde(default)]
    pub updated_at: String,
    /// One of [`COLORS`], picked by the user; none means the app picks one
    /// from the id. Older computers leave it out and keep their files as is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
}

/// The colors a computer can be given. Names, not hex, so each theme draws
/// them in its own shade.
pub const COLORS: [&str; 8] = ["blue", "green", "orange", "purple", "pink", "teal", "yellow", "red"];

#[derive(Serialize, Deserialize)]
struct DeviceFile {
    id: String,
}

/// The computer's own name: "Abdullah's MacBook Air" rather than a host name.
fn default_name() -> String {
    #[cfg(target_os = "macos")]
    if let Ok(out) = std::process::Command::new("scutil")
        .args(["--get", "ComputerName"])
        .output()
    {
        let name = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if out.status.success() && !name.is_empty() {
            return name;
        }
    }
    #[cfg(target_os = "windows")]
    if let Ok(name) = std::env::var("COMPUTERNAME") {
        if !name.trim().is_empty() {
            return name.trim().to_string();
        }
    }
    sysinfo::System::host_name()
        .ok()
        .map(|n| n.trim_end_matches(".local").to_string())
        .filter(|n| !n.trim().is_empty())
        .unwrap_or_else(|| "This computer".into())
}

/// This computer, with the id it keeps for good.
pub fn this_device() -> DeviceInfo {
    static ME: OnceLock<DeviceInfo> = OnceLock::new();
    ME.get_or_init(|| {
        let path = crate::storage::app_data_root().ok().map(|d| d.join("device.json"));
        let saved = path
            .as_ref()
            .and_then(|p| std::fs::read(p).ok())
            .and_then(|b| serde_json::from_slice::<DeviceFile>(&b).ok())
            .map(|f| f.id)
            .filter(|id| bundle_dir_name(id) == *id);
        let id = saved.unwrap_or_else(|| {
            let id = format!("d{:016x}", rand::random::<u64>());
            if let Some(p) = &path {
                let _ = write_atomic(
                    p,
                    &serde_json::to_vec(&DeviceFile { id: id.clone() }).unwrap_or_default(),
                );
            }
            id
        });
        DeviceInfo {
            id,
            name: default_name(),
            platform: std::env::consts::OS.to_string(),
            updated_at: String::new(),
            color: None,
        }
    })
    .clone()
}

fn ensure_schema(conn: &Connection) -> AppResult<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS sync_devices (
            id       TEXT PRIMARY KEY,
            name     TEXT NOT NULL,
            platform TEXT NOT NULL
        );",
    )?;
    // Added later; the error just means it's already there.
    let _ = conn.execute("ALTER TABLE sync_devices ADD COLUMN color TEXT", []);
    Ok(())
}

fn device_path(root: &Path, id: &str) -> PathBuf {
    root.join("devices").join(format!("{}.json", bundle_dir_name(id)))
}

/// Reads every computer's file (writing this one's the first time) and keeps
/// a copy of the names in the database, for when the folder isn't there.
pub(super) fn sync_devices(
    conn: &Connection,
    root: &Path,
    me: &DeviceInfo,
    problems: &mut Vec<String>,
) -> AppResult<()> {
    ensure_schema(conn)?;
    let mine = device_path(root, &me.id);
    if !mine.is_file() {
        let fresh = DeviceInfo {
            updated_at: chrono::Utc::now().to_rfc3339(),
            ..me.clone()
        };
        write_atomic(&mine, &serde_json::to_vec_pretty(&fresh).map_err(|e| e.to_string())?)?;
    }
    let mut found = Vec::new();
    if let Ok(entries) = std::fs::read_dir(root.join("devices")) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let Some(stem) = name.strip_suffix(".json").filter(|s| !s.starts_with('.')) else {
                continue;
            };
            match std::fs::read(entry.path())
                .ok()
                .and_then(|b| serde_json::from_slice::<DeviceInfo>(&b).ok())
            {
                Some(d) if bundle_dir_name(&d.id) == stem && !d.name.trim().is_empty() => found.push(d),
                _ => problems.push(format!("devices/{name}: couldn't read it")),
            }
        }
    }
    let tx = conn.unchecked_transaction()?;
    for d in &found {
        tx.execute(
            "INSERT INTO sync_devices(id,name,platform,color) VALUES(?1,?2,?3,?4)
             ON CONFLICT(id) DO UPDATE SET name=?2, platform=?3, color=?4",
            params![d.id, d.name.trim(), d.platform, valid_color(d.color.as_deref())],
        )?;
    }
    tx.commit()?;
    Ok(())
}

/// The computers known here, this one first.
pub fn known_devices(conn: &Connection, me: &DeviceInfo) -> AppResult<Vec<DeviceInfo>> {
    ensure_schema(conn)?;
    let mut stmt = conn.prepare("SELECT id,name,platform,color FROM sync_devices ORDER BY name COLLATE NOCASE")?;
    let mut out: Vec<DeviceInfo> = stmt
        .query_map([], |r| {
            Ok(DeviceInfo {
                id: r.get(0)?,
                name: r.get(1)?,
                platform: r.get(2)?,
                updated_at: String::new(),
                color: r.get(3)?,
            })
        })?
        .collect::<Result<_, _>>()?;
    match out.iter().position(|d| d.id == me.id) {
        Some(i) => {
            let mine = out.remove(i);
            out.insert(0, mine);
        }
        None => out.insert(0, me.clone()),
    }
    Ok(out)
}

/// A color this app knows, or none (a newer app may offer more; those fall
/// back to the automatic color until this one is updated).
fn valid_color(color: Option<&str>) -> Option<&str> {
    color.filter(|c| COLORS.contains(c))
}

/// Renames a computer everywhere: its file in the folder, and the copy here.
pub(super) fn rename_device(conn: &Connection, root: &Path, id: &str, name: &str, me: &DeviceInfo) -> AppResult<()> {
    let name = name.trim();
    if name.is_empty() || name.chars().count() > 60 {
        return Err("Give the computer a name of up to 60 characters.".into());
    }
    edit_device(conn, root, id, me, |d| d.name = name.to_string())
}

/// Gives a computer a color everywhere; `None` goes back to the automatic one.
pub(super) fn color_device(
    conn: &Connection,
    root: &Path,
    id: &str,
    color: Option<&str>,
    me: &DeviceInfo,
) -> AppResult<()> {
    if color.is_some() && valid_color(color).is_none() {
        return Err("That color isn't one of the choices.".into());
    }
    edit_device(conn, root, id, me, |d| d.color = color.map(str::to_string))
}

fn edit_device(
    conn: &Connection,
    root: &Path,
    id: &str,
    me: &DeviceInfo,
    change: impl FnOnce(&mut DeviceInfo),
) -> AppResult<()> {
    ensure_schema(conn)?;
    let path = device_path(root, id);
    let mut edited = std::fs::read(&path)
        .ok()
        .and_then(|b| serde_json::from_slice::<DeviceInfo>(&b).ok())
        .or_else(|| (id == me.id).then(|| me.clone()))
        .ok_or("That computer isn't in the sync folder.")?;
    change(&mut edited);
    edited.updated_at = chrono::Utc::now().to_rfc3339();
    write_atomic(&path, &serde_json::to_vec_pretty(&edited).map_err(|e| e.to_string())?)?;
    conn.execute(
        "INSERT INTO sync_devices(id,name,platform,color) VALUES(?1,?2,?3,?4)
         ON CONFLICT(id) DO UPDATE SET name=?2, platform=?3, color=?4",
        params![
            edited.id,
            edited.name,
            edited.platform,
            valid_color(edited.color.as_deref())
        ],
    )?;
    Ok(())
}
