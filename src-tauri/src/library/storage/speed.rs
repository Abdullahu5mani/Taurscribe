//! How fast a folder can be written and read.
use serde::Serialize;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::Instant;

// ── Speed test ───────────────────────────────────────────────────────────────

#[derive(Serialize)]
pub struct SpeedResult {
    pub path: String,
    pub write_mb_s: f64,
    pub read_mb_s: f64,
}

const TEST_BYTES: usize = 256 << 20;
const CHUNK: usize = 4 << 20;

/// 4 KiB-aligned buffer (unbuffered I/O on Windows needs sector alignment).
fn aligned_buf(len: usize) -> (Vec<u8>, usize) {
    let v = vec![0u8; len + 4096];
    let off = (4096 - (v.as_ptr() as usize % 4096)) % 4096;
    (v, off)
}

fn open_uncached(path: &Path) -> std::io::Result<std::fs::File> {
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_FLAG_NO_BUFFERING: u32 = 0x2000_0000;
        std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(FILE_FLAG_NO_BUFFERING)
            .open(path)
    }
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::io::AsRawFd;
        let f = std::fs::File::open(path)?;
        // Bypass the page cache so we time the drive, not RAM.
        unsafe { libc::fcntl(f.as_raw_fd(), libc::F_NOCACHE, 1) };
        Ok(f)
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        use std::os::unix::io::AsRawFd;
        let f = std::fs::File::open(path)?;
        unsafe { libc::posix_fadvise(f.as_raw_fd(), 0, 0, libc::POSIX_FADV_DONTNEED) };
        Ok(f)
    }
}

pub(crate) fn measure(dir: &Path) -> Result<SpeedResult, String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("Can't use {}: {e}", dir.display()))?;
    let file = dir.join(format!(".taurscribe-speed-test-{:016x}", rand::random::<u64>()));
    let result = (|| {
        let (mut buf, off) = aligned_buf(CHUNK);
        // Incompressible-ish data so drive/filesystem compression doesn't flatter the result.
        let mut x: u64 = 0x9E37_79B9_7F4A_7C15;
        for b in buf[off..off + CHUNK].iter_mut() {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            *b = x as u8;
        }
        let start = Instant::now();
        {
            let mut f = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&file)
                .map_err(|e| format!("Can't write to {}: {e}", dir.display()))?;
            for _ in 0..TEST_BYTES / CHUNK {
                f.write_all(&buf[off..off + CHUNK]).map_err(|e| e.to_string())?;
            }
            f.sync_all().map_err(|e| e.to_string())?;
        }
        let write_s = start.elapsed().as_secs_f64();

        let start = Instant::now();
        let mut f = open_uncached(&file).map_err(|e| e.to_string())?;
        let mut read = 0usize;
        loop {
            let n = f.read(&mut buf[off..off + CHUNK]).map_err(|e| e.to_string())?;
            if n == 0 {
                break;
            }
            read += n;
        }
        let read_s = start.elapsed().as_secs_f64();
        let mb = TEST_BYTES as f64 / (1024.0 * 1024.0);
        Ok(SpeedResult {
            path: dir.to_string_lossy().into_owned(),
            write_mb_s: mb / write_s.max(1e-6),
            read_mb_s: (read as f64 / (1024.0 * 1024.0)) / read_s.max(1e-6),
        })
    })();
    let _ = std::fs::remove_file(&file);
    result
}

/// Measures how fast Taurscribe can write and read a folder (256 MB test file,
/// bypassing the OS cache). Pass no path to test the folder `area` uses now.
#[tauri::command]
pub async fn measure_storage_speed(area: super::Area, path: Option<String>) -> Result<SpeedResult, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let dir = match path {
            Some(p) => PathBuf::from(p),
            None => super::resolve_dir(area)?,
        };
        measure(&dir)
    })
    .await
    .map_err(|e| e.to_string())?
}
