//! Export: take every built-in subtitle track out of a video. Before that, the built-in tracks in your language are
//! saved as `<video>.<lang>.srt` (regular) and `<video>.<lang>.sdh.srt` (hearing impaired), and subtitle files
//! already next to the video are synced against a built-in track while it still exists.
//!
//! A picture track in your language only goes when a full text subtitle that lines up with it is in place: read from
//! that very track, or matching it line by line. Otherwise the video stays exactly as it is.
//! The video and audio are copied as-is; the new copy is checked before it replaces the original.
use regex::Regex;
use serde_json::Value;
use std::collections::HashMap;
use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::Stdio;
use std::sync::LazyLock;
use std::time::Instant;

use crate::jobs::{cleanup, pictures, swap, Job};
use crate::library::{lang_key, lang_name, lang_matches, subtitle_files, Item, LIBRARY};
use crate::probe::{ffprobe, subtitle_streams, SubStream};
use crate::history::file_key;
use crate::{config, sync, tools};

static SDH_CUE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\s*[\[(♪#]|[\[(][^\])]{2,40}[\])]|^\s*-?\s*[A-Z][A-Z0-9 .'&-]{1,24}:").unwrap());
static SDH_NAME: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\.(sdh|hi|cc)\.").unwrap());

/// (number of lines, share of lines with sound cues / speaker labels)
fn sdh_profile(path: &Path) -> (usize, f64) {
    let Ok(f) = crate::subs::read_file(path) else { return (0, 0.0) };
    let tag = Regex::new(r"<[^>]+>|\{[^}]*\}").unwrap();
    let lines: Vec<String> = f
        .visible()
        .map(|(_, c)| tag.replace_all(&c.text.replace("\\N", "\n"), "").to_string())
        .filter(|t| !t.trim().is_empty())
        .collect();
    if lines.is_empty() {
        return (0, 0.0);
    }
    let marked = lines.iter().filter(|l| l.split('\n').any(|x| SDH_CUE.is_match(x))).count();
    (lines.len(), marked as f64 / lines.len() as f64)
}

fn format_for(ext: &str) -> Option<&'static str> {
    Some(match ext {
        "mkv" | "mk3d" => "matroska",
        "webm" => "webm",
        "mp4" | "m4v" => "mp4",
        "mov" => "mov",
        "avi" => "avi",
        "ts" | "m2ts" => "mpegts",
        _ => return None,
    })
}

fn kinds(info: &Value) -> HashMap<String, usize> {
    let mut c = HashMap::new();
    for s in info["streams"].as_array().into_iter().flatten() {
        let t = s["codec_type"].as_str().unwrap_or("?");
        if t != "subtitle" {
            *c.entry(t.to_string()).or_default() += 1;
        }
    }
    c
}

/// Longest video/audio track (subtitles can make the container look longer than the film).
fn av_duration(info: &Value) -> f64 {
    let mut best = 0.0f64;
    for s in info["streams"].as_array().into_iter().flatten() {
        if !matches!(s["codec_type"].as_str(), Some("video" | "audio")) {
            continue;
        }
        let mut d = s["duration"].as_str().and_then(|x| x.parse::<f64>().ok());
        if d.is_none() {
            let tag = s["tags"].as_object().and_then(|t| t.iter().find(|(k, _)| k.eq_ignore_ascii_case("DURATION")).map(|(_, v)| v.clone()));
            if let Some(Value::String(t)) = tag {
                let p: Vec<&str> = t.split(':').collect();
                if p.len() == 3 {
                    d = Some(p[0].parse::<f64>().unwrap_or(0.0) * 3600.0 + p[1].parse::<f64>().unwrap_or(0.0) * 60.0 + p[2].parse::<f64>().unwrap_or(0.0));
                }
            }
        }
        best = best.max(d.unwrap_or(0.0));
    }
    if best > 0.0 { best } else { info["format"]["duration"].as_str().and_then(|x| x.parse().ok()).unwrap_or(0.0) }
}

fn says_length(info: &Value) -> bool {
    info["streams"].as_array().into_iter().flatten().any(|s| matches!(s["codec_type"].as_str(), Some("video" | "audio"))
        && (s["duration"].is_string() || s["tags"].as_object().map(|t| t.keys().any(|k| k.eq_ignore_ascii_case("DURATION"))).unwrap_or(false)))
}

/// When the last picture of the video is shown, read from the end of the file.
fn last_picture(path: &str, length: f64) -> Option<f64> {
    let out = crate::tools::command(crate::tools::ffprobe())
        .args(["-v", "error", "-select_streams", "v:0", "-read_intervals", &format!("{:.0}%", (length - 60.0).max(0.0)),
               "-show_entries", "packet=pts_time", "-of", "csv=p=0", path])
        .output().ok()?;
    String::from_utf8_lossy(&out.stdout).lines().filter_map(|l| l.trim().trim_end_matches(',').parse::<f64>().ok()).max_by(f64::total_cmp)
}

fn tag<'a>(s: &'a Value, key: &str) -> &'a str {
    s["tags"].as_object().and_then(|t| t.iter().find(|(k, _)| k.eq_ignore_ascii_case(key))).and_then(|(_, v)| v.as_str()).unwrap_or("")
}

fn is_set(s: &Value, flag: &str) -> bool {
    s["disposition"][flag] == 1
}

/// A cover picture stored in the file. ffmpeg shows it as one more video track.
fn is_cover(s: &Value) -> bool {
    s["codec_type"] == "video" && is_set(s, "attached_pic")
}

/// A cover picture that a copy made into a real video track (older versions did): it still carries its file name.
fn is_stray_cover(s: &Value) -> bool {
    s["codec_type"] == "video" && !is_set(s, "attached_pic") && s["index"] != 0
        && matches!(s["codec_name"].as_str(), Some("mjpeg" | "png" | "bmp" | "gif" | "webp" | "tiff"))
        && Path::new(tag(s, "filename")).extension().is_some()
}

fn streams(info: &Value) -> impl Iterator<Item = &Value> {
    info["streams"].as_array().into_iter().flatten()
}

fn is_media(s: &Value) -> bool {
    matches!(s["codec_type"].as_str(), Some("video" | "audio" | "subtitle")) && !is_cover(s)
}

/// What has to be the same about a track in the new copy.
fn looks(s: &Value, fmt: &str) -> String {
    let lang = tag(s, "language").to_lowercase();
    let mut t = format!("{} {}", s["codec_type"].as_str().unwrap_or(""), s["codec_name"].as_str().unwrap_or("?"));
    if !matches!(lang.as_str(), "" | "und") {
        t += &format!(" {lang}");
    }
    // (the size of a picture subtitle is only known when its first line happens to be near the start)
    for k in if s["codec_type"] == "subtitle" { vec![] } else { vec!["width", "height", "channels"] } {
        if let Some(n) = s[k].as_i64() {
            t += &format!(" {n}");
        }
    }
    if s["side_data_list"].as_array().into_iter().flatten().any(|x| x["side_data_type"].as_str().unwrap_or("").contains("DOVI")) {
        t += " Dolby Vision";
    }
    if fmt == "matroska" {
        for k in ["default", "forced", "comment", "hearing_impaired", "visual_impaired"] {
            if is_set(s, k) {
                t += &format!(" {k}");
            }
        }
    }
    t
}

/// What a new copy is expected to hold: the tracks that stay, as they should be there.
struct Want {
    tracks: Vec<Value>,
    covers: usize,
    /// the smallest part of the original's size it can have
    least: f64,
}

impl Want {
    /// Everything but the tracks in `out`; `first`: the sound track (among those that stay) that plays first from now on.
    /// Every track says itself whether it's shown or heard without asking: ffmpeg would choose one where none is marked.
    fn new(info: &Value, out: &[i64], first: Option<usize>, least: f64) -> Want {
        let stays = |s: &&Value| !out.contains(&s["index"].as_i64().unwrap_or(-1));
        let mut tracks: Vec<Value> = streams(info).filter(stays).filter(|s| is_media(s) && !is_stray_cover(s)).cloned().collect();
        let mut sound = 0;
        for t in tracks.iter_mut() {
            if t["codec_type"] == "audio" {
                if let Some(f) = first {
                    t["disposition"]["default"] = Value::from((sound == f) as i64);
                }
                sound += 1;
            }
        }
        Want { tracks, covers: streams(info).filter(|s| is_cover(s) || is_stray_cover(s)).count(), least }
    }

    /// The part of the file's description that is about the tracks that stay (for its length).
    fn info(&self, info: &Value) -> Value {
        serde_json::json!({"streams": self.tracks, "format": info["format"], "chapters": info["chapters"]})
    }
}

/// What's wrong with the new copy (empty = it can replace the original).
fn compare(old: &Value, new: &Value, old_size: u64, new_size: u64, fmt: &str, want: &Want) -> Vec<String> {
    let mut problems = vec![];
    let a: Vec<String> = want.tracks.iter().map(|s| looks(s, fmt)).collect();
    let b: Vec<String> = streams(new).filter(|s| is_media(s)).map(|s| looks(s, fmt)).collect();
    if !want.tracks.iter().any(|s| s["codec_type"] != "subtitle") || a != b {
        problems.push(format!("the tracks differ ({} → {})", a.join(", "), b.join(", ")));
    }
    let covers = streams(new).filter(|s| is_cover(s)).count();
    if covers < want.covers {
        problems.push(format!("the cover picture is missing ({} → {covers})", want.covers));
    }
    let without_covers = |v: &Value| serde_json::json!({"streams": streams(v).filter(|s| is_media(s)).collect::<Vec<_>>(), "format": v["format"]});
    let (d0, d1) = (av_duration(&want.info(old)), av_duration(&without_covers(new)));
    if d0 > 0.0 && (d1 <= 0.0 || (d1 - d0).abs() > 2.0f64.max(d0 * 0.002)) {
        problems.push(format!("length differs ({d0:.0}s → {d1:.0}s)"));
    }
    let chapters = |v: &Value| v["chapters"].as_array().map(|c| c.len()).unwrap_or(0);
    if chapters(new) < chapters(old) {
        problems.push(format!("chapters are missing ({} → {})", chapters(old), chapters(new)));
    }
    let files = |v: &Value| kinds(v).get("attachment").copied().unwrap_or(0);
    if fmt == "matroska" && files(new) < files(old) {
        problems.push(format!("attached files are missing ({} → {})", files(old), files(new)));
    }
    // subtitles take little room: a copy that lost much more than that lost something else
    if (new_size as f64) < old_size as f64 * want.least {
        problems.push(format!("it's far smaller ({:.2} GB → {:.2} GB)", old_size as f64 / 1e9, new_size as f64 / 1e9));
    }
    problems
}

/// Messages of ffmpeg that mean the original couldn't be read in full (it carries on and leaves a hole).
/// What to tell about a video that can't be read all the way: where it is damaged, and what helps.
fn damaged(err: &str, size: u64, seconds: f64) -> String {
    static POS: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| regex::Regex::new(r"(?i)\bpos(?:ition)? (\d+)").unwrap());
    let at = POS.captures(err).and_then(|c| c[1].parse::<f64>().ok()).filter(|p| size > 0 && *p < size as f64).map(|p| p / size as f64 * seconds / 60.0).filter(|m| *m > 0.0);
    let place = at.map(|m| format!(", around minute {}", m.ceil() as i64)).unwrap_or_default();
    format!("The video file itself is damaged{place} — original left unchanged, because a new copy would miss a piece. Downloading the video again fixes that")
}

fn read_errors(err: &str) -> Option<&str> {
    err.lines().find(|l| {
        let l = l.to_lowercase();
        ["i/o error", "input/output error", "ended prematurely", "invalid data found", "error during demuxing", "no space left",
         "invalid as first byte", "exceeds containing", "exceeds max length", "read error", "corrupt", "partial file"].iter().any(|x| l.contains(x))
    })
}

struct Track {
    s: SubStream,
    tmp: std::path::PathBuf,
    cues: usize,
    sdh_score: f64,
}

pub fn run(job: &Job, it: &Item, video: &str, language: &str) -> (bool, String) {
    job.set(Some("Checking"), Some(2.0), Some("Reading the file's tracks…".into()));
    let stamp = file_key(Path::new(video)); // before its tracks are read: a file replaced meanwhile isn't touched
    let info = match ffprobe(video) {
        Ok(i) => i,
        Err(e) => return (false, format!("Couldn't read the video file ({e})")),
    };
    let subs = subtitle_streams(&info);
    if subs.is_empty() {
        LIBRARY.rescan(&it.id, true);
        return (true, "No built-in subtitles — nothing to remove".into());
    }
    let vp = Path::new(video);
    let ext = vp.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    let Some(fmt) = format_for(&ext) else { return (false, format!("Can't rewrite .{ext} files")) };
    let folder = vp.parent().unwrap_or(Path::new("."));
    let size = std::fs::metadata(video).map(|m| m.len()).unwrap_or(0);
    if let Err(why) = can_rewrite(vp, size) {
        return (false, why);
    }
    let list: Vec<String> = subs.iter().map(|s| format!("{}{} ({})", s.lang, if s.forced { " forced" } else { "" }, s.codec)).collect();
    job.say(format!("Found {} built-in subtitle track{}: {}", subs.len(), if subs.len() == 1 { "" } else { "s" }, list.join(", ")));

    // 1. keep up to two files from the built-in tracks in your language (regular + SDH)
    let mut saved: Vec<String> = vec![];
    let have: Vec<String> = subtitle_files(video, language, None).iter().filter_map(|p| p.file_name().map(|f| f.to_string_lossy().to_string())).collect();
    let have_regular = have.iter().any(|n| !SDH_NAME.is_match(&n.to_lowercase()));
    let have_sdh = have.iter().any(|n| SDH_NAME.is_match(&n.to_lowercase()));
    let mine = |s: &SubStream| s.lang != "und" && lang_matches(&s.lang, language);
    let minutes = av_duration(&info) / 60.0;
    // some releases mark their one full subtitle "forced": with nothing else in your language, it's looked at like the rest
    let only_forced = subs.iter().any(|s| mine(s) && !crate::probe::named_a_part(&s.title)) && !subs.iter().any(|s| mine(s) && !s.forced && !s.commentary);
    if config::flag("extract_builtin") {
        let tagged = subs.iter().any(|s| s.kind == "text" && mine(s));
        let mut usable: Vec<Track> = vec![];
        for s in subs.iter().filter(|s| s.kind == "text" && (!s.forced || only_forced && !crate::probe::named_a_part(&s.title)) && !s.commentary && (mine(s) || (s.lang == "und" && !tagged))) {
            let is_ass = s.codec == "ass" || s.codec == "ssa";
            let tmp = job.tmp(folder, &format!("{}.{}", s.index, if is_ass { "ass" } else { "srt" }));
            let ok = tools::status(tools::command(tools::ffmpeg())
                .args(["-nostdin", "-v", "error", "-y", "-i", video, "-map", &format!("0:{}", s.index), "-c:s", if is_ass { "ass" } else { "srt" }])
                .arg(&tmp))
                .map(|st| st.success())
                .unwrap_or(false);
            if ok && std::fs::metadata(&tmp).map(|m| m.len() > 0).unwrap_or(false) {
                let (cues, sdh_score) = sdh_profile(&tmp);
                // one without a language is only taken for yours when its words are
                if s.lang == "und" && !in_language(&std::fs::read(&tmp).map(|b| crate::providers::to_utf8(&b)).unwrap_or_default(), language) {
                    job.say(format!("Track {} has no language on it, and its words aren't in yours", s.index));
                    cleanup(&tmp);
                    continue;
                }
                usable.push(Track { s: s.clone(), tmp, cues, sdh_score });
            } else {
                cleanup(&tmp);
                if job.cancelled() {
                    return (false, "Cancelled".into());
                }
                if !ok {
                    return (false, format!("Couldn't read the built-in {} subtitle (track {}), so it can't be saved — the video was left unchanged", s.lang, s.index));
                }
                job.say(format!("Built-in track {} has no lines in it", s.index));
            }
        }
        // an unlabeled track with far fewer lines than the longest one is a forced-only track
        let most = usable.iter().map(|t| t.cues).max().unwrap_or(0);
        usable.retain(|t| {
            let forced = (t.s.forced && pictures::is_thin(t.cues, minutes)) || !t.s.sdh && most >= 50 && (t.cues as f64) < most as f64 * 0.3;
            if forced {
                job.say(format!("Track {} has only {} lines vs {most} — treating it as forced-only", t.s.index, t.cues));
                cleanup(&t.tmp);
            }
            !forced
        });
        usable.retain(|t| {
            if t.cues == 0 {
                cleanup(&t.tmp);
            }
            t.cues > 0
        });
        let any_usable = !usable.is_empty();
        let (mut sdh, mut regular): (Vec<Track>, Vec<Track>) = usable.into_iter().partition(|t| t.s.sdh);
        if sdh.is_empty() && regular.len() >= 2 {
            // nothing labeled SDH: look at the content
            regular.sort_by(|a, b| a.sdh_score.total_cmp(&b.sdh_score));
            let (low, high) = (regular[0].sdh_score, regular[regular.len() - 1].sdh_score);
            if high >= 0.08 && high - low >= 0.05 {
                let h = regular.pop().unwrap();
                job.say(format!("Track {} has sound cues/speaker labels on {:.0}% of lines (vs {:.0}%) — treating it as SDH", h.s.index, high * 100.0, low * 100.0));
                sdh.push(h);
            } else {
                job.say("The tracks in your language look the same (no sound cues to tell an SDH one apart) — keeping one");
            }
        }
        // the fullest one; between two as good as equally long, the one with the fewest sound cues
        let longest = regular.iter().map(|t| t.cues).max().unwrap_or(0) as f64;
        regular.sort_by(|a, b| ((a.cues as f64) < longest * 0.95).cmp(&((b.cues as f64) < longest * 0.95)).then(a.sdh_score.total_cmp(&b.sdh_score)));
        let mut picks: Vec<(&Track, &str)> = vec![];
        if let Some(r) = regular.first() {
            if have_regular { job.say("Already has a regular subtitle file — not saving the built-in one"); } else { picks.push((r, "")); }
        }
        if let Some(s) = sdh.first() {
            if have_sdh { job.say("Already has an SDH subtitle file — not saving the built-in one"); } else { picks.push((s, ".sdh")); }
        }
        let mut used = std::collections::HashSet::new();
        for (t, tag) in picks {
            let e = t.tmp.extension().map(|e| e.to_string_lossy().to_string()).unwrap_or_else(|| "srt".into());
            let name = vp.with_extension(format!("{language}{tag}.{e}"));
            match swap(&t.tmp, &name) {
                Ok(()) => {
                    used.insert(t.tmp.clone());
                    let n = name.file_name().map(|f| f.to_string_lossy().to_string()).unwrap_or_default();
                    job.say(format!("Saved the built-in {}{} track as {n}", t.s.lang, if tag.is_empty() { "" } else { " SDH" }));
                    crate::history::HISTORY.made(&name, "builtin");
                    let plain = if crate::jobs::tosrt::wanted(&name) {
                        let before = std::fs::read(&name).unwrap_or_default();
                        crate::jobs::tosrt::convert_file(job, it, video, &name, &before)
                    } else { Ok(n.clone()) };
                    saved.push(plain.unwrap_or_else(|e| { job.say(format!("{n} stays as it is: {e}")); n }));
                }
                Err(e) => {
                    for t in regular.iter().chain(sdh.iter()) {
                        cleanup(&t.tmp);
                    }
                    return (false, format!("Couldn't save {} ({e}) — the video was left unchanged", name.display()));
                }
            }
        }
        for t in regular.iter().chain(sdh.iter()).filter(|t| !used.contains(&t.tmp)) {
            cleanup(&t.tmp);
        }
        if !any_usable && have.is_empty() && !subs.iter().any(|s| mine(s)) {
            job.say("None of the built-in tracks is in your language, so there is nothing to save — they are only taken out");
        }
        // a kind of subtitle that can't be saved, and nothing else in your language: keep the video as it is
        if let Some(s) = subs.iter().find(|s| s.kind == "other" && !s.forced && mine(s)) {
            if saved.is_empty() && have.is_empty() {
                job.warn(true);
                return (true, format!("Left unchanged — its {} subtitle is of a kind that can't be saved ({}), so it stays inside the video", s.lang, s.codec));
            }
        }
    }
    // 1b. files that were already next to the video: sync them against a built-in track while it still exists
    for (i, n) in have.iter().enumerate().filter(|_| sync::has_reference(video, language)) {
        let (_, info_s) = crate::jobs::sync_file(job, it, video, &folder.join(n), 3.0 + i as f64, 4.0 + i as f64, false);
        job.say(format!("{n}: {info_s}"));
        // the built-in one is the only right one then, and it can't be brought back once it's out
        if job.noted("_verdict") == "wrong" && !saved.iter().any(|s| !SDH_NAME.is_match(&s.to_lowercase())) && !job.cancelled() {
            job.warn(true);
            return (true, format!("Left unchanged — {n} doesn't belong to this video, so the right subtitle stays inside. Delete that file, then export again"));
        }
    }
    if job.cancelled() {
        return (false, "Cancelled".into());
    }
    // 1c. a picture track in your language (Blu-ray / DVD) only goes when its words are safely next to the video
    let picture = pictures::pick_track(&subs, language).or_else(|| {
        let s = subs.iter().find(|s| only_forced && s.kind == "image" && mine(s) && !crate::probe::named_a_part(&s.title))?;
        let lines = sync::track_spans(video, s.index).map(|l| l.len()).unwrap_or(0);
        (!pictures::is_thin(lines, minutes)).then(|| s.clone())
    });
    if let Some(p) = picture {
        if let Err(why) = stand_in(job, it, video, language, &p, &mut saved) {
            if job.cancelled() {
                return (false, "Cancelled".into());
            }
            job.warn(true);
            let kept = if saved.is_empty() { String::new() } else { format!(" (saved: {})", saved.join(", ")) };
            return (true, format!("Left unchanged — its {} subtitle is a picture subtitle, and no text subtitle is certain to say the same ({why}). \
                                   It stays inside the video so it still plays{kept}", p.lang));
        }
    }
    if job.cancelled() {
        return (false, "Cancelled".into());
    }
    job.set(Some("Rewriting"), Some(8.0), None);

    // 2. a copy without subtitle tracks (no re-encoding)
    job.say("Writing a new copy without subtitle tracks (video and audio untouched)…");
    let out: Vec<i64> = subs.iter().map(|s| s.index).collect();
    let want = Want::new(&info, &out, None, 0.5);
    if let Err(why) = rewrite(job, it, video, &info, fmt, &stamp, &out, &want) {
        return (false, why);
    }
    let n = subs.len();
    let mut msg = if saved.is_empty() {
        let langs: std::collections::BTreeSet<&str> = subs.iter().map(|s| s.lang.as_str()).collect();
        let langs = langs.into_iter().collect::<Vec<_>>().join(", ");
        let why = if !have.is_empty() { format!("{} was already next to it", have.join(", ")) }
                  else if subs.iter().any(|s| mine(s)) { "nothing in your language was saved: only forced or commentary tracks, or saving is off in Settings".into() }
                  else { format!("nothing was saved: only {langs}, none in your language") };
        format!("Took {n} built-in subtitle{} out of the video — {why}", if n == 1 { "" } else { "s" })
    } else {
        format!("Exported {} · {n} built-in track{} taken out of the video", saved.join(", "), if n == 1 { "" } else { "s" })
    };
    msg = msg.trim().to_string();
    (true, msg)
}

/// Another program has the video open. Only Windows keeps a file from being replaced then.
fn in_use(vp: &Path) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // 32: a sharing violation
        matches!(std::fs::OpenOptions::new().read(true).share_mode(0).open(vp), Err(e) if e.raw_os_error() == Some(32))
    }
    #[cfg(not(windows))]
    {
        let _ = vp;
        false
    }
}

fn can_rewrite(vp: &Path, size: u64) -> Result<(), String> {
    if cfg!(windows) && std::fs::metadata(vp).map(|m| m.permissions().readonly()).unwrap_or(false) {
        return Err("The video is marked read-only — untick \"Read-only\" in its Properties first. Left unchanged".into());
    }
    let free = fs2::available_space(vp.parent().unwrap_or(Path::new("."))).unwrap_or(u64::MAX);
    if (free as f64) < size as f64 * 1.03 + 200.0 * 1048576.0 {
        return Err(format!("Not enough free space on that drive to rewrite the file (needs {:.1} GB free, has {:.1} GB) — left unchanged", size as f64 / 1e9, free as f64 / 1e9));
    }
    Ok(())
}

/// A cover picture taken out of the video for a moment, to be put back into the copy as what it is.
fn save_cover(job: &Job, video: &str, folder: &Path, s: &Value) -> Option<std::path::PathBuf> {
    let tmp = job.tmp(folder, &format!("cover{}.bin", s["index"]));
    let ok = tools::status(tools::command(tools::ffmpeg())
        .args(["-nostdin", "-v", "error", "-y", "-i", video, "-map", &format!("0:{}", s["index"]), "-c", "copy", "-frames:v", "1", "-f", "image2", "-update", "1"])
        .arg(&tmp)).map(|st| st.success()).unwrap_or(false);
    (ok && std::fs::metadata(&tmp).map(|m| m.len() > 0).unwrap_or(false)).then_some(tmp)
}

/// ffmpeg's checksums of whole tracks, one per track in the order they were asked for. Up to version 8 it writes
/// "0,v,MD5=42e8…", newer ones "0,  2654693, bd15…" (number, size, checksum) after some lines with "#".
fn checksums(text: &str) -> Vec<String> {
    text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#'))
        .filter_map(|l| l.rsplit([',', '=']).next()).map(|m| m.trim().to_lowercase())
        .filter(|m| m.len() == 32 && m.chars().all(|c| c.is_ascii_hexdigit())).collect()
}

/// No progress at all for this long: the drive is gone, not slow.
const NO_ANSWER: std::time::Duration = std::time::Duration::from_secs(15 * 60);

const NO_DRIVE: &str = "The drive stopped answering — original left unchanged. Check the drive, then try again";

/// How long going over a file may take on the slowest drive (half a MB a second).
fn at_worst(size: u64) -> std::time::Duration {
    std::time::Duration::from_secs(size / 500_000)
}

/// Write a copy of the video without the tracks in `out` (nothing is re-encoded), check it, and only then let it take
/// the original's place. Err: why not; the original is as it was.
#[allow(clippy::too_many_arguments)]
fn rewrite(job: &Job, it: &Item, video: &str, info: &Value, fmt: &str, stamp: &String, out: &[i64], want: &Want) -> Result<(), String> {
    let mut covers = vec![];
    let r = rewrite_inner(job, it, video, info, fmt, stamp, out, want, &mut covers);
    covers.iter().for_each(|c| cleanup(c));
    r
}

#[allow(clippy::too_many_arguments)]
fn rewrite_inner(job: &Job, it: &Item, video: &str, info: &Value, fmt: &str, stamp: &String, out: &[i64], want: &Want, covers: &mut Vec<std::path::PathBuf>) -> Result<(), String> {
    let vp = Path::new(video);
    let folder = vp.parent().unwrap_or(Path::new("."));
    let ext = vp.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    let size = std::fs::metadata(video).map(|m| m.len()).unwrap_or(0);
    // a virus scanner or Jellyfin's scan has a file for a moment; someone watching it, for longer
    let t = Instant::now();
    while in_use(vp) {
        if t.elapsed().as_secs() > 90 || job.cancelled() {
            return Err(if job.cancelled() { "Cancelled".into() } else { "The video is in use (playing in Jellyfin?) — left unchanged. Try again when it's done".into() });
        }
        if t.elapsed().as_millis() < 600 {
            job.say("Something else has the video open: waiting a moment…");
        }
        std::thread::sleep(std::time::Duration::from_millis(500));
    }
    let tmp = job.tmp(folder, &format!("video.{ext}"));
    let duration = av_duration(&want.info(info));
    let t0 = Instant::now();
    // tracks to leave out: those asked for, and in .mkv the cover pictures, which go back in as attached files
    let mut leave_out: Vec<String> = vec![];
    let mut attach: Vec<String> = vec![];
    for i in out {
        leave_out.extend(["-map".to_string(), format!("-0:{i}")]);
    }
    if fmt == "matroska" {
        let mut n = kinds(info).get("attachment").copied().unwrap_or(0);
        for s in streams(info).filter(|s| (is_cover(s) || is_stray_cover(s)) && !out.contains(&s["index"].as_i64().unwrap_or(-1))) {
            let Some(file) = save_cover(job, video, folder, s) else { return Err("The cover picture inside the video couldn't be read — original left unchanged".into()) };
            let name = Some(tag(s, "filename")).filter(|n| !n.is_empty()).unwrap_or(if s["codec_name"] == "png" { "cover.png" } else { "cover.jpg" });
            let kind = Some(tag(s, "mimetype")).filter(|m| !m.is_empty()).unwrap_or(if s["codec_name"] == "png" { "image/png" } else { "image/jpeg" });
            leave_out.extend(["-map".to_string(), format!("-0:{}", s["index"])]);
            attach.extend(["-attach".to_string(), file.to_string_lossy().to_string(), format!("-metadata:s:t:{n}"), format!("mimetype={kind}"),
                           format!("-metadata:s:t:{n}"), format!("filename={name}")]);
            covers.push(file);
            n += 1;
        }
    }
    let mut flags: Vec<String> = vec![];
    let mut nth: HashMap<char, usize> = HashMap::new();
    for t in &want.tracks {
        let k = t["codec_type"].as_str().and_then(|x| x.chars().next()).unwrap_or('v');
        let i = nth.entry(k).or_default();
        flags.extend([format!("-disposition:{k}:{i}"), if is_set(t, "default") { "+default".into() } else { "-default".into() }]);
        *i += 1;
    }
    // the sound and picture data that goes into the copy, as checksums: read back from the finished file they have to be the same
    let sums = matches!(fmt, "matroska" | "mp4" | "mov").then(|| job.tmp(folder, "sums.txt"));
    let summed = |s: &&Value| matches!(s["codec_type"].as_str(), Some("video" | "audio"));
    let mp4 = matches!(fmt, "mp4" | "mov");
    let mut cmd = tools::command(tools::ffmpeg());
    cmd.args(["-nostdin", "-v", "error", "-y", "-ignore_unknown", "-i", video, "-map", "0"]).args(&leave_out);
    if mp4 {
        // chapter and timecode helper tracks can't be copied, ffmpeg makes them anew; -strict: Dolby Vision, TrueHD;
        // faststart: the index stays at the front, so playback over the network starts right away
        cmd.args(["-map", "-0:d", "-strict", "-2", "-movflags", "+faststart"]);
    }
    cmd.args(["-c", "copy"]).args(&flags).args(&attach).args(["-map_metadata", "0", "-map_chapters", "0", "-f", fmt, "-progress", "pipe:1", "-nostats"]).arg(&tmp);
    if let Some(f) = &sums {
        want.tracks.iter().filter(summed).for_each(|s| { cmd.args(["-map", &format!("0:{}", s["index"])]); });
        cmd.args(["-c", "copy", "-f", "streamhash", "-hash", "md5"]).arg(f);
    }
    let child = cmd
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn();
    let mut child = match child {
        Ok(c) => c,
        Err(e) => return Err(format!("Rewrite failed ({e}) — original left unchanged")),
    };
    let pid = child.id();
    tools::track(pid);
    // read its messages on the side: a full pipe would stall it
    let errors = child.stderr.take().map(|mut e| std::thread::spawn(move || {
        let mut s = vec![];
        let _ = std::io::Read::read_to_end(&mut e, &mut s);
        String::from_utf8_lossy(&s).into_owned()
    }));
    // (an .mp4 is gone over once more at the end, without a word about how far it is)
    let watch = tools::watch(pid, if mp4 { NO_ANSWER + at_worst(size) } else { NO_ANSWER });
    let mut at = String::new();
    if let Some(out) = child.stdout.take() {
        for line in BufReader::new(out).lines().map_while(|l| l.ok()) {
            if line.starts_with("total_size=") && line != at {
                at = line.clone();
                watch.moved();
            }
            if let Some(v) = line.strip_prefix("out_time_us=").or_else(|| line.strip_prefix("out_time_ms=")) {
                if let (Ok(us), true) = (v.trim().parse::<f64>(), duration > 0.0) {
                    job.set(Some("Rewriting"), Some(8.0 + 82.0 * (us / 1e6 / duration).min(1.0)), None);
                }
            }
        }
    }
    let ok = child.wait().map(|s| s.success()).unwrap_or(false);
    tools::untrack(pid);
    let errors = errors.and_then(|t| t.join().ok()).unwrap_or_default();
    if job.cancelled() {
        cleanup(&tmp);
        return Err("Cancelled".into());
    }
    if watch.stopped_it() {
        cleanup(&tmp);
        return Err(NO_DRIVE.into());
    }
    drop(watch);
    if let (true, Some(e)) = (ok, read_errors(&errors)) {
        cleanup(&tmp);
        job.say(format!("ffmpeg says: {}", e.trim().chars().take(200).collect::<String>()));
        return Err(damaged(&errors, size, duration));
    }
    if !ok || !tmp.exists() {
        cleanup(&tmp);
        let err = errors.trim().lines().last().unwrap_or("unknown error").chars().take(160).collect::<String>();
        return Err(format!("Rewrite failed: {err} — original left unchanged"));
    }

    // 3. check the new copy before touching the original
    job.set(Some("Checking"), Some(92.0), Some("Checking the new copy…".into()));
    let new = match ffprobe(&tmp.to_string_lossy()) {
        Ok(n) => n,
        Err(e) => {
            cleanup(&tmp);
            return Err(format!("New copy couldn't be read ({e}) — original left unchanged"));
        }
    };
    let mut problems = compare(info, &new, size, std::fs::metadata(&tmp).map(|m| m.len()).unwrap_or(0), fmt, want);
    // files that don't say how long each track is only give the length of the whole, and a last subtitle can stretch that:
    // then the last pictures themselves are compared
    if problems.iter().any(|p| p.starts_with("length differs")) && !(says_length(&want.info(info)) && says_length(&new)) {
        if let (Some(a), Some(b)) = (last_picture(video, duration), last_picture(&tmp.to_string_lossy(), av_duration(&new))) {
            if (a - b).abs() <= 0.5 {
                problems.retain(|p| !p.starts_with("length differs"));
            }
        }
    }
    if let (Some(f), true) = (&sums, problems.is_empty()) {
        job.set(None, Some(94.0), Some("Reading the new copy back: picture and sound have to be exactly the same…".into()));
        let before = checksums(&std::fs::read_to_string(f).unwrap_or_default());
        let mut cmd = tools::command(tools::ffmpeg());
        cmd.args(["-nostdin", "-v", "error", "-i"]).arg(&tmp);
        streams(&new).filter(|s| is_media(s)).filter(summed).for_each(|s| { cmd.args(["-map", &format!("0:{}", s["index"])]); });
        let Ok(read) = tools::output_within(cmd.args(["-c", "copy", "-f", "streamhash", "-hash", "md5", "-"]), NO_ANSWER + at_worst(size)) else {
            cleanup(f);
            cleanup(&tmp);
            return Err(NO_DRIVE.into());
        };
        let after = checksums(&String::from_utf8_lossy(&read.stdout));
        let tracks = want.tracks.iter().filter(summed).count();
        if before.len() != tracks {
            // no answer that can be read isn't a difference: the other checks have to do then
            tracing::warn!("ffmpeg gave no checksums for {video} ({} of {tracks})", before.len());
            job.say("This ffmpeg can't compare the copy piece by piece, so only its tracks, length and size were checked");
        } else if !job.cancelled() && before != after {
            problems.push("picture or sound isn't exactly the same".into());
        }
    }
    if let Some(f) = &sums {
        cleanup(f);
    }
    if !problems.is_empty() {
        cleanup(&tmp);
        return Err(format!("New copy didn't check out: {} — original left unchanged", problems.join("; ")));
    }
    // it has to be on the disk for real before the original goes, or a power cut could take both
    if let Err(e) = std::fs::OpenOptions::new().write(true).open(&tmp).and_then(|f| f.sync_all()) {
        cleanup(&tmp);
        return Err(format!("The new copy couldn't be written out completely ({e}) — original left unchanged"));
    }
    if file_key(vp) != *stamp {
        cleanup(&tmp);
        return Err("The video was changed or replaced meanwhile — left as it is now".into());
    }
    if job.cancelled() {
        cleanup(&tmp);
        return Err("Cancelled".into());
    }
    let seen = crate::autofind::key(video);
    // 4. swap it in. Jellyfin's own scan can hold a file for a while: a finished copy is worth waiting for
    if let Err(e) = crate::jobs::swap_within(&tmp, vp, 90, Some(stamp)) {
        return Err(format!("Couldn't swap in the new copy: {e} — original left unchanged"));
    }
    crate::autofind::same_video(video, seen);
    let new_size = std::fs::metadata(video).map(|m| m.len()).unwrap_or(0);
    job.say(format!("Replaced the original ({:.2} GB → {:.2} GB) in {}s", size as f64 / 1e9, new_size as f64 / 1e9, t0.elapsed().as_secs()));
    LIBRARY.rescan(&it.id, true);
    crate::jobs::refresh_jellyfin(it); // or it goes on offering tracks that are gone
    Ok(())
}

/// A track's language as the languages box names it; "und" for one without.
fn key_of(tag: &str) -> String {
    Some(lang_key(tag)).filter(|k| !k.is_empty()).unwrap_or_else(|| "und".into())
}

fn name_of(tag: &str) -> String {
    match key_of(tag).as_str() {
        "und" => "unlabelled".into(),
        k => lang_name(k),
    }
}

/// What the languages box asks for: languages (short names, "es") to take out, and which one should play first.
#[derive(Default, Debug)]
pub struct Languages {
    pub audio: Vec<String>,
    pub subtitles: Vec<String>,
    pub first: String,
}

impl Languages {
    pub fn from(v: &Value) -> Languages {
        let list = |k: &str| v[k].as_array().into_iter().flatten().filter_map(|x| x.as_str().map(key_of)).collect();
        Languages { audio: list("audio"), subtitles: list("subtitles"), first: lang_key(v["first"].as_str().unwrap_or("")) }
    }
}

/// What to do to one file.
#[derive(Default, Debug, PartialEq)]
struct Plan {
    /// tracks to leave out, by their number in the file
    out: Vec<i64>,
    gone: Vec<String>,
    /// the sound track (among those that stay) that should play first, if that has to change
    first: Option<usize>,
    /// every sound track would have gone, so all of them stay
    only: bool,
}

fn plan(info: &Value, want: &Languages, mine: &str) -> Plan {
    plan_for(&crate::probe::audio_streams(info), &subtitle_streams(info), want, mine)
}

/// Whether there is anything to do for a video, going by the tracks that are known already. None: they aren't.
pub fn languages_to_do(it: &Item, want: &Languages, mine: &str) -> Option<bool> {
    let (subs, audio) = crate::probe::PROBES.known(it.path.as_deref()?)?;
    let p = plan_for(&audio, &subs, want, mine);
    Some(!p.out.is_empty() || p.first.is_some())
}

fn plan_for(audio: &[crate::probe::AudioStream], subs: &[SubStream], want: &Languages, mine: &str) -> Plan {
    let mut p = Plan::default();
    let goes = |a: &crate::probe::AudioStream| want.audio.contains(&key_of(&a.lang));
    // what stays has to be the real sound: not a commentary, and not something that stops halfway
    let longest = audio.iter().map(|a| a.seconds).fold(0.0, f64::max);
    let real = |a: &&crate::probe::AudioStream| !a.extra && (a.seconds <= 0.0 || a.seconds >= longest * 0.7);
    p.only = audio.iter().any(goes) && audio.iter().filter(real).all(goes);
    let (out, stay): (Vec<_>, Vec<_>) = audio.iter().partition(|a| !p.only && goes(a));
    for a in &out {
        p.out.push(a.index);
        p.gone.push(format!("{} sound", name_of(&a.lang)));
    }
    for s in subs.iter().filter(|s| want.subtitles.contains(&key_of(&s.lang))) {
        p.out.push(s.index);
        p.gone.push(format!("{} subtitles", name_of(&s.lang)));
    }
    p.gone.sort();
    p.gone.dedup();
    // the one that plays first: as asked, or when the one that did is gone: yours, else the first that is left
    let of = |k: &str| stay.iter().position(|a| !a.extra && lang_key(&a.lang) == k);
    let now = stay.iter().position(|a| a.default);
    let then = if !want.first.is_empty() { of(&want.first).or(now) } else { now };
    let then = then.or_else(|| of(mine)).or_else(|| stay.iter().position(|a| !a.extra));
    let changed = out.iter().any(|a| a.default) || !want.first.is_empty();
    p.first = then.filter(|t| changed && (Some(*t) != now || stay.iter().filter(|a| a.default).count() > 1));
    p
}

/// Which text subtitles that go might be the only ones in the user's language, best guess first: tagged ones before
/// those without a language. Empty when one in that language stays inside.
fn last_ones<'a>(subs: &'a [SubStream], out: &[i64], language: &str) -> Vec<&'a SubStream> {
    let mine = |s: &SubStream| s.lang != "und" && lang_matches(&s.lang, language);
    let whole = |s: &&SubStream| s.kind == "text" && !s.commentary && !s.forced;
    if subs.iter().filter(whole).any(|s| mine(s) && !out.contains(&s.index)) {
        return vec![];
    }
    let mut v: Vec<&SubStream> = subs.iter().filter(whole).filter(|s| out.contains(&s.index) && (mine(s) || s.lang == "und")).collect();
    v.sort_by_key(|s| (!mine(s), s.sdh));
    v
}

/// Is a subtitle without a language in the user's? Only English can be told from its words.
fn in_language(text: &str, language: &str) -> bool {
    if lang_key(language) == "en" { crate::providers::names::looks_english(text) } else { !crate::providers::names::surely_english(text) }
}

/// A whole text subtitle in the user's language that is inside the video.
pub struct Inside {
    pub text: String,
    /// it has sound notes ("[door creaks]")
    pub notes: bool,
    pub lines: usize,
    pub track: i64,
}

/// Does it go on to (nearly) the end of the video, and has it enough lines to be all of the dialogue?
fn is_whole(lines: usize, last_ms: i64, seconds: f64) -> bool {
    !pictures::is_thin(lines, seconds / 60.0) && (seconds <= 0.0 || last_ms as f64 / 1000.0 > seconds * 0.6)
}

/// The best text subtitle inside the video, if there is a whole one in the user's language: nothing that can be
/// downloaded fits it better.
pub fn inside(job: &Job, video: &str, language: &str, notes_too: bool) -> Option<Inside> {
    let info = ffprobe(video).ok()?;
    let seconds = av_duration(&info);
    let subs = subtitle_streams(&info);
    let mine = |s: &SubStream| s.lang != "und" && lang_matches(&s.lang, language);
    let could = |s: &&SubStream| s.kind == "text" && !s.commentary && !crate::probe::named_a_part(&s.title);
    let tagged = subs.iter().filter(could).any(mine);
    let mut found: Vec<Inside> = vec![];
    let work = crate::paths::file("work").join(&job.id);
    std::fs::create_dir_all(&work).ok()?;
    for s in subs.iter().filter(could).filter(|s| mine(s) || (s.lang == "und" && !tagged)).take(6) {
        let ext = if s.codec == "ass" || s.codec == "ssa" { "ass" } else { "srt" };
        let tmp = work.join(format!("inside-{}.{ext}", s.index));
        let ok = tools::status(tools::command(tools::ffmpeg())
            .args(["-nostdin", "-v", "error", "-y", "-i", video, "-map", &format!("0:{}", s.index), "-c:s", ext]).arg(&tmp))
            .map(|st| st.success()).unwrap_or(false);
        if job.cancelled() {
            return None;
        }
        let text = std::fs::read(&tmp).map(|b| crate::providers::to_utf8(&b)).unwrap_or_default();
        let (lines, notes) = sdh_profile(&tmp);
        let last = crate::subs::read_file(&tmp).map(|f| f.spans().iter().map(|x| x.1).max().unwrap_or(0)).unwrap_or(0);
        if ok && is_whole(lines, last, seconds) && (s.lang != "und" || in_language(&text, language)) {
            found.push(Inside { text, notes: s.sdh || notes >= 0.08, lines, track: s.index });
        }
    }
    let _ = std::fs::remove_dir_all(&work);
    let longest = found.iter().map(|f| f.lines).max()? as f64;
    found.retain(|f| f.lines as f64 >= longest * 0.6 && (notes_too || !f.notes));
    found.into_iter().min_by_key(|f| (f.notes, std::cmp::Reverse(f.lines)))
}

/// Before subtitles are taken out with their language: if that would leave the video without any in the user's
/// language, the best of them is saved next to it. Ok(Some(name)): saved. Err: it couldn't be, so nothing may go.
fn keep_last_one(job: &Job, it: &Item, video: &str, language: &str, subs: &[SubStream], out: &[i64], minutes: f64) -> Result<Option<String>, String> {
    if !config::flag("extract_builtin") || !subtitle_files(video, language, None).is_empty() {
        return Ok(None);
    }
    let vp = Path::new(video);
    let folder = vp.parent().unwrap_or(Path::new("."));
    for s in last_ones(subs, out, language).into_iter().take(12) {
        let is_ass = s.codec == "ass" || s.codec == "ssa";
        let ext = if is_ass { "ass" } else { "srt" };
        let tmp = job.tmp(folder, &format!("{}.{ext}", s.index));
        let ok = tools::status(tools::command(tools::ffmpeg())
            .args(["-nostdin", "-v", "error", "-y", "-i", video, "-map", &format!("0:{}", s.index), "-c:s", ext]).arg(&tmp))
            .map(|st| st.success()).unwrap_or(false);
        if job.cancelled() || !ok {
            cleanup(&tmp);
            return Err(if job.cancelled() { "Cancelled".into() } else { format!("A subtitle inside (track {}) couldn't be read, so it can't be saved first — the video was left unchanged", s.index) });
        }
        let (cues, _) = sdh_profile(&tmp);
        let text = std::fs::read(&tmp).map(|b| crate::providers::to_utf8(&b)).unwrap_or_default();
        if pictures::is_thin(cues, minutes) || !in_language(&text, language) {
            job.say(format!("The {} subtitle (track {}, {cues} lines) isn't a whole one in your language, so it isn't saved", name_of(&s.lang), s.index));
            cleanup(&tmp);
            continue;
        }
        let name = vp.with_extension(format!("{language}{}.{ext}", if s.sdh { ".sdh" } else { "" }));
        swap(&tmp, &name).map_err(|e| format!("Couldn't save {} ({e}) — the video was left unchanged", name.display()))?;
        let n = name.file_name().map(|f| f.to_string_lossy().to_string()).unwrap_or_default();
        crate::history::HISTORY.made(&name, "builtin");
        let n = if crate::jobs::tosrt::wanted(&name) {
            let before = std::fs::read(&name).unwrap_or_default();
            crate::jobs::tosrt::convert_file(job, it, video, &name, &before).unwrap_or(n)
        } else { n };
        job.say(format!("The {} subtitle is the only one you have, so it was saved first: {n}", name_of(&s.lang)));
        return Ok(Some(n));
    }
    Ok(None)
}

/// "Languages": take some languages out of a video, sound and subtitles, and choose which sound plays first.
pub fn languages(job: &Job, it: &Item, video: &str, language: &str, want: &Languages) -> (bool, String) {
    job.set(Some("Checking"), Some(2.0), Some("Reading the file's tracks…".into()));
    let stamp = file_key(Path::new(video)); // before its tracks are read: a file replaced meanwhile isn't touched
    let info = match ffprobe(video) {
        Ok(i) => i,
        Err(e) => return (false, format!("Couldn't read the video file ({e})")),
    };
    let p = plan(&info, want, language);
    if p.only {
        job.say("That is the only sound this video has, so the sound stays");
    }
    if p.out.is_empty() && p.first.is_none() {
        LIBRARY.rescan(&it.id, true);
        return (true, if p.only { "Nothing to remove — it's the only sound this video has".into() }
                      else if want.audio.is_empty() && want.subtitles.is_empty() { format!("Nothing to change — {} plays first already, or isn't in this video", lang_name(&want.first)) }
                      else { "Nothing to remove — this video has none of those languages".into() });
    }
    let vp = Path::new(video);
    let ext = vp.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    let Some(fmt) = format_for(&ext) else { return (false, format!("Can't rewrite .{ext} files")) };
    let size = std::fs::metadata(video).map(|m| m.len()).unwrap_or(0);
    if let Err(why) = can_rewrite(vp, size) {
        return (false, why);
    }
    let saved = match keep_last_one(job, it, video, language, &subtitle_streams(&info), &p.out, av_duration(&info) / 60.0) {
        Ok(n) => n,
        Err(why) => return (false, why),
    };
    let want = Want::new(&info, &p.out, p.first, 0.15);
    job.say(if p.gone.is_empty() { "Writing a new copy with another sound first (nothing else changes)…".to_string() }
            else { format!("Writing a new copy without: {} (picture and the rest untouched)…", p.gone.join(", ")) });
    if let Err(why) = rewrite(job, it, video, &info, fmt, &stamp, &p.out, &want) {
        return (false, why);
    }
    let new_size = std::fs::metadata(video).map(|m| m.len()).unwrap_or(0);
    let left = crate::library::sound_languages(&crate::probe::audio_streams(&want.info(&info)));
    let left = left.iter().map(|l| if l.is_empty() { "unlabelled".to_string() } else { lang_name(l) }).collect::<Vec<_>>().join(", ");
    let took = if p.gone.is_empty() { "the first sound was changed".to_string() } else { format!("took out {}", p.gone.join(", ")) };
    let kept = saved.map(|_| " · its only subtitle in your language was saved next to it first").unwrap_or_default();
    (true, format!("Languages changed: {took}; sound left: {left} ({:.2} GB → {:.2} GB){kept}", size as f64 / 1e9, new_size as f64 / 1e9))
}

/// Make sure a text subtitle that says the same as picture track `p` is next to the video. Ok = the track may go.
fn stand_in(job: &Job, it: &Item, video: &str, language: &str, p: &SubStream, saved: &mut Vec<String>) -> Result<(), String> {
    let pics = sync::track_spans(video, p.index)?;
    // title cards only, and a whole subtitle is next to the video: nothing is lost with it
    let minutes = ffprobe(video).map(|i| av_duration(&i) / 60.0).unwrap_or(0.0);
    if minutes > 0.0 && pictures::is_thin(pics.len(), minutes) {
        let whole = subtitle_files(video, language, None).into_iter().find(|f| !crate::jobs::is_sdh_file(f) && !pictures::is_thin(pictures::spans_of(f).len(), minutes));
        if let Some(f) = whole {
            job.say(format!("The picture subtitle inside has only {} lines (title cards, not the dialogue), and {} has the whole text — it can go",
                            pics.len(), f.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default()));
            return Ok(());
        }
    }
    if pics.len() < pictures::FEW {
        return Err(format!("it has only {} lines, too few to check anything against", pics.len()));
    }
    let files = subtitle_files(video, language, None);
    let agrees = |f: &std::path::PathBuf| -> bool {
        let fit = pictures::fit(&pictures::spans_of(f), &pics);
        job.say(format!("{}: {:.0}% of its lines start with the picture subtitle's{}", f.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default(),
                        fit.score, if fit.ok { "" } else { " — it can't stand in for it" }));
        if fit.ok && pictures::has_unclear_words(video, &it.id, f) {
            job.say("A few of its words are uncertain, so the picture subtitle can't go yet");
            return false;
        }
        fit.ok
    };
    let (sdh, regular): (Vec<_>, Vec<_>) = files.into_iter().partition(|f| crate::jobs::is_sdh_file(f));
    if regular.iter().any(agrees) {
        return Ok(());
    }
    job.say(format!("The {} subtitle inside is a picture subtitle ({}) — getting it as text before it goes", p.lang, p.codec));
    match pictures::text_from_picture(job, it, video, language, &pictures::Picture::Track(p), true) {
        Ok(msg) => {
            job.say(msg);
            // look at the file that is really there now
            let f = subtitle_files(video, language, None).into_iter().find(|f| !crate::jobs::is_sdh_file(f)).filter(agrees)
                .ok_or("the text that was saved doesn't line up with it")?;
            let n = f.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
            if !saved.contains(&n) {
                saved.push(n);
            }
            Ok(())
        }
        // the hearing-impaired one has all the dialogue too
        Err(_) if sdh.iter().any(agrees) => Ok(()),
        Err(why) => Err(why),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_last_subtitle_in_your_language_is_kept() {
        let s = |i: i64, lang: &str, forced: bool, sdh: bool| SubStream { index: i, codec: "subrip".into(), kind: "text".into(), lang: lang.into(), title: String::new(), forced, sdh, commentary: false };
        let ids = |v: &[SubStream], out: &[i64]| last_ones(v, out, "en").iter().map(|s| s.index).collect::<Vec<_>>();
        assert_eq!(ids(&[s(1, "und", false, false)], &[1]), vec![1]); // the only one, without a language
        assert_eq!(ids(&[s(1, "eng", false, false), s(2, "und", false, false)], &[2]), Vec::<i64>::new()); // English stays inside
        assert_eq!(ids(&[s(1, "eng", true, false), s(2, "und", false, false), s(3, "swe", false, false)], &[2, 3]), vec![2]); // a forced one isn't enough
        assert_eq!(ids(&[s(1, "und", false, false), s(2, "eng", false, true), s(3, "eng", false, false)], &[1, 2, 3]), vec![3, 2, 1]);
        let en = "You know what this is? It is not what they said to you, and we have to be right here for the show.\n".repeat(20);
        let sv = "Det här är inte vad de sade till dig, och vi måste vara här när det börjar klockan åtta ikväll.\n".repeat(20);
        assert!(in_language(&en, "en") && !in_language(&sv, "en") && in_language(&sv, "sv") && !in_language(&en, "sv"));
    }

    #[test]
    fn a_whole_subtitle_and_not_a_few_signs() {
        assert!(is_whole(420, 1_290_000, 1320.0));
        assert!(!is_whole(12, 1_290_000, 1320.0), "signs only");
        assert!(!is_whole(420, 600_000, 1320.0), "stops halfway");
    }

    #[test]
    fn says_where_a_video_is_damaged() {
        let e = "[in#0/matroska,webm @ 0000022160d10700] 0x00 at pos 1219144678 (0x48aaabe6) invalid as first byte of an EBML number";
        assert!(read_errors(e).is_some());
        assert!(damaged(e, 3703941189, 3600.0).contains("damaged, around minute 20 —"), "{}", damaged(e, 3703941189, 3600.0));
        assert!(damaged("read error", 3703941189, 3600.0).starts_with("The video file itself is damaged —"));
    }

    #[test]
    fn a_late_subtitle_is_not_a_shorter_film() {
        let dir = std::env::temp_dir().join(format!("cap-len-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (v, short) = (dir.join("a.mkv"), dir.join("b.mkv"));
        for (p, secs) in [(&v, "20"), (&short, "14")] {
            let ok = std::process::Command::new("ffmpeg").args(["-v", "error", "-y", "-f", "lavfi", "-i", &format!("testsrc=d={secs}:s=64x64:r=10")]).arg(p).status();
            if !ok.map(|s| s.success()).unwrap_or(false) {
                return; // no ffmpeg here
            }
        }
        // asked about with a length that is 4 seconds too long: still finds the real last picture
        assert!((last_picture(&v.to_string_lossy(), 24.0).unwrap() - 19.9).abs() < 0.05);
        assert!((last_picture(&short.to_string_lossy(), 20.0).unwrap() - 13.9).abs() < 0.05);
        let _ = std::fs::remove_dir_all(&dir);
    }
    fn info(codecs: &[(&str, &str)], secs: f64, chapters: usize) -> Value {
        json!({"streams": codecs.iter().map(|(t, c)| json!({"codec_type": t, "codec_name": c, "duration": secs.to_string()})).collect::<Vec<_>>(),
               "chapters": vec![json!({}); chapters], "format": {}})
    }

    #[test]
    fn taking_languages_out() {
        let a = |i: i64, lang: &str, on: &[&str]| json!({"codec_type": "audio", "codec_name": "aac", "index": i, "channels": 2, "tags": {"language": lang}, "disposition": on.iter().map(|k| (k.to_string(), 1)).collect::<HashMap<_, _>>()});
        let s = |i: i64, lang: &str| json!({"codec_type": "subtitle", "codec_name": "subrip", "index": i, "tags": {"language": lang}, "disposition": {}});
        let want = |audio: &[&str], subs: &[&str], first: &str| Languages { audio: audio.iter().map(|x| x.to_string()).collect(), subtitles: subs.iter().map(|x| x.to_string()).collect(), first: first.into() };
        let v = json!({"streams": [{"codec_type": "video", "index": 0}, a(1, "spa", &["default"]), a(2, "eng", &[]), s(3, "spa"), s(4, "eng"), a(5, "und", &[])]});
        // Spanish goes, sound and subtitles; English plays first now
        let p = plan(&v, &want(&["es"], &["es"], ""), "en");
        assert_eq!((p.out, p.first, p.only), (vec![1, 3], Some(0), false));
        // the language you want gone is all there is: the sound stays
        let one = json!({"streams": [a(1, "spa", &["default"]), a(2, "eng", &["comment"])]});
        let p = plan(&one, &want(&["es"], &[], ""), "en");
        assert!(p.out.is_empty() && p.only && p.first.is_none());
        // only another one first
        let p = plan(&v, &want(&[], &[], "en"), "en");
        assert_eq!((p.out.len(), p.first), (0, Some(1)));
        // it does already
        let en = json!({"streams": [a(1, "eng", &["default"]), a(2, "spa", &[])]});
        assert_eq!(plan(&en, &want(&[], &[], "en"), "en"), Plan::default());
        assert_eq!(plan(&en, &want(&["es"], &[], ""), "en").first, None, "English plays first as before");
        // a language that isn't there changes nothing; tracks without one only go when that is asked for
        assert_eq!(plan(&v, &want(&["fr"], &["fr"], ""), "en"), Plan::default());
        assert_eq!(plan(&v, &want(&["und"], &[], ""), "en").out, vec![5]);
        // the two ways a language can be written are one language, also in a request kept in the queue by an older version
        let cz = json!({"streams": [a(1, "eng", &["default"]), s(2, "ces"), s(3, "cze"), s(4, "\"ces\"")]});
        let l = Languages::from(&json!({"audio": [], "subtitles": ["cze"], "first": ""}));
        assert_eq!(plan(&cz, &l, "en").out, vec![2, 3, 4]);
        assert_eq!(plan(&cz, &l, "en").gone, vec!["Czech subtitles"]);
    }

    #[test]
    fn only_real_sound_counts_as_sound() {
        let a = |i: i64, lang: &str, title: &str, secs: &str| json!({"codec_type": "audio", "codec_name": "aac", "index": i, "channels": 2, "duration": secs, "tags": {"language": lang, "title": title}, "disposition": {}});
        let gone = Languages { audio: vec!["ja".into()], ..Default::default() };
        for (title, secs) in [("Isolated Score", "1400"), ("Director's Commentary", "1400"), ("Kommentar", "1400"), ("AD", "1400"), ("", "300")] {
            let p = plan(&json!({"streams": [a(1, "jpn", "", "1400"), a(2, "eng", title, secs)]}), &gone, "en");
            assert!(p.only && p.out.is_empty(), "{title} {secs}");
        }
        assert_eq!(plan(&json!({"streams": [a(1, "jpn", "", "1400"), a(2, "eng", "Adam's mix", "1399")]}), &gone, "en").out, vec![1]);
    }

    #[test]
    fn covers_and_flags_are_kept_as_they_are() {
        let v = json!({"streams": [
            {"codec_type": "video", "codec_name": "hevc", "index": 0, "disposition": {"default": 1}},
            {"codec_type": "audio", "codec_name": "aac", "index": 1, "disposition": {"default": 1}},
            {"codec_type": "audio", "codec_name": "aac", "index": 2, "disposition": {"default": 0}},
            {"codec_type": "subtitle", "codec_name": "subrip", "index": 3, "disposition": {"default": 0}},
            {"codec_type": "video", "codec_name": "mjpeg", "index": 4, "disposition": {"attached_pic": 1}, "tags": {"filename": "cover.jpg"}}]});
        let w = Want::new(&v, &[1], Some(0), 0.5);
        assert_eq!((w.tracks.len(), w.covers), (3, 1));
        assert_eq!(w.tracks[1]["disposition"]["default"], 1, "what is left plays first");
        let copy = |cover: Value, sub: i64| json!({"streams": [v["streams"][0], {"codec_type": "audio", "codec_name": "aac", "index": 1, "disposition": {"default": 1}},
            {"codec_type": "subtitle", "codec_name": "subrip", "index": 2, "disposition": {"default": sub}}, {"codec_type": "video", "codec_name": "mjpeg", "index": 3, "disposition": cover, "tags": {"FILENAME": "cover.jpg"}}]});
        assert!(compare(&v, &copy(json!({"attached_pic": 1}), 0), 100, 90, "matroska", &w).is_empty());
        assert_eq!(compare(&v, &copy(json!({"attached_pic": 1}), 1), 100, 90, "matroska", &w).len(), 1, "a subtitle that shows by itself now");
        let old = copy(json!({"attached_pic": 0}), 0);
        assert_eq!(compare(&v, &old, 100, 90, "matroska", &w).len(), 2, "the cover became a video track");
        assert!(is_stray_cover(&old["streams"][3]) && !is_stray_cover(&v["streams"][4]));
    }

    #[test]
    fn checksums_of_old_and_new_ffmpeg() {
        let old = "0,v,MD5=42e84bccfd6edadc7796df500e085413\r\n1,a,MD5=5cf620ee2c6e0bfd93c54fc3d2953a9f\r\n";
        let new = "#format: stream checksums\n#version: 2\n#hash: MD5\n#extradata 0,       46, 305381560885dd462cf2221bc0ae81e1\n#stream#, size, hash\n\
                   0,     2654693, 42e84bccfd6edadc7796df500e085413\n1,     1681310, 5cf620ee2c6e0bfd93c54fc3d2953a9f\n";
        assert_eq!(checksums(old).len(), 2);
        assert_eq!(checksums(old), checksums(new));
        assert!(checksums("Unknown format").is_empty());
    }

    #[test]
    fn a_bad_copy_is_noticed() {
        let old = info(&[("video", "h264"), ("audio", "aac"), ("subtitle", "subrip"), ("attachment", "ttf")], 1400.0, 5);
        let ok = info(&[("video", "h264"), ("audio", "aac"), ("attachment", "ttf")], 1400.0, 5);
        let w = Want { tracks: streams(&ok).filter(|s| is_media(s)).cloned().collect(), covers: 0, least: 0.5 };
        assert!(compare(&old, &ok, 1000, 990, "matroska", &w).is_empty());
        for (bad, size) in [
            (info(&[("video", "h264"), ("attachment", "ttf")], 1400.0, 5), 990),
            (info(&[("video", "h264"), ("audio", "ac3"), ("attachment", "ttf")], 1400.0, 5), 990),
            (info(&[("video", "h264"), ("audio", "aac"), ("attachment", "ttf")], 1300.0, 5), 990),
            (info(&[("video", "h264"), ("audio", "aac"), ("attachment", "ttf")], 1400.0, 4), 990),
            (info(&[("video", "h264"), ("audio", "aac")], 1400.0, 5), 990),
            (ok.clone(), 400),
            (old.clone(), 990),
        ] {
            assert_eq!(compare(&old, &bad, 1000, size, "matroska", &w).len(), 1);
        }
        assert!(read_errors("[matroska @ 0x1] File ended prematurely at pos. 5").is_some());
        assert!(read_errors("Application provided invalid, non monotonically increasing dts").is_none());
    }
}
