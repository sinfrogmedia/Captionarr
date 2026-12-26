//! Turning the .ass / .ssa files next to a video into .srt (what TVs can show). The original is kept for Undo.
use std::path::{Path, PathBuf};

use super::{file_name, refresh_jellyfin, swap, undo, Job};
use crate::history::HISTORY;
use crate::library::{ext_of, Item};
use crate::{config, subs};

fn is_ass(p: &Path) -> bool {
    matches!(ext_of(&p.to_string_lossy()).as_str(), "ass" | "ssa")
}

/// Should this file be converted without being asked?
pub fn wanted(p: &Path) -> bool {
    is_ass(p) && config::flag("ass_to_srt")
}

/// Convert one file. `before`: what Undo should bring back (the file as it was before this job). Returns the new name.
pub fn convert_file(job: &Job, it: &Item, video: &str, sub: &Path, before: &[u8]) -> Result<String, String> {
    let target = sub.with_extension("srt");
    if target.exists() {
        return Err(format!("there already is a {}", file_name(&target)));
    }
    let file = subs::read_file(sub).map_err(|e| format!("couldn't read it ({e})"))?;
    let (text, r) = crate::tosrt::convert(&file)?;
    let made = HISTORY.made_by_app(sub);
    let kept = undo::keep(before).map_err(|e| format!("couldn't keep a copy of it ({e})"))?;
    let tmp = job.tmp(sub.parent().unwrap_or(Path::new(".")), "convert.srt");
    std::fs::write(&tmp, text).map_err(|e| { super::cleanup(&tmp); format!("couldn't write the .srt ({e})") })?;
    swap(&tmp, &target)?;
    if let Err(e) = std::fs::remove_file(sub) {
        let _ = std::fs::remove_file(&target);
        return Err(format!("couldn't replace it ({e})"));
    }
    HISTORY.converted(video, &it.id, &job.title, sub, &target, kept, made);
    let left_out = if r.songs_left_out > 0 { format!(", {} song lines left out (not English, or cut into pieces)", r.songs_left_out) } else { String::new() };
    job.say(format!("{} is now {}: {} spoken lines, {} signs{left_out}", file_name(sub), file_name(&target), r.said, r.signs));
    Ok(file_name(&target))
}

/// The Convert to SRT button.
pub fn run(job: &Job, it: &Item, video: &str, existing: &[PathBuf]) -> (bool, String) {
    let list: Vec<&PathBuf> = existing.iter().filter(|p| is_ass(p)).collect();
    if list.is_empty() {
        return (true, if existing.is_empty() { "Nothing to do: no subtitle file next to this video" } else { "Nothing to do: the subtitle is already an .srt" }.into());
    }
    let (mut done, mut wrong) = (vec![], vec![]);
    for p in list {
        let before = std::fs::read(p).unwrap_or_default();
        match convert_file(job, it, video, p, &before) {
            Ok(n) => done.push(n),
            Err(e) => wrong.push(format!("{} stays as it is: {e}", file_name(p))),
        }
    }
    refresh_jellyfin(it);
    if !wrong.is_empty() {
        return (false, [done.iter().map(|n| format!("converted {n}")).collect(), wrong].concat().join("; "));
    }
    (true, format!("Converted to {} (Undo brings the .ass back)", done.join(" and ")))
}
