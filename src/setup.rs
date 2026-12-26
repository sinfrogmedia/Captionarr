//! Downloads the outside tools on first use (Windows): ffmpeg/ffprobe, whisper.cpp, and the speech model.
//! Everything goes into the data folder's `tools` and `models` subfolders.
use anyhow::{anyhow, bail, Result};
use parking_lot::Mutex;
use serde_json::{json, Value};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::{paths, tools};

static STATE: Mutex<Option<String>> = Mutex::new(None);
static BUSY: Mutex<()> = Mutex::new(());

const FFMPEG_ZIP: &str = "https://github.com/BtbN/FFmpeg-Builds/releases/download/latest/ffmpeg-master-latest-win64-gpl.zip";
const WHISPER_RELEASES: &str = "https://api.github.com/repos/ggml-org/whisper.cpp/releases?per_page=30";

/// What's being downloaded right now (for the status line), if anything.
pub fn state() -> Option<String> {
    STATE.lock().clone()
}

fn http() -> reqwest::blocking::Client {
    reqwest::blocking::Client::builder()
        .user_agent(concat!("Captionarr/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(Duration::from_secs(20))
        .timeout(Duration::from_secs(3600))
        .build()
        .expect("http")
}

/// Download url to dest (atomically), reporting "label NN%".
pub fn download(url: &str, dest: &Path, label: &str) -> Result<()> {
    let mut r = http().get(url).send()?;
    if !r.status().is_success() {
        bail!("download failed (HTTP {})", r.status().as_u16());
    }
    let total = r.content_length().unwrap_or(0);
    let tmp = dest.with_extension("part");
    if let Some(d) = dest.parent() {
        std::fs::create_dir_all(d)?;
    }
    let mut f = std::fs::File::create(&tmp)?;
    let mut buf = vec![0u8; 1 << 16];
    let mut done = 0u64;
    let mut last = 101;
    loop {
        let n = r.read(&mut buf)?;
        if n == 0 {
            break;
        }
        f.write_all(&buf[..n])?;
        done += n as u64;
        if total > 0 {
            let pct = done * 100 / total;
            if pct != last {
                last = pct;
                *STATE.lock() = Some(format!("{label} {pct}% ({} of {} MB)", done >> 20, total >> 20));
            }
        }
    }
    f.sync_all()?;
    drop(f);
    if total > 0 && done != total {
        let _ = std::fs::remove_file(&tmp);
        bail!("the download broke off ({} of {} MB)", done >> 20, total >> 20);
    }
    std::fs::rename(&tmp, dest)?;
    Ok(())
}

fn unzip(zip_path: &Path, dest: &Path, want: impl Fn(&str) -> bool) -> Result<usize> {
    let mut z = zip::ZipArchive::new(std::fs::File::open(zip_path)?)?;
    std::fs::create_dir_all(dest)?;
    let mut n = 0;
    for i in 0..z.len() {
        let mut f = z.by_index(i)?;
        if f.is_dir() {
            continue;
        }
        let name = f.name().rsplit('/').next().unwrap_or("").to_string();
        if name.is_empty() || !want(&name) {
            continue;
        }
        // under another name until it's complete, so a program cut off halfway is never taken for a good one
        let part = dest.join(format!("{name}.part"));
        let mut out = std::fs::File::create(&part)?;
        std::io::copy(&mut f, &mut out)?;
        drop(out);
        std::fs::rename(&part, dest.join(&name))?;
        n += 1;
    }
    Ok(n)
}

/// Make sure ffmpeg and ffprobe are available (downloads them on Windows if missing).
pub fn ensure_ffmpeg() -> Result<()> {
    if tools::find("ffmpeg").is_some() && tools::find("ffprobe").is_some() {
        return Ok(());
    }
    if !cfg!(windows) {
        bail!("ffmpeg isn't installed — install it with your package manager");
    }
    let _g = BUSY.lock();
    if tools::find("ffmpeg").is_some() && tools::find("ffprobe").is_some() {
        return Ok(());
    }
    tracing::info!("downloading ffmpeg");
    let dir = paths::sub("tools");
    let zip = dir.join("ffmpeg.zip");
    let r = download(FFMPEG_ZIP, &zip, "Downloading ffmpeg (one time only)")
        .and_then(|_| unzip(&zip, &dir, |n| n == "ffmpeg.exe" || n == "ffprobe.exe"));
    let _ = std::fs::remove_file(&zip);
    *STATE.lock() = None;
    match r {
        Ok(2) => Ok(()),
        Ok(_) => bail!("the ffmpeg download didn't contain ffmpeg.exe and ffprobe.exe"),
        Err(e) => Err(anyhow!("couldn't download ffmpeg: {e}")),
    }
}

/// Path of whisper.cpp's command-line program (downloads it on Windows if missing).
pub fn whisper(say: &dyn Fn(String)) -> Result<PathBuf> {
    for name in ["whisper-cli", "whisper-cpp", "whisper"] {
        if let Some(p) = tools::find(name) {
            return Ok(p);
        }
        let p = paths::data_dir().join("tools").join("whisper").join(if cfg!(windows) { format!("{name}.exe") } else { name.to_string() });
        if p.is_file() {
            return Ok(p);
        }
    }
    if !cfg!(windows) {
        bail!("whisper.cpp isn't installed (needs the whisper-cli program on PATH)");
    }
    let _g = BUSY.lock();
    say("Downloading the speech-to-text program (whisper.cpp, one time only)…".into());
    // the Windows build is attached to the frequent "bNNNN" build releases (newest first), not to every release
    let rels: Value = http().get(WHISPER_RELEASES).header("Accept", "application/vnd.github+json").send()?.json()?;
    let asset = rels
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|r| r["assets"].as_array().cloned().unwrap_or_default())
        .find(|a| a["name"] == "whisper-bin-x64.zip")
        .and_then(|a| a["browser_download_url"].as_str().map(String::from))
        .ok_or_else(|| anyhow!("couldn't find the whisper.cpp Windows download"))?;
    let dir = paths::sub("tools").join("whisper");
    let zip = paths::sub("tools").join("whisper.zip");
    let r = download(&asset, &zip, "Downloading whisper.cpp").and_then(|_| unzip(&zip, &dir, |n| n.ends_with(".exe") || n.ends_with(".dll")));
    let _ = std::fs::remove_file(&zip);
    *STATE.lock() = None;
    r?;
    let p = dir.join("whisper-cli.exe");
    if p.is_file() { Ok(p) } else { bail!("the whisper.cpp download didn't contain whisper-cli.exe") }
}

/// The GPU (Vulkan) build of whisper.cpp, if it was installed next to Captionarr (`whisper-vulkan\whisper-cli.exe`)
/// or in the data folder's tools. Works with AMD, NVIDIA and Intel graphics.
pub fn whisper_gpu() -> Option<PathBuf> {
    let name = if cfg!(windows) { "whisper-cli.exe" } else { "whisper-cli" };
    [paths::exe_dir().join("whisper-vulkan"), paths::data_dir().join("tools").join("whisper-vulkan")]
        .into_iter()
        .map(|d| d.join(name))
        .find(|p| p.is_file())
}

pub fn model_mb(model: &str) -> u64 {
    match model.trim_end_matches(".en") {
        "tiny" => 75,
        "small" => 465,
        "medium" => 1500,
        _ => 142,
    }
}

/// Path of a speech model (downloads it the first time).
pub fn whisper_model(model: &str, say: &dyn Fn(String)) -> Result<PathBuf> {
    if !model.chars().all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-') {
        bail!("bad model name");
    }
    let p = paths::sub("models").join(format!("ggml-{model}.bin"));
    if p.is_file() {
        return Ok(p);
    }
    let _g = BUSY.lock();
    if p.is_file() {
        return Ok(p);
    }
    say(format!("Downloading the speech model '{model}' (one time only, about {} MB)…", model_mb(model)));
    let url = format!("https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-{model}.bin");
    let r = download(&url, &p, &format!("Downloading speech model {model}"));
    *STATE.lock() = None;
    r.map_err(|e| anyhow!("couldn't download the speech model: {e}"))?;
    Ok(p)
}

pub fn status() -> Value {
    json!({"ffmpeg": tools::find("ffmpeg").is_some(), "downloading": state()})
}
