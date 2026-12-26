//! Undo: put a subtitle back as it was before the last sync (or before it was replaced). A plain shift, with or
//! without a frame-rate change, is turned back by calculation; anything else from a copy kept in the data folder's
//! `undo` folder. A subtitle that changed since is left alone.
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use super::{file_name, refresh_jellyfin, swap, Job};
use crate::history::{file_key, Entry, HISTORY};
use crate::library::Item;
use crate::{paths, subs};

const KEEP_BYTES: u64 = 500 * 1024 * 1024;

/// Keep a copy of a subtitle; returns the name it is kept under.
pub fn keep(content: &[u8]) -> std::io::Result<String> {
    let mut b = [0u8; 6];
    rand::RngCore::fill_bytes(&mut rand::rng(), &mut b);
    let name = format!("{}-{}.gz", chrono::Local::now().format("%Y%m%d%H%M%S"), crate::auth::hex(&b));
    let mut gz = flate2::write::GzEncoder::new(vec![], flate2::Compression::default());
    gz.write_all(content)?;
    paths::write_atomic(&paths::sub("undo").join(&name), &gz.finish()?)?;
    Ok(name)
}

fn kept(name: &str) -> std::io::Result<Vec<u8>> {
    let mut out = vec![];
    flate2::read::GzDecoder::new(std::fs::File::open(paths::sub("undo").join(name))?).read_to_end(&mut out)?;
    Ok(out)
}

/// Drop the oldest copies when the folder gets big (names start with the date).
pub fn prune() {
    let mut files: Vec<(PathBuf, u64)> = std::fs::read_dir(paths::sub("undo")).into_iter().flatten().filter_map(|e| e.ok())
        .filter_map(|e| Some((e.path(), e.metadata().ok()?.len()))).collect();
    files.sort();
    let mut total: u64 = files.iter().map(|f| f.1).sum();
    for (p, n) in files {
        if total <= KEEP_BYTES {
            break;
        }
        if std::fs::remove_file(p).is_ok() {
            total -= n;
        }
    }
}

/// new = old × ratio + shift, turned around. The text of every line stays as it is.
pub fn inverse(file: &mut subs::SubFile, shift_ms: i64, ratio: f64) {
    file.shift(-shift_ms);
    if ratio != 1.0 {
        file.scale(1.0 / ratio);
    }
}

/// Can this record be undone, and how? Err says why not (without looking at the subtitle file).
pub fn way_back(e: &Entry) -> Result<(), &'static str> {
    if e.original.is_empty() && e.kind.is_empty() && !matches!(e.how.as_str(), "synced" | "deep" | "picture" | "removed") {
        return Err("the last check didn't change the subtitle");
    }
    if !e.original.is_empty() || e.linear().is_some() {
        return Ok(());
    }
    Err("it was moved line by line, and the original wasn't kept")
}

pub fn run(job: &Job, it: &Item, video: &str) -> (bool, String) {
    job.set(Some("Undoing"), Some(10.0), None);
    let Some(e) = HISTORY.find(video, &it.id) else { return (false, "Nothing to undo — no sync is on record for this video".into()) };
    let folder = Path::new(video).parent().unwrap_or(Path::new("."));
    let sub = folder.join(&e.subtitle);
    let bak = folder.join(format!("{}.bak", e.subtitle));
    if e.how != "removed" {
        if e.subtitle.is_empty() || !sub.is_file() {
            return (false, "Nothing to undo — that subtitle isn't there any more".into());
        }
        if e.sub_key.is_empty() || file_key(&sub) != e.sub_key {
            return (false, format!("{} was changed or replaced since the last sync — left alone", e.subtitle));
        }
    }
    let (target, data, what) = if !e.original.is_empty() {
        let name = if e.original_name.is_empty() { &e.subtitle } else { &e.original_name };
        match kept(&e.original) {
            Ok(d) => (folder.join(name), d, "put back from the kept copy".to_string()),
            Err(err) => return (false, format!("The kept copy of the original can't be read ({err}) — left as it is")),
        }
    } else if let (Err(_), true) = (way_back(&e), bak.is_file()) {
        match std::fs::read(&bak) {
            Ok(d) => (sub.clone(), d, "put back from its .bak file".to_string()),
            Err(err) => return (false, format!("The .bak file can't be read ({err}) — left as it is")),
        }
    } else if let Err(why) = way_back(&e) {
        return (false, format!("Can't undo — {why}"));
    } else {
        let (shift, ratio) = e.linear().unwrap_or((0, 1.0));
        let mut f = match subs::read_file(&sub) {
            Ok(f) => f,
            Err(err) => return (false, format!("Couldn't read {} ({err})", e.subtitle)),
        };
        inverse(&mut f, shift, ratio);
        let how = format!("moved back {:+.2}s{}", -shift as f64 / 1000.0, if ratio != 1.0 { " and the frame rate change undone" } else { "" });
        (sub.clone(), f.write(&|_| true).into_bytes(), how)
    };
    if e.how == "removed" && target.exists() {
        return (false, format!("There is another {} now — left alone", file_name(&target)));
    }
    let tmp = job.tmp(folder, &format!("undo.{}", crate::library::ext_of(&target.to_string_lossy())));
    if let Err(err) = std::fs::write(&tmp, &data).map_err(|e| e.to_string()).and_then(|_| swap(&tmp, &target)) {
        super::cleanup(&tmp);
        return (false, format!("Couldn't write {}: {err}", file_name(&target)));
    }
    if !super::same_path(&target, &sub) && e.how != "removed" {
        let _ = std::fs::remove_file(&sub); // the subtitle that had taken its place
    }
    for (name, copy) in &e.others {
        let p = folder.join(name);
        if !p.exists() {
            if let Err(err) = kept(copy).and_then(|d| std::fs::write(&p, d)) {
                job.say(format!("Couldn't put {name} back ({err})"));
            }
        }
    }
    HISTORY.undone(video, &it.id, &target);
    refresh_jellyfin(it);
    (true, format!("Undone: {} is as it was before the last change ({what})", file_name(&target)))
}

/// Take a subtitle away, keeping a copy for Undo.
pub fn retire(job: &Job, it: &Item, video: &str, sub: &Path) -> Result<(), String> {
    let data = std::fs::read(sub).map_err(|e| e.to_string())?;
    let original = keep(&data).map_err(|e| e.to_string())?;
    std::fs::remove_file(sub).map_err(|e| e.to_string())?;
    HISTORY.put(Entry {
        path: video.into(), item_id: it.id.clone(), title: job.title.clone(), how: "removed".into(),
        info: format!("{} was for something else and was taken away", file_name(sub)), original, original_name: file_name(sub), ..Default::default()
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn there_and_back() {
        let t: String = (0..600).map(|i| format!("{}\n{} --> {}\nLine {i}\n\n", i + 1, subs::fmt_srt(200_000 + i * 3777), subs::fmt_srt(201_500 + i * 3777))).collect();
        for (shift, ratio) in [(-125_930, 23.976 / 25.0), (4_210, 1.0), (-900, 25.0 / 24.0)] {
            let before = subs::SubFile::parse(&t, "srt");
            let mut f = before.clone();
            f.scale(ratio);
            f.shift(shift);
            let mut back = subs::SubFile::parse(&f.write(&|_| true), "srt");
            inverse(&mut back, shift, ratio);
            for (a, b) in before.cues.iter().zip(&back.cues) {
                assert!((a.start - b.start).abs() <= 1 && (a.end - b.end).abs() <= 1 && a.text == b.text);
            }
        }
    }
}
