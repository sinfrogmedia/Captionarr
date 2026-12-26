//! Built-in (embedded) subtitle tracks, read with ffprobe and cached in probe.json by path + size + mtime.
use anyhow::{anyhow, Result};
use parking_lot::Mutex;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::LazyLock;

use crate::{paths, tools};

const TEXT_CODECS: &[&str] = &["subrip", "srt", "ass", "ssa", "mov_text", "webvtt", "text"];
const IMAGE_CODECS: &[&str] = &["hdmv_pgs_subtitle", "pgssub", "dvd_subtitle", "dvdsub", "dvb_subtitle", "xsub"];
static SDH_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\b(sdh|cc|hoh)\b|hearing").unwrap());
static PART_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\b(forced|signs?|songs?|karaoke|foreign (parts|dialogue))\b").unwrap());
static FULL_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\b(full|dialog(ue)?|complete)\b").unwrap());

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SubStream {
    pub index: i64,
    pub codec: String,
    pub kind: String, // text | image | other
    pub lang: String,
    pub title: String,
    pub forced: bool,
    pub sdh: bool,
    #[serde(default)]
    pub commentary: bool,
}

/// A sound track.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct AudioStream {
    /// number among the sound tracks (0 = the first)
    pub n: usize,
    /// number among all tracks of the file
    pub index: i64,
    pub codec: String,
    pub channels: i64,
    /// as tagged, "" when it isn't
    pub lang: String,
    pub title: String,
    pub default: bool,
    /// a commentary, or a description for the blind: not what people mean by "the sound"
    #[serde(default)]
    pub extra: bool,
    /// how long it is, when the file says so (0 = it doesn't)
    #[serde(default)]
    pub seconds: f64,
}

/// Seconds of a track, from the file's own notes. None when it doesn't say.
pub fn track_seconds(s: &Value) -> Option<f64> {
    if let Some(d) = s["duration"].as_str().and_then(|x| x.parse::<f64>().ok()) {
        return Some(d);
    }
    let t = s["tags"].as_object()?.iter().find(|(k, _)| k.eq_ignore_ascii_case("DURATION"))?.1.as_str()?;
    let p: Vec<f64> = t.split(':').map(|x| x.parse().unwrap_or(0.0)).collect();
    (p.len() == 3).then(|| p[0] * 3600.0 + p[1] * 60.0 + p[2])
}

/// Its own name says that it's only a part: signs, songs, forced lines.
pub fn named_a_part(title: &str) -> bool {
    PART_RE.is_match(title)
}

/// Sound that isn't the film's own: someone talking about it, or describing it, or only its music.
static EXTRA_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)comment|kom+ent|comentari|comentár|commento|коммент|комент|コメンタリ|解説|评论|評論|yorum|descri|audiobeschreib|hörfilm|syntolk|tyflo|тифло|\b(ad|dvs)\b|isolated|\bscore\b|\bmusic (only|and|&|track)|karaoke").unwrap());

pub fn audio_streams(info: &Value) -> Vec<AudioStream> {
    info["streams"].as_array().into_iter().flatten().filter(|s| s["codec_type"] == "audio").enumerate().map(|(n, s)| {
        let tag = |k: &str| s["tags"].as_object().and_then(|t| t.iter().find(|(x, _)| x.eq_ignore_ascii_case(k))).and_then(|(_, v)| v.as_str()).unwrap_or("").to_string();
        let (lang, title) = (tag("language").to_lowercase(), tag("title"));
        AudioStream {
            n, index: s["index"].as_i64().unwrap_or(0), codec: s["codec_name"].as_str().unwrap_or("").into(), channels: s["channels"].as_i64().unwrap_or(2),
            lang: if lang == "und" { String::new() } else { lang }, default: s["disposition"]["default"] == 1,
            extra: s["disposition"]["comment"] == 1 || s["disposition"]["visual_impaired"] == 1 || EXTRA_RE.is_match(&title), title,
            seconds: track_seconds(s).unwrap_or(0.0),
        }
    }).collect()
}

/// videos ffprobe couldn't read, with the size:mtime they had then
static FAILED: LazyLock<parking_lot::Mutex<std::collections::HashMap<String, String>>> = LazyLock::new(Default::default);

pub fn ffprobe(path: &str) -> Result<Value> {
    let out = tools::command(tools::ffprobe())
        .args(["-v", "error", "-print_format", "json", "-show_streams", "-show_format", "-show_chapters", path])
        .output()
        .map_err(|e| anyhow!("can't run ffprobe ({e}) — is ffmpeg installed?"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(anyhow!("{}", err.trim().lines().last().unwrap_or("ffprobe failed").chars().take(200).collect::<String>()));
    }
    Ok(serde_json::from_slice(&out.stdout)?)
}

pub fn subtitle_streams(info: &Value) -> Vec<SubStream> {
    let mut out = vec![];
    for s in info["streams"].as_array().into_iter().flatten() {
        if s["codec_type"] != "subtitle" {
            continue;
        }
        let tags: HashMap<String, String> = s["tags"]
            .as_object()
            .map(|o| o.iter().map(|(k, v)| (k.to_lowercase(), v.as_str().unwrap_or("").to_string())).collect())
            .unwrap_or_default();
        let disp = &s["disposition"];
        let codec = s["codec_name"].as_str().unwrap_or("").to_lowercase();
        let title = tags.get("title").cloned().unwrap_or_default();
        // "Signs & Songs", "Forced": only part of the dialogue, whatever its flags say ("Full Subtitles" is all of it)
        let part = PART_RE.is_match(&title) && !FULL_RE.is_match(&title);
        out.push(SubStream {
            index: s["index"].as_i64().unwrap_or(0),
            kind: if TEXT_CODECS.contains(&codec.as_str()) {
                "text"
            } else if IMAGE_CODECS.contains(&codec.as_str()) {
                "image"
            } else {
                "other"
            }
            .into(),
            codec,
            lang: tags.get("language").cloned().unwrap_or_else(|| "und".into()).to_lowercase(),
            forced: disp["forced"].as_i64() == Some(1) || part,
            sdh: disp["hearing_impaired"].as_i64() == Some(1) || SDH_RE.is_match(&title),
            commentary: disp["comment"].as_i64() == Some(1) || title.to_lowercase().contains("commentary"),
            title,
        });
    }
    out
}

#[derive(Serialize, Deserialize, Clone)]
struct Entry {
    k: String,
    subs: Vec<SubStream>,
    /// None: read by an older version, which didn't look at the sound
    #[serde(default)]
    audio: Option<Vec<AudioStream>>,
}

pub struct ProbeCache {
    cache: Mutex<HashMap<String, Entry>>,
    dirty: AtomicUsize,
    pub running: AtomicBool,
    pub done: AtomicUsize,
    pub total: AtomicUsize,
    pending: Mutex<Option<Vec<(String, String)>>>, // (item id, path)
}

pub static PROBES: LazyLock<ProbeCache> = LazyLock::new(|| {
    let mut cache: HashMap<String, Entry> = std::fs::read(paths::file("probe.json"))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default();
    // read by an older version, which didn't go by the title
    for s in cache.values_mut().flat_map(|e| e.subs.iter_mut()) {
        s.forced |= PART_RE.is_match(&s.title) && !FULL_RE.is_match(&s.title);
    }
    ProbeCache {
        cache: Mutex::new(cache),
        dirty: AtomicUsize::new(0),
        running: AtomicBool::new(false),
        done: AtomicUsize::new(0),
        total: AtomicUsize::new(0),
        pending: Mutex::new(None),
    }
});

fn key(path: &str) -> Option<String> {
    let m = std::fs::metadata(path).ok()?;
    let mtime = m.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()?.as_secs();
    Some(format!("{}:{}", m.len(), mtime))
}

impl ProbeCache {
    fn save(&self, force: bool) {
        if !force && self.dirty.fetch_add(1, Ordering::Relaxed) < 200 {
            return;
        }
        self.dirty.store(0, Ordering::Relaxed);
        let data = serde_json::to_vec(&*self.cache.lock()).unwrap_or_default();
        let _ = paths::write_atomic(&paths::file("probe.json"), &data);
    }

    /// Built-in subtitle list of a video (probes if not cached or the file changed). None if unreadable.
    pub fn get(&self, path: &str, refresh: bool) -> Option<Vec<SubStream>> {
        self.look(path, refresh, false).map(|e| e.subs)
    }

    /// The sound tracks of a video, the same way.
    pub fn audio(&self, path: &str) -> Option<Vec<AudioStream>> {
        self.look(path, false, true)?.audio
    }

    fn look(&self, path: &str, refresh: bool, sound: bool) -> Option<Entry> {
        let k = key(path)?;
        if !refresh {
            if let Some(e) = self.cache.lock().get(path) {
                if e.k == k && (e.audio.is_some() || !sound) {
                    return Some(e.clone());
                }
            }
            // a damaged or half-copied video isn't probed again (and logged again) until the file changes
            if FAILED.lock().get(path) == Some(&k) {
                return None;
            }
        }
        match ffprobe(path) {
            Ok(info) => {
                let e = Entry { k, subs: subtitle_streams(&info), audio: Some(audio_streams(&info)) };
                self.cache.lock().insert(path.to_string(), e.clone());
                self.save(false);
                Some(e)
            }
            Err(e) => {
                if tools::find("ffprobe").is_none() {
                    return None; // still on its way: that says nothing about the video
                }
                tracing::info!("probe failed for {path}: {e}");
                FAILED.lock().insert(path.to_string(), k);
                None
            }
        }
    }

    pub fn cached(&self, path: &str) -> Option<Vec<SubStream>> {
        self.cache.lock().get(path).map(|e| e.subs.clone())
    }

    /// What is known of a video's tracks, when that is about the file as it is now.
    pub fn known(&self, path: &str) -> Option<(Vec<SubStream>, Vec<AudioStream>)> {
        let k = key(path)?;
        let c = self.cache.lock();
        let e = c.get(path).filter(|e| e.k == k)?;
        Some((e.subs.clone(), e.audio.clone()?))
    }

    pub fn cached_audio(&self, path: &str) -> Option<Vec<AudioStream>> {
        self.cache.lock().get(path)?.audio.clone()
    }

    /// Fill the cache for these items in the background; `on_result(id, subs)` is called for each.
    /// A newer list replaces one still waiting.
    pub fn scan_async(&'static self, items: Vec<(String, String)>, on_result: fn(&str, Vec<SubStream>, Vec<AudioStream>)) {
        *self.pending.lock() = Some(items);
        if self.running.swap(true, Ordering::SeqCst) {
            return;
        }
        std::thread::spawn(move || {
            loop {
                let next = self.pending.lock().take();
                let Some(batch) = next else { break };
                // the first start: ffmpeg is still being downloaded
                while tools::find("ffprobe").is_none() {
                    std::thread::sleep(std::time::Duration::from_secs(3));
                }
                self.total.store(batch.len(), Ordering::Relaxed);
                self.done.store(0, Ordering::Relaxed);
                for (i, (id, path)) in batch.iter().enumerate() {
                    if let Some(e) = self.look(path, false, true) {
                        on_result(id, e.subs, e.audio.unwrap_or_default());
                    }
                    self.done.store(i + 1, Ordering::Relaxed);
                }
                let keep: std::collections::HashSet<&String> = batch.iter().map(|(_, p)| p).collect();
                let gone = {
                    let mut c = self.cache.lock();
                    let n = c.len();
                    c.retain(|p, _| keep.contains(p));
                    n - c.len()
                };
                if gone > 0 || self.dirty.load(Ordering::Relaxed) > 0 {
                    self.save(true); // 12 MB for a big library: not when nothing changed
                }
            }
            self.running.store(false, Ordering::SeqCst);
            // a list that came in just now, between the last look and here
            let late = self.pending.lock().take();
            if let Some(l) = late {
                self.scan_async(l, on_result);
            }
        });
    }

    pub fn state(&self) -> Value {
        serde_json::json!({"running": self.running.load(Ordering::Relaxed), "done": self.done.load(Ordering::Relaxed),
                           "total": self.total.load(Ordering::Relaxed)})
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn partial_tracks_by_title() {
        let forced = |t: &str| subtitle_streams(&serde_json::json!({"streams": [{"codec_type": "subtitle", "codec_name": "hdmv_pgs_subtitle", "index": 2,
            "tags": {"language": "eng", "title": t}, "disposition": {}}]}))[0].forced;
        assert!(forced("Signs & Songs") && forced("English (Forced)"));
        assert!(!forced("Full Subtitles") && !forced("English") && !forced("Full Subtitles with Songs") && !forced("Dialogue + Signs"));
    }
}
