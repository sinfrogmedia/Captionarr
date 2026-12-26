//! Where Captionarr keeps its files.
//!
//! Data folder (settings, stats, caches, downloaded tools and models):
//!   * `CAPTIONARR_DATA` if set
//!   * Windows: `%LOCALAPPDATA%\Captionarr`
//!   * elsewhere: `$XDG_DATA_HOME/captionarr` or `~/.local/share/captionarr`
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

static DATA: OnceLock<PathBuf> = OnceLock::new();

pub fn data_dir() -> &'static Path {
    DATA.get_or_init(|| {
        let dir = if let Ok(d) = std::env::var("CAPTIONARR_DATA") {
            PathBuf::from(d)
        } else if cfg!(windows) {
            PathBuf::from(std::env::var("LOCALAPPDATA").unwrap_or_else(|_| ".".into())).join("Captionarr")
        } else if let Ok(x) = std::env::var("XDG_DATA_HOME") {
            PathBuf::from(x).join("captionarr")
        } else {
            PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| ".".into())).join(".local/share/captionarr")
        };
        let _ = std::fs::create_dir_all(&dir);
        dir
    })
}

pub fn file(name: &str) -> PathBuf {
    data_dir().join(name)
}

pub fn sub(name: &str) -> PathBuf {
    let p = data_dir().join(name);
    let _ = std::fs::create_dir_all(&p);
    p
}

/// Folder of the running program (portable mode, .env next to the exe).
pub fn exe_dir() -> PathBuf {
    std::env::current_exe().ok().and_then(|p| p.parent().map(|p| p.to_path_buf())).unwrap_or_else(|| ".".into())
}

/// Write a file atomically (temp file + rename) so a crash never leaves half a file.
pub fn write_atomic(path: &Path, data: &[u8]) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    // its own temp name each time: two threads saving the same file must not write into one temp file
    static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let name = path.file_name().map(|f| f.to_string_lossy().to_string()).unwrap_or_default();
    let tmp = path.with_file_name(format!("{name}.{}-{n}.tmp-write", std::process::id()));
    let write = || -> std::io::Result<()> {
        use std::io::Write;
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(data)?;
        f.sync_data() // on the disk before it takes the old file's place (a power cut must not leave an empty file)
    };
    let mut r = write();
    if r.is_ok() {
        // Windows: a virus scanner or backup program may hold the old file for a moment
        for wait in [0u64, 20, 60, 200] {
            std::thread::sleep(std::time::Duration::from_millis(wait));
            r = std::fs::rename(&tmp, path);
            if r.is_ok() {
                break;
            }
        }
    }
    if r.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    r
}

#[cfg(test)]
mod tests {
    #[test]
    fn parallel_writes_never_mix() {
        let dir = std::env::temp_dir().join(format!("captionarr-test-{}", std::process::id()));
        let file = dir.join("x.json");
        std::thread::scope(|s| {
            for t in 0..4u8 {
                let file = &file;
                s.spawn(move || for _ in 0..25 { super::write_atomic(file, &vec![b'a' + t; 20_000 + t as usize]).unwrap(); });
            }
        });
        let b = std::fs::read(&file).unwrap();
        assert!(b.iter().all(|c| *c == b[0]) && b.len() == 20_000 + (b[0] - b'a') as usize);
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1, "temp files left behind");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
