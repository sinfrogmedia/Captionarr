//! Finds videos whose only subtitle in your language is a picture one (a Blu-ray/DVD track inside the video, or a
//! .sup file next to it) and puts them in the queue on hold, ready to be started: Export / Find then look for a
//! text subtitle that lines up with the picture one. A video is offered again only after its file changes.
use parking_lot::Mutex;
use std::collections::HashMap;
use std::sync::LazyLock;
use std::time::Duration;

use crate::{config, jobs::JOBS, library::LIBRARY, paths};

static SEEN: LazyLock<Mutex<HashMap<String, String>>> = LazyLock::new(|| {
    let m = std::fs::read(paths::file("auto-found.json")).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
    Mutex::new(m)
});

pub fn key(path: &str) -> Option<String> {
    let m = std::fs::metadata(path).ok()?;
    let t = m.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()?.as_secs();
    Some(format!("{}:{t}", m.len()))
}

/// The app itself rewrote this video: it isn't a new one to offer again.
pub fn same_video(path: &str, before: Option<String>) {
    let mut seen = SEEN.lock();
    let pk = path.to_lowercase();
    if before.is_some() && seen.get(&pk) == before.as_ref() {
        if let Some(k) = key(path) {
            seen.insert(pk, k);
            let _ = paths::write_atomic(&paths::file("auto-found.json"), &serde_json::to_vec(&*seen).unwrap_or_default());
        }
    }
}

/// Look once; returns how many were put on hold.
pub fn check() -> usize {
    // (pictures can only be read in English)
    if !config::flag("auto_queue_pictures") || config::language() != "en" {
        return 0;
    }
    let found = LIBRARY.picture_only(&config::language());
    let busy = JOBS.busy_items();
    let mut new: Vec<(String, &str)> = vec![];
    {
        let mut seen = SEEN.lock();
        for (id, path, mode) in found {
            let Some(k) = key(&path) else { continue };
            let pk = path.to_lowercase();
            if seen.get(&pk) == Some(&k) || busy.contains(&id) {
                continue;
            }
            seen.insert(pk, k);
            new.push((id, mode));
        }
        if !new.is_empty() {
            let _ = paths::write_atomic(&paths::file("auto-found.json"), &serde_json::to_vec(&*seen).unwrap_or_default());
        }
    }
    let n = if new.is_empty() { 0 } else { JOBS.add_held(&new) };
    if n > 0 {
        tracing::info!("found {n} videos with only a picture subtitle — put on hold in the queue");
    }
    n
}

pub fn start() {
    std::thread::spawn(|| {
        std::thread::sleep(Duration::from_secs(90)); // let the library load and the built-in tracks be read
        loop {
            check();
            std::thread::sleep(Duration::from_secs(600));
        }
    });
}
