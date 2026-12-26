//! Sync history: which videos have had a subtitle synced (or checked) at least once. Kept in history.json in
//! the data folder, separate from Jellyfin, so it survives restarts and library reloads. Entries are matched to
//! library items by the video's path (case-insensitive) and, as a fallback, by Jellyfin's item id.
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use crate::paths;

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct Entry {
    #[serde(default)]
    pub path: String,
    #[serde(default)]
    pub item_id: String,
    #[serde(default)]
    pub title: String,
    pub time: String,
    /// "synced", "deep", "picture" (read from a picture subtitle), "checked" (left as is), "marked" (by hand),
    /// "imported" or "removed" (a wrong subtitle was taken away; not a sync)
    pub how: String,
    #[serde(default)]
    pub info: String,
    #[serde(default)]
    pub subtitle: String,
    /// size:mtime of the subtitle right after the sync, to notice it was replaced later
    #[serde(default)]
    pub sub_key: String,
    /// what the sync did: new time = old time × ratio + shift (kind "linear"), or "piecewise" / "deep"
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shift_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ratio: Option<f64>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub kind: String,
    /// copy of the subtitle from before the change (a file in the `undo` folder), and the name it had
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub original: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub original_name: String,
    /// further subtitles that went at the same time: (name, copy)
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub others: Vec<(String, String)>,
}

/// Frame-rate changes a sync can make.
const RATIOS: [f64; 6] = [24.0 / 25.0, 23.976 / 25.0, 25.0 / 23.976, 25.0 / 24.0, 23.976 / 24.0, 24.0 / 23.976];

static SHIFT_RE: LazyLock<regex::Regex> = LazyLock::new(|| regex::Regex::new(r"shifted ([+-]?\d+(?:\.\d+)?)s").unwrap());
static RATIO_RE: LazyLock<regex::Regex> = LazyLock::new(|| regex::Regex::new(r"frame rate \([×x]\s*(\d+\.\d+)\)").unwrap());
static MATCH_RE: LazyLock<regex::Regex> = LazyLock::new(|| regex::Regex::new(r"(\d+)% → (\d+)%").unwrap());

impl Entry {
    /// (shift ms, ratio) when the last sync was a plain shift, with or without a frame-rate change. Records of
    /// older versions only have the text ("shifted -125.93s and fixed the frame rate (×0.9590), …").
    pub fn linear(&self) -> Option<(i64, f64)> {
        if !self.kind.is_empty() {
            return match (self.shift_ms, self.kind.as_str()) {
                (_, "piecewise" | "deep") => None,
                (Some(s), _) => Some((s, self.ratio.unwrap_or(1.0))),
                _ => None,
            };
        }
        if self.how != "synced" {
            return None;
        }
        let shift = (SHIFT_RE.captures(&self.info)?[1].parse::<f64>().ok()? * 1000.0).round() as i64;
        let ratio = if self.info.contains("frame rate") {
            let r = RATIO_RE.captures(&self.info)?[1].parse::<f64>().ok()?;
            // the text is rounded to four digits; only the exact value turns it back
            RATIOS.into_iter().find(|x| (x - r).abs() < 0.0003)?
        } else {
            1.0
        };
        Some((shift, ratio))
    }

    /// Match before and after, in percent.
    fn matches(&self) -> Option<(f64, f64)> {
        let c = MATCH_RE.captures(&self.info)?;
        Some((c[1].parse().ok()?, c[2].parse().ok()?))
    }

    /// Why this sync deserves a look. Empty when its evidence was good.
    fn doubts(&self, downloaded: bool) -> Vec<String> {
        let mut out = vec![];
        let by_sound = !self.info.contains("built-in subtitle");
        match self.how.as_str() {
            "synced" => {
                let (before, after) = self.matches().unwrap_or((0.0, 100.0));
                if let Some((shift, ratio)) = self.linear() {
                    let secs = shift as f64 / 1000.0;
                    if by_sound && after < 70.0 && (shift.abs() >= 30_000 || ratio != 1.0) {
                        let what = match (shift.abs() >= 30_000, ratio != 1.0) {
                            (true, true) => format!("moved {secs:+.0}s and changed the frame rate"),
                            (true, false) => format!("moved {secs:+.0}s"),
                            _ => "changed the frame rate".into(),
                        };
                        out.push(format!("{what} going only by the sound, with a {after:.0}% match"));
                    } else if before >= 55.0 && after - before < 4.0 && (shift.abs() >= 1000 || ratio != 1.0) {
                        out.push(format!("it already matched ({before:.0}%) and was moved {secs:+.1}s for almost nothing ({after:.0}%)"));
                    }
                }
                if after < 50.0 {
                    out.push(format!("only a {after:.0}% match"));
                }
            }
            "checked" if downloaded && self.info.contains("left as is") => out.push("downloaded, and no position clearly fitted the video".into()),
            _ => {}
        }
        if out.is_empty() && self.info.contains('⚠') {
            out.push(match self.info.split_once(crate::jobs::pictures::UNCLEAR) {
                Some((_, words)) => format!("a few words of the picture subtitle were hard to read: {words}"),
                None => "the match was low".into(),
            });
        }
        out
    }
}

/// A subtitle Captionarr itself put next to a video.
#[derive(Clone, Debug, Serialize, Deserialize)]
struct Made {
    /// "picture", "builtin" or the site it came from
    source: String,
    key: String,
}

#[derive(Default, Serialize, Deserialize)]
struct Store {
    entries: Vec<Entry>,
    /// by path key of the subtitle
    #[serde(default)]
    made: HashMap<String, Made>,
}

pub struct History {
    store: Mutex<Store>,
    dirty: std::sync::atomic::AtomicBool,
}

pub static HISTORY: LazyLock<History> = LazyLock::new(|| {
    let store = crate::jobs::read_safely(&paths::file("history.json")).unwrap_or_default();
    History { store: Mutex::new(store), dirty: Default::default() }
});

pub fn path_key(p: &str) -> String {
    p.replace('\\', "/").to_lowercase()
}

pub fn file_key(p: &Path) -> String {
    std::fs::metadata(p)
        .ok()
        .and_then(|m| Some(format!("{}:{}", m.len(), m.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()?.as_secs())))
        .unwrap_or_default()
}

fn now() -> String {
    chrono::Local::now().format("%Y-%m-%d %H:%M").to_string()
}

impl History {
    /// Note a change; it is written out a moment later by the queue's saver thread (megabytes with a big library).
    fn save(&self) {
        self.dirty.store(true, std::sync::atomic::Ordering::SeqCst);
    }

    /// Write the history to disk now, if it changed.
    pub fn flush(&self) {
        if !self.dirty.swap(false, std::sync::atomic::Ordering::SeqCst) {
            return;
        }
        let data = serde_json::to_vec(&*self.store.lock()).unwrap_or_default();
        if let Err(e) = crate::jobs::write_safely(&paths::file("history.json"), &data) {
            tracing::error!("couldn't save the sync history: {e}");
            self.save();
        }
    }

    fn is_for(e: &Entry, key: &str, item_id: &str) -> bool {
        if e.path.is_empty() { e.item_id == item_id } else { path_key(&e.path) == key }
    }

    /// The record of one video.
    pub fn find(&self, video: &str, item_id: &str) -> Option<Entry> {
        let key = path_key(video);
        let s = self.store.lock();
        s.entries.iter().rev().find(|e| Self::is_for(e, &key, item_id)).or_else(|| s.entries.iter().rev().find(|e| e.item_id == item_id)).cloned()
    }

    /// Set the record of one video (replacing the one it has). Time and subtitle key are filled in.
    pub fn put(&self, mut e: Entry) {
        let key = path_key(&e.path);
        if e.time.is_empty() {
            e.time = now();
        }
        let mut s = self.store.lock();
        s.entries.retain(|x| !Self::is_for(x, &key, &e.item_id));
        s.entries.push(e);
        self.save();
    }

    /// Go back to an earlier record (or none): what was tried in between came to nothing.
    pub fn put_back(&self, video: &str, item_id: &str, e: Option<Entry>) {
        match e {
            Some(e) => self.put(e),
            None => { self.forget(video, item_id); }
        }
    }

    /// `sub` was turned into another format, `new`: its sync record goes along, with a copy of the file from before.
    pub fn converted(&self, video: &str, item_id: &str, title: &str, sub: &Path, new: &Path, original: String, was_made: bool) {
        let name = |p: &Path| p.file_name().map(|f| f.to_string_lossy().to_string()).unwrap_or_default();
        let record = self.find(video, item_id);
        // there is one record per video: the second subtitle (hearing-impaired) doesn't take it from the first
        let other = record.as_ref().map(|e| !e.subtitle.is_empty() && e.subtitle != name(sub) && crate::jobs::is_sdh_file(sub)).unwrap_or(false);
        let mut e = record.filter(|e| e.subtitle == name(sub)).unwrap_or_else(|| Entry {
            path: video.into(), item_id: item_id.into(), title: title.into(), how: "converted".into(),
            info: "converted to .srt, timing not checked".into(), ..Default::default()
        });
        e.original = original;
        e.original_name = name(sub);
        (e.subtitle, e.sub_key) = (name(new), file_key(new));
        if !other {
            self.put(e);
        }
        if was_made {
            let mut s = self.store.lock();
            if let Some(m) = s.made.remove(&path_key(&sub.to_string_lossy())) {
                s.made.insert(path_key(&new.to_string_lossy()), Made { source: m.source, key: file_key(new) });
            }
        }
        self.save();
    }

    /// Remember that Captionarr itself made this subtitle.
    pub fn made(&self, sub: &Path, source: &str) {
        let mut s = self.store.lock();
        s.made.insert(path_key(&sub.to_string_lossy()), Made { source: source.into(), key: file_key(sub) });
        self.save();
    }

    /// Captionarr made this subtitle, and nobody changed it since.
    pub fn made_by_app(&self, sub: &Path) -> bool {
        let s = self.store.lock();
        s.made.get(&path_key(&sub.to_string_lossy())).map(|m| m.key == file_key(sub)).unwrap_or(false)
    }

    /// The app's own subtitle was changed and put back as it was: still its own work.
    pub fn same_again(&self, sub: &Path) {
        let key = path_key(&sub.to_string_lossy());
        let mut s = self.store.lock();
        if let Some(m) = s.made.get_mut(&key) {
            m.key = file_key(sub);
        }
        self.save();
    }

    /// A person corrected words in it on the page: still the same subtitle, but no longer just the app's own work (a
    /// later read of the pictures won't replace it).
    pub fn touched(&self, video: &str, item_id: &str, sub: &Path) {
        let key = path_key(video);
        let mut s = self.store.lock();
        if let Some(e) = s.entries.iter_mut().rev().find(|e| Self::is_for(e, &key, item_id)) {
            e.sub_key = file_key(sub);
        }
        self.save();
    }

    /// After a sync changed `sub` in place: keep what's needed to undo it, and that the app made it (if it did).
    pub fn synced_file(&self, video: &str, item_id: &str, sub: &Path, was_made: bool, transform: &Value, original: Option<String>) {
        let key = path_key(video);
        let mut s = self.store.lock();
        if let Some(e) = s.entries.iter_mut().rev().find(|e| Self::is_for(e, &key, item_id)) {
            e.shift_ms = transform["shift_ms"].as_f64().map(|x| x.round() as i64);
            e.ratio = transform["ratio"].as_f64();
            e.kind = transform["kind"].as_str().unwrap_or("").into();
            e.original = original.unwrap_or_default();
            e.sub_key = file_key(sub);
        }
        if was_made {
            if let Some(m) = s.made.get_mut(&path_key(&sub.to_string_lossy())) {
                m.key = file_key(sub);
            }
        }
        self.save();
    }

    /// The last change was undone: the video has no sync on record any more.
    pub fn undone(&self, video: &str, item_id: &str, restored: &Path) {
        let key = path_key(video);
        let mut s = self.store.lock();
        s.entries.retain(|e| !Self::is_for(e, &key, item_id));
        if let Some(m) = s.made.get_mut(&path_key(&restored.to_string_lossy())) {
            m.key = file_key(restored);
        }
        self.save();
    }

    /// Past syncs that rested on weak evidence, newest first (the "Needs a look" list). Ones whose subtitle was
    /// changed, replaced or deleted since are left out, as are videos marked as synced by hand.
    pub fn audit(&self) -> Vec<Value> {
        let entries = self.store.lock().entries.clone();
        let got = crate::jobs::JOBS.downloaded_items(); // asking the queue about every video would take minutes
        let mut out = vec![];
        for e in entries.iter().rev().filter(|e| !e.path.is_empty() && !e.subtitle.is_empty()) {
            let sub: PathBuf = Path::new(&e.path).parent().unwrap_or(Path::new(".")).join(&e.subtitle);
            let downloaded = e.how == "checked" && e.info.contains("left as is")
                && (got.contains(&e.item_id) || self.made_by_app(&sub))
                && (self.made_by_app(&sub) || crate::jobs::JOBS.downloaded_by_app(&e.item_id, &e.subtitle));
            let why = e.doubts(downloaded);
            if why.is_empty() || (!e.sub_key.is_empty() && file_key(&sub) != e.sub_key) {
                continue;
            }
            let Some(it) = crate::library::LIBRARY.get(&e.item_id) else { continue };
            let undo = crate::jobs::undo::way_back(e);
            out.push(json!({"item_id": e.item_id, "title": crate::jobs::Jobs::title(&it), "series_id": it.series_id, "subtitle": e.subtitle, "time": e.time, "how": e.how, "info": e.info,
                            "reasons": why, "can_undo": undo.is_ok(), "undo_note": undo.err()}));
        }
        out
    }

    /// Remember that this video's subtitle was synced (how: synced / deep / checked / marked).
    pub fn record(&self, video: &str, item_id: &str, title: &str, sub: Option<&Path>, how: &str, info: &str) {
        let key = path_key(video);
        let sub_key = sub.map(file_key).unwrap_or_default();
        // "it's fine" says nothing new about the file: what was done to it before can still be undone
        let was = self.find(video, item_id).filter(|e| how == "marked" && !e.sub_key.is_empty() && e.sub_key == sub_key);
        let (mut back, linear) = (Entry::default(), was.as_ref().and_then(|e| e.linear()));
        if let Some(e) = was {
            back = Entry { shift_ms: e.shift_ms, ratio: e.ratio, kind: e.kind, original: e.original, original_name: e.original_name, ..back };
            if let (Some((shift, ratio)), true) = (linear, back.kind.is_empty()) {
                (back.shift_ms, back.ratio, back.kind) = (Some(shift), Some(ratio), "linear".into());
            }
        }
        let mut s = self.store.lock();
        s.entries.retain(|e| !Self::is_for(e, &key, item_id));
        s.entries.push(Entry {
            path: video.to_string(),
            item_id: item_id.to_string(),
            title: title.to_string(),
            time: now(),
            how: how.to_string(),
            info: info.chars().take(300).collect(),
            subtitle: sub.and_then(|p| p.file_name()).map(|f| f.to_string_lossy().to_string()).unwrap_or_default(),
            sub_key,
            ..back
        });
        self.save();
    }

    /// Forget many videos at once (path, item id).
    pub fn forget_all(&self, gone: &[(String, String)]) {
        let keys: std::collections::HashSet<String> = gone.iter().map(|g| path_key(&g.0)).collect();
        let ids: std::collections::HashSet<&str> = gone.iter().map(|g| g.1.as_str()).collect();
        let mut s = self.store.lock();
        let n = s.entries.len();
        s.entries.retain(|e| !keys.contains(&path_key(&e.path)) && !ids.contains(e.item_id.as_str()));
        if s.entries.len() != n {
            self.save();
        }
    }

    pub fn forget(&self, video: &str, item_id: &str) -> bool {
        let key = path_key(video);
        let mut s = self.store.lock();
        let n = s.entries.len();
        s.entries.retain(|e| path_key(&e.path) != key && e.item_id != item_id);
        let changed = s.entries.len() != n;
        if changed {
            self.save();
        }
        changed
    }

    /// Lookup tables for a library reload: by path key and by item id.
    pub fn index(&self) -> (HashMap<String, Entry>, HashMap<String, Entry>) {
        let s = self.store.lock();
        let mut by_path = HashMap::new();
        let mut by_id = HashMap::new();
        for e in &s.entries {
            if !e.path.is_empty() {
                by_path.insert(path_key(&e.path), e.clone());
            }
            if !e.item_id.is_empty() {
                by_id.insert(e.item_id.clone(), e.clone());
            }
        }
        (by_path, by_id)
    }

    /// Fill in paths for entries that only had an item id (e.g. imported), now that the library is loaded.
    pub fn attach_paths(&self, id_to_path: &HashMap<String, String>) {
        let mut s = self.store.lock();
        let mut changed = false;
        for e in s.entries.iter_mut().filter(|e| e.path.is_empty()) {
            if let Some(p) = id_to_path.get(&e.item_id) {
                e.path = p.clone();
                changed = true;
            }
        }
        if changed {
            self.save();
        }
    }

    /// One-time import of syncs done by the Docker version (its config/jobs.json).
    pub fn import_docker_jobs(&self, jobs_json: &Path) -> usize {
        let Ok(b) = std::fs::read(jobs_json) else { return 0 };
        let Ok(Value::Array(jobs)) = serde_json::from_slice::<Value>(&b) else { return 0 };
        let mut s = self.store.lock();
        let known: std::collections::HashSet<String> = s.entries.iter().map(|e| e.item_id.clone()).collect();
        let mut n = 0;
        for j in &jobs {
            let msg = j["message"].as_str().unwrap_or("");
            let ok = j["status"] == "done" && matches!(j["mode"].as_str(), Some("sync" | "auto" | "deep"));
            let synced = msg.contains("ynced:") || msg.contains("left as is") || msg.contains("already in sync");
            let Some(id) = j["item_id"].as_str() else { continue };
            if !ok || !synced || known.contains(id) || s.entries.iter().any(|e| e.item_id == id) {
                continue;
            }
            s.entries.push(Entry {
                item_id: id.to_string(),
                title: j["title"].as_str().unwrap_or("").to_string(),
                time: format!("{} (Docker version)", j["created"].as_str().unwrap_or("")),
                how: if msg.contains("left as is") || msg.contains("already in sync") { "checked".into() } else { "imported".into() },
                info: msg.chars().take(300).collect(),
                ..Default::default()
            });
            n += 1;
        }
        if n > 0 {
            self.save();
        }
        n
    }
}

/// What the page shows for an item.
pub fn public(e: &Entry, current_sub: Option<&Path>) -> Value {
    let changed = !e.sub_key.is_empty() && current_sub.map(|p| file_key(p) != e.sub_key).unwrap_or(true);
    json!({"time": e.time, "how": e.how, "info": e.info, "subtitle": e.subtitle, "changed": changed, "can_undo": crate::jobs::undo::way_back(e).is_ok()})
}

#[cfg(test)]
mod tests {
    use super::*;

    fn e(how: &str, info: &str) -> Entry {
        Entry { how: how.into(), info: info.into(), ..Default::default() }
    }

    #[test]
    fn reads_old_records() {
        let l = |i: &str| e("synced", i).linear();
        assert_eq!(l("shifted -125.93s and fixed the frame rate (×0.9590), speech match 51% → 58%"), Some((-125_930, 23.976 / 25.0)));
        assert_eq!(l("shifted +4.21s, speech match 40% → 66%"), Some((4_210, 1.0)));
        assert_eq!(l("shifted -0.50s and fixed the frame rate (×1.0427)"), Some((-500, 25.0 / 23.976)));
        assert_eq!(l("shifted -0.50s and fixed the frame rate (×1.0417)"), Some((-500, 25.0 / 24.0)));
        assert_eq!(l("shifted -0.50s and fixed the frame rate (×0.9600)"), Some((-500, 24.0 / 25.0)));
        assert_eq!(l("shifted -0.50s and fixed the frame rate (×0.9990)"), Some((-500, 23.976 / 24.0)));
        assert_eq!(l("shifted -0.50s and fixed the frame rate (×1.0010)"), Some((-500, 24.0 / 23.976)));
        assert_eq!(l("shifted -0.50s and fixed the frame rate (×0.9700)"), None);
        assert_eq!(l("piecewise, speech match 40% → 66%"), None);
        assert_eq!(e("deep", "deep sync: each line retimed").linear(), None);
        let new = Entry { kind: "piecewise".into(), shift_ms: Some(10), ..e("synced", "shifted +0.01s") };
        assert_eq!(new.linear(), None);
    }

    #[test]
    fn weak_evidence() {
        let d = |h: &str, i: &str, dl: bool| !e(h, i).doubts(dl).is_empty();
        assert!(d("synced", "shifted -125.93s and fixed the frame rate (×0.9590), speech match 51% → 58%", false));
        assert!(d("synced", "shifted -0.40s and fixed the frame rate (×0.9990), speech match 60% → 63%", false));
        assert!(d("synced", "shifted +12.30s, speech match 64% → 66%", false));
        assert!(d("synced", "shifted +2.00s, speech match 12% → 41% ⚠ low — check it", false));
        assert!(d("checked", "left as is — a -157s shift only moved speech match 51% → 58%, too little to trust", true));
        assert!(!d("checked", "left as is — no better position found (speech match 63%)", false));
        assert!(!d("synced", "shifted +2.00s, speech match 30% → 67%", false));
        assert!(!d("synced", "shifted -45.00s against the built-in subtitle, timing match with the built-in subtitle 10% → 88%", false));
        assert!(!d("synced", "shifted -45.00s, speech match 10% → 78%", false));
        assert!(!d("marked", "marked as synced by hand", true));
    }
}
