//! Checking the timing on the page: a few well-chosen spots of a video, each as a short clip any browser can play,
//! with the sound drawn as a wave. The subtitle's lines go along as data, so the page can move them while it plays.
use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use crate::engine::{self, Purpose};
use crate::history::{file_key, HISTORY};
use crate::library::{self, Item};
use crate::subs::{self, Cue};
use crate::{config, paths, tools};

/// Length of a clip.
pub const LEN: i64 = 13_000;
/// One step of the wave.
const STEP: usize = 40;
const KEEP: usize = 40;

/// Only the words, without position and italics codes.
fn plain(text: &str) -> String {
    static TAGS: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| regex::Regex::new(r"\{[^}]*\}|<[^>]*>").unwrap());
    TAGS.replace_all(text, "").replace("\\N", "\n").replace("\\n", "\n").replace("\\h", " ").trim().to_string()
}

/// The subtitle whose timing is in question: the one the last sync was about, else the regular one.
pub fn subtitle_of(it: &Item) -> Option<PathBuf> {
    let video = it.path.as_deref()?;
    if let Some(e) = HISTORY.find(video, &it.id).filter(|e| !e.subtitle.is_empty()) {
        let p = Path::new(video).parent()?.join(&e.subtitle);
        if p.is_file() {
            return Some(p);
        }
    }
    let all = library::subtitle_files(video, &config::language(), None);
    all.iter().find(|p| !crate::jobs::is_sdh_file(p)).or(all.first()).cloned()
}

/// Where to look: near the start, near the end and in the middle (a subtitle can be right at one and off at another).
/// A good spot has a few lines with pauses between them, so it shows whether they start when somebody speaks.
fn spots(cues: &[Cue]) -> Vec<i64> {
    let said: Vec<&Cue> = cues.iter().filter(|c| c.end > c.start && !c.text.is_empty()).collect();
    let Some(end) = said.iter().map(|c| c.end).max() else { return vec![] };
    let sound = |t: &str| t.contains(['♪', '♫', '#']) || t.starts_with(['[', '(']);
    let score = |i: usize| -> f64 {
        let from = said[i].start - 900;
        let inside: Vec<&&Cue> = said[i..].iter().take_while(|c| c.start < from + LEN).filter(|c| c.end <= from + LEN).collect();
        let covered = inside.iter().map(|c| c.end - c.start).sum::<i64>() as f64 / LEN as f64;
        let pauses = inside.windows(2).filter(|w| w[1].start - w[0].end >= 400).count() as f64;
        let noise = inside.iter().filter(|c| sound(&c.text)).count() as f64;
        // songs: the same line again, or lines on top of each other
        let song = inside.windows(2).filter(|w| w[1].start < w[0].end - 200).count()
            + (1..inside.len()).filter(|&k| inside[..k].iter().any(|c| c.text == inside[k].text)).count();
        inside.len().min(5) as f64 + 1.2 * pauses.min(4.0) - 3.0 * (covered - 0.55).abs() - 2.0 * (noise + song as f64)
    };
    let mut out: Vec<i64> = vec![];
    for (lo, hi) in [(0.12, 0.36), (0.68, 0.93), (0.36, 0.64)] {
        let best = (0..said.len()).filter(|&i| (lo..hi).contains(&(said[i].start as f64 / end as f64)))
            .map(|i| (score(i), i)).max_by(|a, b| a.0.total_cmp(&b.0).then(b.1.cmp(&a.1)));
        if let Some((_, i)) = best {
            let at = (said[i].start - 900).max(0);
            if out.iter().all(|x| (x - at).abs() > LEN) {
                out.push(at);
            }
        }
    }
    if out.is_empty() {
        out.push((said[0].start - 900).max(0));
    }
    out
}

/// What the page needs to ask about the timing: the spots, each with the lines around it.
pub fn timing(it: &Item) -> Result<Value, String> {
    let sub = subtitle_of(it).ok_or("There is no subtitle next to this video")?;
    let file = subs::read_file(&sub).map_err(|e| format!("Couldn't read the subtitle ({e})"))?;
    let mut cues: Vec<Cue> = file.spoken().into_iter().map(|i| Cue { text: plain(&file.cues[i].text), ..file.cues[i].clone() }).collect();
    cues.sort_by_key(|c| (c.start, c.end));
    let list: Vec<Value> = spots(&cues).into_iter().map(|at| {
        // some more on both sides, for when the subtitle is moved
        let near: Vec<Value> = cues.iter().filter(|c| c.end > at - LEN && c.start < at + 2 * LEN && !c.text.is_empty())
            .map(|c| json!({"s": c.start - at, "e": c.end - at, "t": c.text})).collect();
        json!({"at": at, "len": LEN, "cues": near})
    }).collect();
    if list.is_empty() {
        return Err("The subtitle has no lines".into());
    }
    // which sound can be heard: yours when it's there
    let video = it.path.clone().unwrap_or_default();
    let info = crate::probe::ffprobe(&video).map_err(|e| format!("Couldn't read the video ({e})"))?;
    let pick = engine::pick_from(&info, &config::language(), Purpose::Words);
    let sound: Vec<Value> = crate::probe::audio_streams(&info).iter()
        .map(|a| json!({"n": a.n, "lang": library::lang_key(&a.lang), "title": a.title, "extra": a.extra})).collect();
    Ok(json!({"sound": sound, "play": pick.n, "dub_of": if pick.dub { json!(library::lang_key(&pick.original)) } else { Value::Null },
              "title": crate::jobs::Jobs::title(it), "subtitle": sub.file_name().map(|f| f.to_string_lossy().to_string()), "spots": list}))
}

/// The clip that starts at `at`: made on first use (a few seconds), kept for a while. {"video": address, "wave": 0–100…}
/// `track`: the sound track to play (None: yours when it's there).
pub fn clip(it: &Item, at: i64, track: Option<usize>) -> Result<Value, String> {
    let video = it.path.clone().ok_or("The folder of this video can't be reached")?;
    let key = file_key(Path::new(&video));
    if key.is_empty() {
        return Err("The video file isn't there right now".into());
    }
    let which = track.map(|n| n.to_string()).unwrap_or_default();
    let name = crate::auth::hex(&crate::web::sha1_bytes(format!("{video}|{key}|{at}|{which}").as_bytes())[..12]);
    let dir = paths::sub("clips");
    let (mp4, wave) = (dir.join(format!("{name}.mp4")), dir.join(format!("{name}.json")));
    let done = || -> Option<Value> {
        let levels: Value = serde_json::from_slice(&std::fs::read(&wave).ok()?).ok()?;
        mp4.is_file().then(|| json!({"video": format!("/api/clips/{name}.mp4"), "wave": levels, "step": STEP}))
    };
    if let Some(v) = done() {
        return Ok(v);
    }
    // one at a time: the page asks for the next one while this one is on show
    static ONE: parking_lot::Mutex<()> = parking_lot::Mutex::new(());
    let _one = ONE.lock();
    if let Some(v) = done() {
        return Ok(v);
    }
    if tools::find("ffmpeg").is_none() {
        crate::setup::ensure_ffmpeg().map_err(|e| format!("ffmpeg is missing: {e}"))?;
    }
    let pick = track.and_then(|n| engine::audio_track(&video, n)).unwrap_or_else(|| engine::pick_audio(&video, &config::language(), Purpose::Words));
    let part = dir.join(format!("{name}.part.mp4"));
    let make = |hdr: bool, center: bool| -> Result<Vec<u8>, String> {
        let mut look = String::from("scale='min(960,iw)':-2");
        if hdr {
            look += ",zscale=t=linear:npl=100,format=gbrpf32le,zscale=p=bt709,tonemap=hable:desat=0,zscale=t=bt709:m=bt709:r=tv";
        }
        let audio = if center { pick.args.clone() } else { pick.all_channels() };
        let filter = format!("{},highpass=f=180,lowpass=f=3400", audio.last().cloned().unwrap_or_default()); // where voices are
        let secs = |ms: i64| format!("{:.3}", ms as f64 / 1000.0);
        let o = tools::command(tools::ffmpeg())
            .args(["-nostdin", "-y", "-v", "error", "-ss", &secs(at), "-t", &secs(LEN), "-i", &video])
            .args(["-map", "0:V:0?", "-map", &audio[1], "-vf", &format!("{look},format=yuv420p")])
            .args(["-c:v", "libx264", "-preset", "veryfast", "-crf", "25", "-threads", "4", "-c:a", "aac", "-ac", "2", "-b:a", "128k"])
            .args(["-sn", "-dn", "-map_metadata", "-1", "-map_chapters", "-1", "-movflags", "+faststart"]).arg(&part)
            .args(["-map", &audio[1], "-af", &filter, "-vn", "-ac", "1", "-ar", "8000", "-f", "s16le", "pipe:1"])
            .output().map_err(|e| format!("Can't run ffmpeg ({e})"))?;
        if !o.status.success() || !part.is_file() {
            let why = String::from_utf8_lossy(&o.stderr).trim().lines().last().unwrap_or("").chars().take(160).collect::<String>();
            return Err(format!("Couldn't take a clip out of this video ({why})"));
        }
        Ok(o.stdout)
    };
    let hdr = is_hdr(&video);
    let mut sound = make(hdr, true).or_else(|e| if hdr { make(false, true) } else { Err(e) })?;
    // some videos are labelled 5.1 but keep the dialogue elsewhere
    if pick.center() && levels(&sound).1 < 120.0 {
        sound = make(hdr, false).unwrap_or(sound);
    }
    paths::write_atomic(&wave, &serde_json::to_vec(&levels(&sound).0).unwrap_or_default()).map_err(|e| e.to_string())?;
    std::fs::rename(&part, &mp4).map_err(|e| e.to_string())?;
    tidy(&dir);
    done().ok_or_else(|| "Couldn't keep the clip".into())
}

fn is_hdr(video: &str) -> bool {
    let o = tools::command(tools::ffprobe()).args(["-v", "error", "-select_streams", "v:0", "-show_entries", "stream=color_transfer", "-of", "csv=p=0", video]).output();
    o.map(|o| { let t = String::from_utf8_lossy(&o.stdout).to_string(); t.contains("smpte2084") || t.contains("arib-std-b67") }).unwrap_or(false)
}

/// Loudness per step, 0–100, and the loudest one as it is.
fn levels(pcm: &[u8]) -> (Vec<u8>, f64) {
    let v: Vec<f64> = pcm.chunks(8 * STEP * 2).map(|c| {
        let s = c.chunks_exact(2).map(|b| (i16::from_le_bytes([b[0], b[1]]) as f64).powi(2)).sum::<f64>();
        (s / (c.len() / 2).max(1) as f64).sqrt()
    }).collect();
    let top = v.iter().copied().fold(0.0, f64::max);
    // what is always there (music, rain) goes down to nothing; quiet speech should still be seen next to a shout
    let mut sorted = v.clone();
    sorted.sort_by(f64::total_cmp);
    let floor = sorted.get(sorted.len() / 6).copied().unwrap_or(0.0).min(top * 0.4);
    (v.iter().map(|x| if top < 1.0 { 0 } else { (((x - floor).max(0.0) / (top - floor)).powf(0.75) * 100.0).round() as u8 }).collect(), top)
}

/// Keep the newest clips only.
fn tidy(dir: &Path) {
    let mut files: Vec<(std::time::SystemTime, PathBuf)> = std::fs::read_dir(dir).into_iter().flatten().flatten()
        .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path()))).collect();
    files.sort();
    let n = files.len().saturating_sub(KEEP * 2);
    files.into_iter().take(n).for_each(|(_, p)| { let _ = std::fs::remove_file(p); });
}

/// A clip's file, if the name is one of ours.
pub fn file(name: &str) -> Option<PathBuf> {
    let stem = name.strip_suffix(".mp4")?;
    (stem.len() == 24 && stem.chars().all(|c| c.is_ascii_hexdigit())).then(|| paths::sub("clips").join(name)).filter(|p| p.is_file())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spots_have_talk_with_pauses() {
        // an hour: chatter without a pause, except for three quiet talks
        let mut cues = vec![];
        let mut t = 10_000;
        while t < 3_600_000 {
            let calm = [600_000, 1_800_000, 3_000_000].iter().any(|x| (x..&(x + 20_000)).contains(&&t));
            let (len, gap) = if calm { (1_600, 1_400) } else { (3_000, 40) };
            cues.push(Cue { start: t, end: t + len, text: format!("Line {t}") });
            t += len + gap;
        }
        let s = spots(&cues);
        assert_eq!(s.len(), 3);
        for (a, b) in s.iter().zip([600_000, 3_000_000, 1_800_000]) {
            assert!((a - b).abs() < 15_000, "{a} should be near {b}");
        }
        assert!(spots(&[]).is_empty());
        assert_eq!(spots(&cues[..1]), [9_100]);
    }

    #[test]
    fn names_of_clips() {
        assert!(file("../../settings.json").is_none() && file("a.mp4").is_none());
        assert_eq!(plain("{\\an8}<i>Hi</i>\\Nyou"), "Hi\nyou");
        let quiet = [0u8; 1600];
        assert_eq!(levels(&quiet).0, [0, 0, 0]);
    }
}
