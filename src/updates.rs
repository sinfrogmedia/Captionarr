//! Updates from GitHub releases: each release that has an `update-only.bin` can be installed from the app with one click.
//! `CAPTIONARR_UPDATE_REPO=owner/repo` (in .env) takes them from another repository, `=off` turns the check off.
use anyhow::{anyhow, bail, Result};
use parking_lot::Mutex;
use serde_json::{json, Value};
use std::io::Read;
use std::path::Path;
use std::process::Stdio;
use std::time::{Duration, Instant};

use crate::{paths, tools};

static LAST: Mutex<Option<Value>> = Mutex::new(None);
/// The program by itself, for this updater. Its name keeps people from downloading it instead of the .zip: without the
/// files that go with it, it doesn't start.
const ASSET: &str = if cfg!(windows) { "update-only.bin" } else { "captionarr" };

fn repo() -> String {
    let own = env!("CARGO_PKG_REPOSITORY").trim_start_matches("https://github.com/");
    match std::env::var("CAPTIONARR_UPDATE_REPO").unwrap_or_default().trim().trim_matches('/') {
        "" => own.to_string(),
        "off" | "0" | "no" => String::new(),
        r => r.to_string(),
    }
}

/// "v2.1", "2.1.0" and "2.1.0-beta" are all (2, 1, 0).
fn version_tuple(v: &str) -> (u64, u64, u64) {
    let core = v.trim().trim_start_matches(['v', 'V']).split(['-', '+', ' ']).next().unwrap_or("");
    let mut p = core.split('.').map(|p| p.parse().unwrap_or(0));
    (p.next().unwrap_or(0), p.next().unwrap_or(0), p.next().unwrap_or(0))
}

/// Last check result (doesn't contact GitHub).
pub fn cached() -> Value {
    LAST.lock().clone().unwrap_or_else(|| json!({"configured": !repo().is_empty(), "available": false}))
}

/// Ask GitHub for the newest release.
pub fn check() -> Value {
    let repo = repo();
    let current = env!("CARGO_PKG_VERSION");
    if repo.is_empty() {
        return json!({"configured": false, "available": false, "current": current,
                      "message": "Updates are switched off (CAPTIONARR_UPDATE_REPO in .env)"});
    }
    let res = (|| -> Result<Value> {
        let rel: Value = reqwest::blocking::Client::builder()
            .user_agent(concat!("Captionarr/", env!("CARGO_PKG_VERSION")))
            .timeout(Duration::from_secs(20))
            .build()?
            .get(format!("https://api.github.com/repos/{repo}/releases/latest"))
            .header("Accept", "application/vnd.github+json")
            .send()?
            .error_for_status()?
            .json()?;
        let tag = rel["tag_name"].as_str().unwrap_or("").to_string();
        let asset = rel["assets"].as_array().into_iter().flatten().find(|a| a["name"] == ASSET).cloned().unwrap_or(Value::Null);
        let url = asset["browser_download_url"].as_str().map(String::from);
        let newer = version_tuple(&tag) > version_tuple(current);
        Ok(json!({"configured": true, "current": current, "latest": tag, "available": newer && url.is_some(),
                  "url": url, "size": asset["size"], "digest": asset["digest"], "notes": rel["body"].as_str().unwrap_or("").chars().take(2000).collect::<String>(),
                  "checked": chrono::Local::now().format("%Y-%m-%d %H:%M").to_string()}))
    })();
    let v = res.unwrap_or_else(|e| {
        let why = match e.downcast_ref::<reqwest::Error>() {
            Some(r) if r.status().map(|s| s.as_u16()) == Some(404) => "there is no release yet".to_string(),
            Some(r) if r.is_connect() || r.is_timeout() => "GitHub can't be reached".to_string(),
            Some(r) if r.status().is_some() => format!("GitHub answered with error {}", r.status().map(|s| s.as_u16()).unwrap_or(0)),
            _ => "GitHub's answer couldn't be read".to_string(),
        };
        json!({"configured": true, "available": false, "current": current, "message": format!("Couldn't check for updates: {why}")})
    });
    *LAST.lock() = Some(v.clone());
    v
}

/// A download that can be trusted as far as GitHub lets us check it: from our own releases page, the size and
/// SHA-256 GitHub lists for it, and really a program of this kind.
fn verify(data: &[u8], size: Option<u64>, digest: Option<&str>) -> Result<()> {
    if let Some(want) = size {
        if data.len() as u64 != want {
            bail!("the download is incomplete ({} of {want} bytes)", data.len());
        }
    }
    if let Some(want) = digest.and_then(|d| d.strip_prefix("sha256:")) {
        use sha2::Digest;
        if !crate::auth::hex(&sha2::Sha256::digest(data)).eq_ignore_ascii_case(want.trim()) {
            bail!("the download doesn't match the checksum on GitHub");
        }
    }
    let program = if cfg!(windows) {
        let pe = data.get(0x3c..0x40).map(|b| u32::from_le_bytes(b.try_into().unwrap()) as usize).unwrap_or(0);
        data.starts_with(b"MZ") && pe > 0 && data.get(pe..pe.saturating_add(4)) == Some(b"PE\0\0")
    } else {
        data.starts_with(b"\x7fELF")
    };
    if !program || data.len() < 1_000_000 {
        bail!("the download isn't a Captionarr program");
    }
    Ok(())
}

/// Start the downloaded program once with --version: it must run on this computer and be Captionarr.
fn try_out(new: &Path) -> Result<()> {
    let mut child = tools::command(new).arg("--version").stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn()
        .map_err(|e| anyhow!("the new version doesn't start ({e})"))?;
    let t = Instant::now();
    loop {
        if child.try_wait()?.is_some() {
            break;
        }
        if t.elapsed() > Duration::from_secs(20) {
            let _ = child.kill();
            let _ = child.wait();
            bail!("the new version doesn't answer");
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let out = child.wait_with_output()?;
    if !out.status.success() || !String::from_utf8_lossy(&out.stdout).starts_with("Captionarr ") {
        bail!("the new version doesn't run on this computer");
    }
    Ok(())
}

/// Put `new` in the place of `exe`, keeping the running one as `old`. On any problem `exe` is as it was.
fn swap_in(new: &Path, exe: &Path, old: &Path) -> Result<()> {
    let _ = std::fs::remove_file(old);
    // Windows allows renaming a running program, so the new one can take its name right away
    std::fs::rename(exe, old).map_err(|e| anyhow!("can't replace the program in its folder ({e})"))?;
    if let Err(e) = std::fs::rename(new, exe) {
        put_back(old, exe);
        bail!("can't put the new version in place ({e}) — the current one stays");
    }
    Ok(())
}

fn put_back(old: &Path, exe: &Path) {
    let _ = std::fs::remove_file(exe);
    if std::fs::rename(old, exe).is_err() {
        // a copy works even when something holds the file
        let _ = std::fs::copy(old, exe);
    }
}

static INSTALLING: Mutex<()> = Mutex::new(());
static PROGRESS: Mutex<Option<String>> = Mutex::new(None);

/// "Downloading the update 40%", for the status line.
pub fn progress() -> Option<String> {
    PROGRESS.lock().clone()
}

/// Start the program file in the folder and close this copy.
pub fn restart() -> Result<()> {
    let exe = std::env::current_exe()?;
    if !exe.is_file() {
        return Err(anyhow!("{} isn't there any more", exe.display()));
    }
    tracing::info!("restarting");
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(800)); // let the page get its answer
        match std::process::Command::new(&exe).arg("--after-update").spawn() {
            Ok(_) => {
                crate::jobs::wind_down();
                std::process::exit(0)
            }
            Err(e) => tracing::error!("couldn't start again ({e}) — carrying on"),
        }
    });
    Ok(())
}

/// Download the new version, check it, put it in place of this program and restart into it.
pub fn install() -> Result<()> {
    let _g = INSTALLING.try_lock().ok_or_else(|| anyhow!("The update is already being installed"))?;
    let r = install_inner();
    *PROGRESS.lock() = None;
    r
}

fn install_inner() -> Result<()> {
    let info = check();
    if info["available"] != true {
        bail!("{}", info["message"].as_str().unwrap_or("No update available"));
    }
    let url = info["url"].as_str().ok_or_else(|| anyhow!("no download"))?;
    if !url.to_lowercase().starts_with(&format!("https://github.com/{}/releases/download/", repo().to_lowercase())) {
        bail!("the update isn't on your own GitHub releases page — not installed");
    }
    let exe = std::env::current_exe()?;
    let dir = exe.parent().ok_or_else(|| anyhow!("can't find the program folder"))?;
    let name = exe.file_name().map(|f| f.to_string_lossy().to_string()).unwrap_or_else(|| ASSET.into());
    let (new, old) = (dir.join(format!("new-{name}")), dir.join(format!("{name}.old")));

    let mut r = reqwest::blocking::Client::builder()
        .user_agent(concat!("Captionarr/", env!("CARGO_PKG_VERSION")))
        .timeout(Duration::from_secs(1800))
        .build()?
        .get(url)
        .send()?
        .error_for_status()?;
    let size = info["size"].as_u64();
    let total = size.or(r.content_length()).unwrap_or(0);
    let mut data: Vec<u8> = vec![];
    let mut buf = vec![0u8; 1 << 16];
    loop {
        let n = r.read(&mut buf)?;
        if n == 0 {
            break;
        }
        data.extend_from_slice(&buf[..n]);
        if data.len() > 500 << 20 {
            bail!("the download is far too big");
        }
        if total > 0 {
            *PROGRESS.lock() = Some(format!("Downloading the update {}%", (data.len() as u64 * 100 / total).min(100)));
        }
    }
    verify(&data, size, info["digest"].as_str())?;
    paths::write_atomic(&new, &data).map_err(|e| anyhow!("can't write to the program's folder ({e})"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&new, std::fs::Permissions::from_mode(0o755));
    }
    if let Err(e) = try_out(&new).and_then(|()| swap_in(&new, &exe, &old)) {
        let _ = std::fs::remove_file(&new);
        return Err(e);
    }
    tracing::info!("update installed, restarting");
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(800)); // let the page get its answer
        match std::process::Command::new(&exe).arg("--after-update").spawn() {
            Ok(_) => {
                crate::jobs::wind_down();
                std::process::exit(0)
            }
            Err(e) => {
                tracing::error!("the new version didn't start ({e}) — going back to this one");
                put_back(&old, &exe);
            }
        }
    });
    Ok(())
}

/// Remove what an update left behind and check for a newer version now and then.
pub fn start_background() {
    let exe = std::env::current_exe().ok();
    if let Some(dir) = exe.as_ref().and_then(|e| e.parent()) {
        let name = exe.as_ref().and_then(|e| e.file_name()).map(|f| f.to_string_lossy().to_string()).unwrap_or_default();
        for left in [format!("{name}.old"), format!("new-{name}")] {
            let _ = std::fs::remove_file(dir.join(left));
        }
    }
    std::thread::spawn(|| loop {
        if !repo().is_empty() && crate::config::flag("check_updates") {
            check();
        }
        std::thread::sleep(Duration::from_secs(12 * 3600));
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions() {
        assert!(version_tuple("v2.1") > version_tuple("2.0.0"));
        assert!(version_tuple("v2.0") == version_tuple("2.0.0"));
        assert!(version_tuple("2.0.0-beta") <= version_tuple("2.0.0"), "a beta of the same version isn't newer");
        assert!(version_tuple("2.10.0") > version_tuple("2.9.9"));
    }

    #[test]
    fn bad_downloads_are_refused() {
        use sha2::Digest;
        let me = std::fs::read(std::env::current_exe().unwrap()).unwrap();
        let sum = format!("sha256:{}", crate::auth::hex(&sha2::Sha256::digest(&me)));
        assert!(verify(&me, Some(me.len() as u64), Some(&sum)).is_ok());
        assert!(verify(&me[..me.len() - 1], Some(me.len() as u64), Some(&sum)).is_err(), "cut short");
        assert!(verify(&me, None, Some("sha256:00")).is_err(), "wrong checksum");
        assert!(verify(&vec![b'<'; 2_000_000], None, None).is_err(), "a web page instead of a program");
    }

    #[test]
    fn the_program_is_always_there() {
        let d = std::env::temp_dir().join(format!("captionarr-upd-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let (new, exe, old) = (d.join("new-a"), d.join("a"), d.join("a.old"));
        std::fs::write(&exe, "one").unwrap();
        // the new file is missing (a virus scanner took it): the old program stays in place
        assert!(swap_in(&new, &exe, &old).is_err());
        assert_eq!(std::fs::read_to_string(&exe).unwrap(), "one");
        std::fs::write(&new, "two").unwrap();
        swap_in(&new, &exe, &old).unwrap();
        assert_eq!(std::fs::read_to_string(&exe).unwrap(), "two");
        put_back(&old, &exe);
        assert_eq!(std::fs::read_to_string(&exe).unwrap(), "one");
        let _ = std::fs::remove_dir_all(&d);
    }
}
