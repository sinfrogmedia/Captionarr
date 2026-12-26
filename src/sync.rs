//! Syncing one subtitle file and judging the result: a built-in subtitle of the same video is the reference when
//! there is one, else the audio; Deep sync (speech-to-text) takes the cases the quick sync can't be sure about.
//!
//! Every sync ends in a verdict (job note "_verdict"): good, uncertain, or wrong (doesn't fit this video). Only a
//! clearly better position is ever applied: when in doubt the file stays as it was and gets flagged.
use parking_lot::Mutex;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::Instant;

use crate::engine::{self, Reference, Scorer};
use crate::jobs::{cleanup, swap, Job};
use crate::library::lang_matches;
use crate::probe::{SubStream, PROBES};
use crate::stats::STATS;
use crate::subs::{self, Format, SubFile};
use crate::history::HISTORY;
use crate::{config, deep, tools, wordalign};

/// "_last_after" is a confidence on this scale: at least GOOD_MATCH when the verdict is good, below LOW_MATCH when not.
pub const LOW_MATCH: f64 = 50.0;
pub const GOOD_MATCH: f64 = 58.0;

// How clearly a position has to stand out in the audio (see engine.rs for the measurements; 230 wrong pairs gave
// at most 4.1 close by, 4.8 further off and 5.1 with a frame-rate change)
const CLEAR_NEAR: f64 = 5.0; // shifts up to 15 s
const CLEAR_FAR: f64 = 6.0; // bigger shifts
const CLEAR_STRETCHED: f64 = 6.5; // shifts beyond a minute, and frame-rate changes
const DOUBTFUL: f64 = 4.5; // below this it is no better than chance
const CLEAR_SECTION: f64 = 5.0; // each part of a subtitle for a different cut...
const SECTION_SHARE: f64 = 0.12; // ...and its size
const MAX_SECTIONS: usize = 4;

/// Share of lines that start together with the built-in subtitle's (engine::starts_together): other episodes reach 45
/// at their luckiest position, the same episode 65-95 even with lines split or left out differently.
pub const AGREES: f64 = 60.0;
const DISAGREES: f64 = 48.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Verdict {
    Good,
    Uncertain,
    /// doesn't fit this video
    Wrong,
}

impl Verdict {
    pub fn name(self) -> &'static str {
        match self {
            Verdict::Good => "good",
            Verdict::Uncertain => "uncertain",
            Verdict::Wrong => "wrong",
        }
    }
}

/// Tell the job how a sync turned out.
pub fn report(job: &Job, v: Verdict, confidence: f64) {
    let c = match v {
        Verdict::Good => confidence.clamp(GOOD_MATCH, 100.0),
        Verdict::Uncertain => confidence.clamp(1.0, LOW_MATCH - 1.0),
        Verdict::Wrong => 0.0,
    };
    job.note("_verdict", json!(v.name()));
    job.note("_last_after", json!(c));
    job.warn(v != Verdict::Good);
}

/// A built-in subtitle to time against.
#[derive(Clone)]
struct Builtin {
    stream: SubStream,
    spans: Vec<(i64, i64)>,
    /// text tracks only
    cues: Vec<subs::Cue>,
    /// in the subtitle's own language
    mine: bool,
}

/// References are reused while the same video is being worked on (several subtitles, retries).
#[derive(Default)]
struct Cache {
    video: String,
    key: String,
    builtin: Option<Option<Builtin>>,
    audio: Option<Reference>,
    /// the track that plays first, when another one was listened to
    other: Option<Reference>,
}
static CACHE: LazyLock<Mutex<Cache>> = LazyLock::new(Default::default);

fn file_key(p: &str) -> String {
    std::fs::metadata(p)
        .map(|m| format!("{}:{:?}", m.len(), m.modified().ok()))
        .unwrap_or_default()
}

fn name_of(p: &Path) -> String {
    p.file_name().map(|f| f.to_string_lossy().to_string()).unwrap_or_default()
}

pub fn has_reference(video: &str, language: &str) -> bool {
    PROBES.get(video, false).map(|s| !candidates(&s, language).is_empty()).unwrap_or(false)
}

static NOT_DIALOGUE: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"(?i)\b(signs?|songs?|s&s|forced|karaoke|commentary|lyrics)\b").unwrap());

/// Built-in subtitle tracks worth timing against, best first: the subtitle's language before others, text before
/// pictures, and tracks named after signs, songs or forced lines last.
fn candidates(subs: &[SubStream], language: &str) -> Vec<(bool, SubStream)> {
    let picture = |s: &SubStream| matches!(s.codec.as_str(), "hdmv_pgs_subtitle" | "pgssub" | "dvd_subtitle" | "dvdsub");
    let mut v: Vec<(bool, SubStream)> = subs.iter()
        .filter(|s| !s.forced && !s.commentary && (s.kind == "text" || picture(s)))
        .map(|s| (s.lang != "und" && lang_matches(&s.lang, language), s.clone()))
        .collect();
    v.sort_by_key(|(mine, s)| (NOT_DIALOGUE.is_match(&s.title), !mine, s.kind != "text"));
    v
}

/// Find and read the built-in subtitle to time against. Tracks with too few lines to be the dialogue are skipped.
fn read_builtin(job: &Job, video: &str, language: &str) -> Option<Builtin> {
    let list = candidates(&PROBES.get(video, false)?, language);
    let minutes = engine::duration(video).unwrap_or(0.0) / 60.0;
    let mut best: Option<Builtin> = None;
    for (mine, s) in list.iter().take(4) {
        if job.cancelled() {
            return None;
        }
        // a full track in the right language is all we need; a thin one could be signs, so look at the others too
        if let Some(b) = &best {
            if b.spans.len() as f64 >= 6.0 * minutes || b.mine && !mine {
                break;
            }
        }
        let read = if s.kind == "text" { text_track(video, s) } else { track_pictures(video, s.index).map(|v| (v, vec![])) };
        match read {
            Ok((spans, cues)) => {
                let least = if NOT_DIALOGUE.is_match(&s.title) { 8.0 } else { 2.0 };
                if spans.len() < 20 || (spans.len() as f64) < least * minutes {
                    job.say(format!("The built-in {} subtitle (track {}) has only {} lines — too few to be the dialogue, not used", s.lang, s.index, spans.len()));
                } else if best.as_ref().map(|b| spans.len() * 2 > b.spans.len() * 3).unwrap_or(true) {
                    best = Some(Builtin { stream: s.clone(), spans, cues, mine: *mine });
                }
            }
            Err(e) => job.say(format!("Couldn't use the built-in {} subtitle (track {}): {e}", s.lang, s.index)),
        }
    }
    best
}

type Spans = Vec<(i64, i64)>;

fn text_track(video: &str, s: &SubStream) -> anyhow::Result<(Spans, Vec<subs::Cue>)> {
    let fmt = if s.codec == "ass" || s.codec == "ssa" { "ass" } else { "srt" };
    let out = tools::output(tools::command(tools::ffmpeg())
        .args(["-nostdin", "-v", "error", "-i", video, "-map", &format!("0:{}", s.index), "-f", fmt, "pipe:1"]))?;
    let f = SubFile::parse(&String::from_utf8_lossy(&out.stdout), fmt);
    if f.cues.is_empty() {
        anyhow::bail!("no lines could be read ({})", last_line(&out.stderr, out.status));
    }
    let cues: Vec<subs::Cue> = f.spoken().into_iter().map(|i| f.cues[i].clone()).collect();
    Ok((cues.iter().map(|c| (c.start, c.end)).collect(), cues))
}

fn last_line(stderr: &[u8], status: std::process::ExitStatus) -> String {
    let e = String::from_utf8_lossy(stderr);
    match e.trim().lines().last() {
        Some(l) => l.chars().take(160).collect(),
        None if status.success() => "no error reported".into(),
        None => format!("the reading program stopped: {status}"),
    }
}

/// On-screen spans (ms) of a picture track inside a video. Reading the packet list is quick; if that gives hardly
/// any lines, the track is copied out and its display commands are read instead.
fn track_pictures(video: &str, index: i64) -> anyhow::Result<Spans> {
    let out = tools::output(tools::command(tools::ffprobe())
        .args(["-v", "error", "-select_streams", &index.to_string(), "-show_entries", "packet=pts_time,dts_time,duration_time,size:format=start_time",
               "-of", "compact=p=0", video]))?;
    let listing = String::from_utf8_lossy(&out.stdout);
    let quick = spans_from_packets(&listing);
    if quick.len() >= 100 {
        return Ok(quick);
    }
    let sup = tools::output(tools::command(tools::ffmpeg())
        .args(["-nostdin", "-v", "error", "-copyts", "-i", video, "-map", &format!("0:{index}"), "-c:s", "copy", "-f", "sup", "pipe:1"]))?;
    let mut slow = spans_from_sup(&sup.stdout);
    let start = start_time(&listing);
    slow.iter_mut().for_each(|s| *s = (s.0 - start, s.1 - start));
    let best = if slow.len() > quick.len() { slow } else { quick };
    if best.is_empty() {
        let why = if out.status.success() && sup.status.success() { String::new() } else {
            format!("; {}", if out.status.success() { last_line(&sup.stderr, sup.status) } else { last_line(&out.stderr, out.status) })
        };
        anyhow::bail!("no lines found in its {} packets{why}", listing.lines().filter(|l| l.contains("size=")).count());
    }
    Ok(best)
}

/// On-screen spans (ms) of a picture subtitle file (.sup).
pub fn picture_spans(sup: &Path) -> Option<Spans> {
    let v = spans_from_sup(&std::fs::read(sup).ok()?);
    if v.is_empty() { None } else { Some(v) }
}

/// On-screen spans (ms) of a picture subtitle track inside a video (stream index `index`).
pub fn track_spans(video: &str, index: i64) -> Result<Spans, String> {
    track_pictures(video, index).map_err(|e| e.to_string())
}

/// "a=1|b=2" -> the value of `key`, if it is a number.
fn field(line: &str, key: &str) -> Option<f64> {
    line.trim().split('|').find_map(|f| f.strip_prefix(key)?.strip_prefix('=')).and_then(|v| v.parse().ok())
}

/// Where the video's clock starts, in ms (players and ffmpeg's converted subtitles count from there). Tiny values are
/// just audio padding.
fn start_time(listing: &str) -> i64 {
    let t = listing.lines().filter(|l| !l.contains("size=")).find_map(|l| field(l, "start_time")).unwrap_or(0.0);
    if t.abs() >= 0.5 { (t * 1000.0) as i64 } else { 0 }
}

/// ffprobe's packet list -> on-screen spans. DVD subtitles carry their own duration; Blu-ray ones are shown by a
/// display set with a picture (large) and cleared by the next one.
fn spans_from_packets(listing: &str) -> Spans {
    let start = start_time(listing);
    let rows: Vec<(i64, Option<f64>, u64)> = listing
        .lines()
        .filter_map(|l| {
            let t = field(l, "pts_time").or_else(|| field(l, "dts_time"))?;
            Some(((t * 1000.0).round() as i64 - start, field(l, "duration_time").filter(|d| *d > 0.05), field(l, "size")? as u64))
        })
        .collect();
    if rows.iter().filter(|r| r.1.is_some()).count() * 2 > rows.len() {
        return rows.iter().filter_map(|r| Some((r.0, r.0 + (r.1?.min(10.0) * 1000.0) as i64))).collect();
    }
    // some files store each piece of a display set as its own packet (same time): add them up
    let mut sets: Vec<(i64, u64)> = vec![];
    for (t, _, n) in rows {
        match sets.last_mut() {
            Some(l) if (l.0 - t).abs() <= 1 => l.1 += n,
            _ => sets.push((t, n)),
        }
    }
    sets.sort_unstable();
    on_screen(&sets.iter().map(|s| (s.0, s.1 > 200)).collect::<Vec<_>>())
}

/// Changes of what's on screen (time, something is shown) -> spans of at most 10 s.
fn on_screen(changes: &[(i64, bool)]) -> Spans {
    let mut v: Spans = changes.windows(2).filter(|w| w[0].1 && w[1].0 > w[0].0).map(|w| (w[0].0, w[1].0.min(w[0].0 + 10_000))).collect();
    if let Some(&(t, true)) = changes.last() {
        v.push((t, t + 3000));
    }
    v
}

/// Reads the display commands of a Blu-ray subtitle stream (.sup): each set says when, and how many pictures to show.
fn spans_from_sup(sup: &[u8]) -> Spans {
    let mut changes: Vec<(i64, bool)> = vec![];
    // the set being read: time, pictures shown, a repeat for players that skip around (0x40), has a new picture
    let mut set: Option<(i64, bool, bool, bool)> = None;
    let mut i = 0;
    while i + 13 <= sup.len() {
        if &sup[i..i + 2] != b"PG" {
            i += 1; // damaged spot: look for the next segment
            continue;
        }
        let at = u32::from_be_bytes([sup[i + 2], sup[i + 3], sup[i + 4], sup[i + 5]]) as i64 / 90;
        let size = (sup[i + 11] as usize) << 8 | sup[i + 12] as usize;
        let body = i + 13;
        match sup[i + 10] {
            0x16 if size >= 11 && body + 11 <= sup.len() => set = Some((at, sup[body + 10] > 0, sup[body + 7] == 0x40, false)),
            0x15 => set = set.map(|s| (s.0, s.1, s.2, true)),
            0x80 => {
                if let Some((at, shown, repeat, picture)) = set.take() {
                    // a fade, a move or a repeat of what's already there isn't a new line
                    let was = changes.last().map(|c| c.1).unwrap_or(false);
                    if shown != was || shown && picture && !repeat {
                        changes.push((at, shown));
                    }
                }
            }
            _ => {}
        }
        i = body + size;
    }
    on_screen(&changes)
}

fn max_offset_ms() -> i64 {
    config::get("max_offset_seconds").trim().parse::<f64>().map(|v| (v.clamp(5.0, 3600.0) * 1000.0) as i64).unwrap_or(180_000)
}

// ------------------------------------------------------------------------------------------------- judging a fit

#[derive(Clone, Copy, Debug, PartialEq)]
enum Change {
    None,
    Linear { shift: i64, ratio: f64 },
    Piecewise,
}

/// What to do with a subtitle, and how sure that is.
#[derive(Debug)]
struct Plan {
    verdict: Verdict,
    change: Change,
    file: SubFile,
    /// for people: "clear match with the speech", "only 12 lines"
    why: String,
    confidence: f64,
}

fn moved(file: &SubFile, shift: i64, ratio: f64) -> SubFile {
    let mut f = file.clone();
    if ratio != 1.0 {
        f.scale(ratio);
    }
    f.shift(shift);
    f
}

/// A good fit still isn't a good subtitle when most of it is missing or belongs to something longer.
fn incomplete(spans: &[(i64, i64)], video_ms: i64, on: Option<&[u8]>) -> Option<String> {
    let n = spans.len();
    if n < 20 {
        return Some(format!("it has only {n} line{}", if n == 1 { "" } else { "s" }));
    }
    let after = spans.iter().filter(|s| s.0 > video_ms + 2000 || s.1 < 0).count();
    if after * 10 > n {
        return Some(format!("{after} of its {n} lines fall outside the video"));
    }
    let minutes = video_ms as f64 / 60_000.0;
    if minutes < 5.0 {
        return None;
    }
    let first = spans.iter().map(|s| s.0).min().unwrap_or(0);
    let last = spans.iter().map(|s| s.1).max().unwrap_or(0);
    if (last as f64) < 0.6 * video_ms as f64 {
        return Some(format!("it stops at minute {} of {minutes:.0}", last / 60_000));
    }
    if first as f64 > 0.4 * video_ms as f64 {
        return Some(format!("it only starts at minute {} of {minutes:.0}", first / 60_000));
    }
    if let Some(on) = on {
        // the other direction: how much of the speech has a line?
        let mut covered = vec![false; on.len()];
        for s in spans {
            let (a, b) = (((s.0 / 10).max(0) as usize).min(on.len()), ((s.1 / 10).max(0) as usize).min(on.len()));
            covered[a..b.max(a)].fill(true);
        }
        let speech = on.iter().filter(|&&x| x > 0).count();
        let hit = on.iter().zip(&covered).filter(|(x, c)| **x > 0 && **c).count();
        if (n as f64) < 2.5 * minutes && hit * 4 < speech {
            return Some(format!("it has only {n} lines for {minutes:.0} minutes, and most speech has none (signs or forced lines only?)"));
        }
    }
    None
}

/// Judge a subtitle against the audio.
fn against_audio(file: &SubFile, r: &Reference, foreign: bool, max_ms: i64) -> Plan {
    let spans = file.spans();
    let sc = Scorer::new(r);
    let s = sc.search(&spans, max_ms);
    let f = s.best();
    let confidence = |c: f64| (100.0 * (1.0 - (-c / 6.0).exp())).clamp(0.0, 99.0);
    let keep = |verdict, why: String, c: f64| Plan { verdict, change: Change::None, file: file.clone(), why, confidence: confidence(c) };
    let needed = if (f.ratio - 1.0).abs() > 0.01 || f.shift.abs() > 60_000 { CLEAR_STRETCHED } else if f.shift.abs() > 15_000 { CLEAR_FAR } else { CLEAR_NEAR };

    let mut plan = if s.now >= CLEAR_NEAR && f.ratio == 1.0 && (f.shift.abs() <= 100 || f.shift.abs() <= 700 && s.now >= 0.6 * f.clarity) {
        // professional subtitles often appear a little before the voice (0.6 s in both Scooby-Doo test videos):
        // that's no reason to move them
        let near = if f.shift.abs() <= 200 { String::new() } else { format!(" (the voices are {:+.1}s from it, too little to move it for)", f.shift as f64 / 1000.0) };
        keep(Verdict::Good, format!("already in sync — clear match with the speech{near}"), s.now)
    } else if f.clarity >= needed {
        Plan { verdict: Verdict::Good, change: Change::Linear { shift: f.shift, ratio: f.ratio }, file: moved(file, f.shift, f.ratio),
               why: "clear match with the speech".into(), confidence: confidence(f.clarity) }
    } else if f.ratio == 1.0 && f.shift.abs() <= 15_000 && f.clarity >= DOUBTFUL {
        Plan { verdict: Verdict::Uncertain, change: Change::Linear { shift: f.shift, ratio: 1.0 }, file: moved(file, f.shift, 1.0),
               why: "only a faint match with the speech".into(), confidence: confidence(f.clarity) }
    } else if foreign || spans.len() < 60 || f.clarity >= DOUBTFUL {
        keep(Verdict::Uncertain, "left as is — no position clearly matches the speech".into(), f.clarity)
    } else {
        keep(Verdict::Wrong, "doesn't fit this video — no position matches the speech better than chance (wrong episode or version?)".into(), f.clarity)
    };
    // a different cut: a few long parts, each of them clear by itself
    if let Some(p) = sc.sections(&spans, max_ms, CLEAR_SECTION, SECTION_SHARE).filter(|p| (2..=MAX_SECTIONS).contains(&p.len())) {
        let total: f64 = p.iter().map(|x| x.clarity * x.share.sqrt()).sum();
        let clear = p.iter().all(|x| x.clarity >= CLEAR_SECTION && x.share >= SECTION_SHARE);
        if clear && total > 1.15 * f.clarity {
            let out = engine::apply_split(file, &engine::shifts_per_line(&p, &spans));
            if out.overlaps() <= file.overlaps() + (spans.len() / 100).max(2) {
                plan = Plan { verdict: Verdict::Good, change: Change::Piecewise, file: out, confidence: confidence(total),
                              why: format!("{} parts moved separately ({}) — it was made for a different cut; clear match with the speech", p.len(), list_shifts(&p)) };
            }
        }
    }
    hold_back(plan, file, r.len_ms(), Some(&r.on))
}

fn list_shifts(p: &[engine::Section]) -> String {
    p.iter().map(|x| format!("{:+.1}s", x.shift as f64 / 1000.0)).collect::<Vec<_>>().join(", ")
}

/// An incomplete subtitle is never called good.
fn hold_back(mut plan: Plan, file: &SubFile, video_ms: i64, on: Option<&[u8]>) -> Plan {
    if plan.verdict == Verdict::Good {
        if let Some(why) = incomplete(&plan.file.spans(), video_ms, on) {
            plan.verdict = Verdict::Uncertain;
            plan.why = format!("the timing fits, but {why}");
            if file.spans().len() < 20 {
                // so few lines find a "clear" position by luck
                plan.file = file.clone();
                plan.change = Change::None;
                plan.why = format!("left as is — {why}, too few to be sure of anything");
            }
        }
    }
    plan
}

/// Median distance from the lines to the reference lines they start together with.
fn fine_offset(spans: &[(i64, i64)], reference: &[(i64, i64)]) -> i64 {
    let mut starts: Vec<i64> = reference.iter().map(|x| x.0).collect();
    starts.sort_unstable();
    let mut d: Vec<i64> = spans.iter().filter_map(|x| {
        let i = starts.partition_point(|&t| t < x.0);
        [i.checked_sub(1), Some(i)].into_iter().flatten().filter_map(|i| starts.get(i)).map(|t| t - x.0).min_by_key(|d| d.abs()).filter(|d| d.abs() <= 350)
    }).collect();
    d.sort_unstable();
    d.get(d.len() / 2).copied().unwrap_or(0)
}

/// Judge a subtitle against a built-in subtitle of the same video.
fn against_builtin(file: &SubFile, reference: &[(i64, i64)], max_ms: i64) -> Plan {
    let spans = file.spans();
    let cues: Vec<subs::Cue> = reference.iter().map(|&(start, end)| subs::Cue { start, end, text: "x".into() }).collect();
    let r = Reference::from_cues(&cues);
    let sc = Scorer::new(&r);
    let s = sc.search(&spans, max_ms);
    let agree = |f: &SubFile| engine::starts_together(&f.spans(), reference);
    // candidates in order of preference: a later one has to be clearly better than those before it
    let mut best = (agree(file), 0i64, 1.0f64);
    for (f, margin) in [(s.near, 0.0), (s.far, 3.0), (s.stretched, 8.0)] {
        let a = agree(&moved(file, f.shift, f.ratio));
        if a > best.0 + margin {
            best = (a, f.shift, f.ratio);
        }
    }
    let (mut score, mut shift, ratio) = best;
    let fine = shift + fine_offset(&moved(file, shift, ratio).spans(), reference);
    if fine != shift && agree(&moved(file, fine, ratio)) >= score {
        shift = fine;
        score = agree(&moved(file, shift, ratio));
    }
    let mut change = if ratio == 1.0 && shift.abs() <= 60 { Change::None } else { Change::Linear { shift, ratio } };
    let mut out = if change == Change::None { file.clone() } else { moved(file, shift, ratio) };
    let mut how = String::new();
    if score < 85.0 {
        if let Some(p) = sc.sections(&spans, max_ms, 4.5, 0.03).filter(|p| (2..=8).contains(&p.len())) {
            let cut = engine::apply_split(file, &engine::shifts_per_line(&p, &spans));
            let a = agree(&cut);
            if a >= AGREES && a > score + 5.0 && cut.overlaps() <= file.overlaps() + (spans.len() / 100).max(2) {
                (score, change, out) = (a, Change::Piecewise, cut);
                how = format!("{} parts moved separately ({}) — it was made for a different cut; ", p.len(), list_shifts(&p));
            }
        }
    }
    let end = reference.iter().map(|x| x.1).max().unwrap_or(0);
    if score >= AGREES {
        let already = if change == Change::None { "already in sync — " } else { "" };
        let plan = Plan { verdict: Verdict::Good, change, file: out, confidence: score,
                          why: format!("{how}{already}{score:.0}% of the lines start together with the built-in subtitle's") };
        let mut plan = hold_back(plan, file, end + 120_000, None);
        let (there, covered) = (reference.len(), covered(&plan.file.spans(), reference));
        if plan.verdict == Verdict::Good && covered < 0.6 {
            plan.verdict = Verdict::Uncertain;
            plan.why = format!("the timing fits, but {:.0}% of the built-in subtitle's {there} lines are missing in it", 100.0 * (1.0 - covered));
        }
        return plan;
    }
    // not convincing: leave the file alone
    let (verdict, why) = if score >= DISAGREES || spans.len() < 20 {
        (Verdict::Uncertain, format!("left as is — at best {score:.0}% of the lines start together with the built-in subtitle's, too few to be sure"))
    } else {
        (Verdict::Wrong, format!("doesn't fit this video — at best {score:.0}% of its lines start together with the built-in subtitle's, no more than chance (wrong episode or version?)"))
    };
    Plan { verdict, change: Change::None, file: file.clone(), why, confidence: score.min(LOW_MATCH - 1.0) }
}

/// Share of the reference lines that some line overlaps.
fn covered(spans: &[(i64, i64)], reference: &[(i64, i64)]) -> f64 {
    let mut on = spans.to_vec();
    on.sort_unstable();
    let mut end = i64::MIN;
    let ends: Vec<i64> = on.iter().map(|x| { end = end.max(x.1); end }).collect();
    reference.iter().filter(|r| {
        let i = ends.partition_point(|&e| e <= r.0);
        on.get(i).map(|x| x.0 < r.1).unwrap_or(false)
    }).count() as f64 / reference.len().max(1) as f64
}

/// Line up a subtitle with a built-in text subtitle by their words (same language): this also untangles files no
/// shift can fix. Returns the result, or the share of lines whose words were found.
fn by_words(file: &SubFile, cues: &[subs::Cue], scrambled: bool) -> Result<Plan, f64> {
    let mut words = vec![];
    for c in cues {
        let w = wordalign::words_of(&c.text);
        let n = w.len().max(1) as f64;
        let (s, d) = (c.start as f64 / 1000.0, (c.end - c.start).max(0) as f64 / 1000.0);
        words.extend(w.into_iter().enumerate().map(|(k, w)| (w, s + d * k as f64 / n, s + d * (k + 1) as f64 / n)));
    }
    let (res, out, st) = wordalign::retime(file, &words);
    if !res || st.coverage < 0.6 {
        return Err(st.coverage);
    }
    let reference: Spans = cues.iter().map(|c| (c.start, c.end)).collect();
    let end = reference.iter().map(|x| x.1).max().unwrap_or(0);
    let fits = covered(&out.spans(), &reference) >= 0.6 && engine::starts_together(&out.spans(), &reference) >= AGREES && (!scrambled || st.matched * 10 >= st.lines * 7);
    let plan = Plan { verdict: if fits { Verdict::Good } else { Verdict::Uncertain }, change: Change::Piecewise, file: out, confidence: 100.0 * st.coverage,
                      why: format!("each line placed where the built-in subtitle says the same words ({} of {} lines{})", st.matched, st.lines,
                                   if st.dropped > 0 { format!(", {} lines of a scene this version doesn't have left out", st.dropped) } else { String::new() }) };
    Ok(hold_back(plan, file, end + 120_000, None))
}

// -------------------------------------------------------------------------------------------------------- sync

fn write_tmp(job: &Job, sub: &Path, label: &str, text: &str) -> std::io::Result<PathBuf> {
    let ext = sub.extension().map(|e| e.to_string_lossy().to_string()).unwrap_or_else(|| "srt".into());
    let tmp = job.tmp(sub.parent().unwrap_or(Path::new(".")), &format!("{label}.{ext}"));
    if let Err(e) = std::fs::write(&tmp, text) {
        cleanup(&tmp);
        return Err(e);
    }
    Ok(tmp)
}

/// Put a retimed subtitle in place of the file. The job note "_transform" says what was done, for Undo (jobs.rs keeps
/// the original where it can't be calculated back): new time = old time × ratio + shift_ms when kind is "linear".
pub fn save(job: &Job, sub: &Path, text: &str, kind: &str, shift: i64, ratio: f64) -> Result<(), String> {
    let tmp = write_tmp(job, sub, kind, text).map_err(|e| format!("couldn't write ({e})"))?;
    swap(&tmp, sub)?;
    job.note("_transform", json!({"kind": kind, "shift_ms": shift, "ratio": ratio}));
    let bak = PathBuf::from(format!("{}.bak", sub.to_string_lossy()));
    if !config::flag("keep_backups") && bak.exists() && std::fs::remove_file(&bak).is_ok() {
        job.say(format!("Removed old backup {}", name_of(&bak)));
    }
    Ok(())
}

/// The built-in subtitle and (when asked) the audio of a video, from memory if it's the same video as last time.
fn cached<T: Clone>(video: &str, get: impl Fn(&Cache) -> Option<T>) -> Option<T> {
    let key = file_key(video);
    let mut c = CACHE.lock();
    if c.video != video || c.key != key {
        *c = Cache { video: video.to_string(), key, ..Default::default() };
    }
    get(&c)
}

fn builtin_of(job: &Job, video: &str, language: &str) -> Option<Builtin> {
    if let Some(b) = cached(video, |c| c.builtin.clone()) {
        return b;
    }
    let b = read_builtin(job, video, language);
    if !job.cancelled() {
        CACHE.lock().builtin = Some(b.clone());
    }
    b
}

fn audio_of(job: &Job, video: &str, language: &str, progress: &dyn Fn(f64)) -> anyhow::Result<Reference> {
    if let Some(r) = cached(video, |c| c.audio.clone()) {
        return Ok(r);
    }
    let r = engine::listen(video, language, progress)?;
    if !job.cancelled() {
        CACHE.lock().audio = Some(r.clone());
    }
    Ok(r)
}

/// How clearly these lines, as they are timed now, stand out in the video's sound (5 and more: no doubt).
pub fn clarity(job: &Job, video: &str, spans: &[(i64, i64)]) -> Option<f64> {
    let r = audio_of(job, video, &config::language(), &|_| {}).ok()?;
    let f = Scorer::new(&r).search(spans, 15_000).near;
    tracing::info!("a part of {} lines: clarity {:.1} at {:+} ms", spans.len(), f.clarity, f.shift);
    // a clear match somewhere else isn't one here
    Some(if f.shift.abs() <= 1500 && f.ratio == 1.0 { f.clarity } else { f.clarity.min(DOUBTFUL - 0.5) })
}

/// Clear enough, for lines that are about in place already.
pub const CLEAR: f64 = CLEAR_NEAR;

/// Sync one subtitle file in place. Returns (ok, short description); ok is false when the subtitle doesn't fit the
/// video or couldn't be handled (the file is unchanged then). The verdict is in the job note "_verdict".
pub fn sync(job: &Job, video: &str, sub: &Path, lo: f64, hi: f64, force_deep: bool) -> (bool, String) {
    // known already that it can't be done for this video: the quick check, then, for this subtitle too
    let force_deep = force_deep && job.noted("_deep_unavailable") != true;
    let name = name_of(sub);
    let t0 = Instant::now();
    job.note("_transform", Value::Null);
    job.note("_verdict", Value::Null);
    if config::flag("keep_backups") {
        let bak = PathBuf::from(format!("{}.bak", sub.to_string_lossy()));
        if !bak.exists() && std::fs::copy(sub, &bak).is_ok() {
            job.say(format!("Backed up original to {}", name_of(&bak)));
        }
    }
    let file = match subs::read_file(sub) {
        Ok(f) if !f.spans().is_empty() => f,
        Ok(_) => {
            report(job, Verdict::Wrong, 0.0);
            return (false, "the subtitle file has no lines".into());
        }
        Err(e) => return (false, format!("couldn't read the subtitle ({e})")),
    };
    let language = config::language();
    let mid = lo + (hi - lo) * 0.3;
    let max_ms = max_offset_ms();
    let spans = file.spans();
    let n = spans.len();
    let piled = file.overlaps();
    // (a few overlaps are normal: two people talking, a sign during a line)
    let scrambled = file.format == Format::Srt && piled > (n / 4).max(5);

    // ---- 1. a built-in subtitle of this very video: by far the strongest evidence
    job.set(Some("Syncing"), Some(lo), Some(format!("Syncing {name}…")));
    let builtin = builtin_of(job, video, &language);
    if job.cancelled() {
        return (false, "Cancelled".into());
    }
    let mut plan: Option<Plan> = None;
    let mut other_words = false; // the built-in subtitle says something else entirely
    if let Some(b) = &builtin {
        job.say(format!("Comparing with the built-in {} subtitle ({} lines)", b.stream.lang, b.spans.len()));
        let mut p = against_builtin(&file, &b.spans, max_ms);
        if (p.verdict != Verdict::Good || scrambled) && b.mine && !b.cues.is_empty() {
            match by_words(&file, &b.cues, scrambled) {
                Ok(w) => p = w,
                Err(share) => other_words = share < 0.15 && p.verdict == Verdict::Wrong,
            }
        }
        // a built-in subtitle in another language splits its lines differently, so only a good fit counts
        if p.verdict == Verdict::Good || b.mine {
            plan = Some(p);
        }
    }
    let good = |p: &Option<Plan>| p.as_ref().map(|p| p.verdict == Verdict::Good).unwrap_or(false);
    let sure = good(&plan) && !(scrambled && plan.as_ref().map(|p| p.change != Change::Piecewise).unwrap_or(false));

    // ---- 2. the audio
    let mut heard = None;
    if !sure && plan.is_none() && !force_deep && !scrambled {
        let which = engine::pick_audio(video, &language, engine::Purpose::Timing);
        job.set(Some("Syncing"), Some(lo), Some(format!("Syncing {name} against the audio ({})…", which.desc)));
        match audio_of(job, video, &language, &|f| job.progress(lo + (mid - lo) * f)) {
            _ if job.cancelled() => return (false, "Cancelled".into()),
            Ok(mut r) => {
                let foreign = !which.lang.is_empty() && !lang_matches(&which.lang, &language);
                let mut p = against_audio(&file, &r, foreign, max_ms);
                // which sound is the original was a guess: before anything is called wrong, the other one is asked too
                if let (Some(n), true) = (which.other, p.verdict != Verdict::Good) {
                    let other = cached(video, |c| c.other.clone()).or_else(|| {
                        let o = engine::audio_track(video, n).and_then(|a| engine::listen_pick(video, &a, &|_| {}).ok())?;
                        if !job.cancelled() {
                            CACHE.lock().other = Some(o.clone());
                        }
                        Some(o)
                    });
                    if job.cancelled() {
                        return (false, "Cancelled".into());
                    }
                    if let Some(o) = other {
                        let q = against_audio(&file, &o, foreign, max_ms);
                        if q.verdict == Verdict::Good || p.verdict == Verdict::Wrong && q.verdict == Verdict::Uncertain {
                            (p, r) = (q, o);
                        }
                    }
                }
                let (before, after) = (engine::match_pct(&r.on, &spans), engine::match_pct(&r.on, &p.file.spans()));
                p.why += &if p.change == Change::None { format!(" (speech match {before:.0}%)") } else { format!(" (speech match {before:.0}% → {after:.0}%)") };
                heard = Some((before, after));
                plan = Some(p);
            }
            Err(e) => {
                report(job, Verdict::Uncertain, 0.0);
                return (false, format!("sync failed — {e} (left unchanged)"));
            }
        }
    }
    job.progress(mid);

    // ---- 3. Deep sync, when asked for or when the above isn't sure (not when it's plainly another episode's text)
    if !good(&plan) || scrambled && !sure {
        let wanted = force_deep || config::flag("deep_sync");
        if other_words {
            job.say(format!("{name} says something else than the built-in subtitle — no need for Deep sync"));
        } else if wanted && job.noted("_deep_unavailable") != true {
            job.say(if scrambled { format!("{name} is scrambled ({piled} of {n} lines overlap) — trying Deep sync…") }
                    else if force_deep { format!("Deep sync: matching every line of {name} to the dialogue…") }
                    else { "The quick sync isn't sure — trying Deep sync…".to_string() });
            let r = deep::run(job, video, sub, if force_deep { lo } else { mid }, hi);
            if job.cancelled() {
                return (false, "Cancelled".into());
            }
            match r {
                Some((true, info)) => return check_deep(job, video, sub, builtin.as_ref(), scrambled, info),
                Some(other) => return other,
                None => {
                    if force_deep && plan.is_none() && !scrambled {
                        job.say("Deep sync isn't available — using the quick sync instead");
                        return sync(job, video, sub, mid, hi, false);
                    }
                }
            }
        }
        if scrambled && !sure {
            // lines piled on top of each other: no shift can fix this file
            report(job, Verdict::Wrong, 0.0);
            let note = format!("this subtitle file is scrambled ({piled} of {n} lines overlap) — delete it and use Find + Sync to get a fresh one");
            job.say(format!("{name}: {note}"));
            return (false, note);
        }
    }
    let Some(plan) = plan else {
        report(job, Verdict::Uncertain, 0.0);
        return (false, "sync failed — nothing to compare the subtitle with (left unchanged)".into());
    };

    // ---- 4. apply and report
    let secs = t0.elapsed().as_secs();
    let mut info = match plan.change {
        Change::None => String::new(),
        Change::Linear { shift, ratio } if ratio != 1.0 => format!("shifted {:+.2}s and fixed the frame rate (×{ratio:.4}), ", shift as f64 / 1000.0),
        Change::Linear { shift, .. } => format!("shifted {:+.2}s, ", shift as f64 / 1000.0),
        Change::Piecewise => String::new(),
    };
    info += &plan.why;
    if plan.verdict == Verdict::Wrong {
        report(job, Verdict::Wrong, 0.0);
        job.set(Some("Syncing"), Some(hi), Some(format!("{name}: {info}")));
        return (false, format!("{info}; left unchanged"));
    }
    if plan.change != Change::None {
        let (kind, shift, ratio) = match plan.change { Change::Linear { shift, ratio } => ("linear", shift, ratio), _ => ("piecewise", 0, 1.0) };
        if let Err(e) = save(job, sub, &plan.file.write(&|i| plan.file.format != Format::Srt || plan.file.cues[i].end > 0), kind, shift, ratio) {
            report(job, Verdict::Uncertain, 0.0);
            return (false, format!("sync failed — {e}"));
        }
        STATS.synced(if kind == "linear" { Some(shift as f64 / 1000.0) } else { None }, secs, heard.map(|h| h.0), heard.map(|h| h.1), plan.verdict != Verdict::Good);
    }
    report(job, plan.verdict, plan.confidence);
    if plan.verdict != Verdict::Good {
        info += " ⚠ not sure — check it";
    }
    let how = if plan.change == Change::None { "checked" } else { "synced" };
    job.set(Some("Syncing"), Some(hi), Some(if plan.change == Change::None { format!("{name}: {info}") } else { format!("Synced {name}: {info} in {secs}s") }));
    HISTORY.record(video, &job.item_id, &job.title, Some(sub), how, &info);
    (true, info)
}

/// Deep sync's result has to agree with the built-in subtitle too, when there is one in the same language.
fn check_deep(job: &Job, video: &str, sub: &Path, builtin: Option<&Builtin>, scrambled: bool, info: String) -> (bool, String) {
    // in a scrambled file the lines that weren't heard can only be guessed from their neighbours
    let heard = job.noted("_deep_heard").as_f64().unwrap_or(0.0);
    if scrambled && heard < 70.0 && job.noted("_verdict") != "uncertain" {
        report(job, Verdict::Uncertain, heard);
        return (true, format!("{info} ⚠ the file was scrambled and the other lines are placed by guess — check it"));
    }
    // its lines are said in this video, but are they all there?
    let spans = subs::read_file(sub).map(|f| f.spans()).unwrap_or_default();
    if let Some(why) = engine::duration(video).and_then(|d| incomplete(&spans, (d * 1000.0) as i64, None)) {
        report(job, Verdict::Uncertain, heard);
        return (true, format!("{info} ⚠ but {why} — check it"));
    }
    let Some(b) = builtin.filter(|b| b.mine) else { return (true, info) };
    let score = subs::read_file(sub).map(|f| engine::starts_together(&f.spans(), &b.spans)).unwrap_or(0.0);
    if score >= DISAGREES {
        return (true, info);
    }
    report(job, Verdict::Uncertain, score);
    (true, format!("{info} ⚠ but only {score:.0}% of the lines start together with the built-in subtitle's — check it"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Lines with irregular lengths and gaps, different for every seed.
    fn episode(seed: u64, n: usize) -> Spans {
        let mut x = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
        let mut rnd = |m: u64| { x ^= x << 13; x ^= x >> 7; x ^= x << 17; (x % m) as i64 };
        let mut t = 3000;
        (0..n).map(|_| {
            let (s, d) = (t, 800 + rnd(2800));
            t += d + 80 + if rnd(6) == 0 { rnd(15_000) } else { rnd(1500) };
            (s, s + d)
        }).collect()
    }

    fn file(spans: &[(i64, i64)]) -> SubFile {
        let t: String = spans.iter().enumerate().map(|(i, s)| format!("{}\n{} --> {}\nline {i}\n\n", i + 1, subs::fmt_srt(s.0), subs::fmt_srt(s.1))).collect();
        SubFile::parse(&t, "srt")
    }

    fn at(spans: &[(i64, i64)], shift: i64, ratio: f64) -> Spans {
        spans.iter().map(|s| ((s.0 as f64 * ratio) as i64 + shift, (s.1 as f64 * ratio) as i64 + shift)).collect()
    }

    #[test]
    fn builtin_fixes_shift_and_frame_rate() {
        let real = episode(1, 350);
        for (shift, ratio) in [(0, 1.0), (7300, 1.0), (65_000, 1.0), (5450, 25.0 / 23.976), (0, 23.976 / 25.0), (2000, 24.0 / 23.976)] {
            let p = against_builtin(&file(&at(&real, shift, ratio)), &real, 180_000);
            assert_eq!(p.verdict, Verdict::Good, "{shift} {ratio}: {}", p.why);
            let off = p.file.spans().iter().zip(&real).map(|(a, b)| (a.0 - b.0).abs()).max().unwrap();
            assert!(off <= 200, "{shift} {ratio}: {off} ms off, {}", p.why);
        }
    }

    #[test]
    fn a_good_subtitle_is_not_stretched_or_moved() {
        // some lines split or timed a bit differently, but right: stays as it is
        let real = episode(2, 160);
        let near: Spans = real.iter().enumerate().filter(|(i, _)| i % 11 != 0).map(|(i, s)| (s.0 + (i as i64 * 37) % 90 - 45, s.1 + 120)).collect();
        let p = against_builtin(&file(&near), &real, 180_000);
        assert_eq!((p.verdict, p.change), (Verdict::Good, Change::None), "{}", p.why);
    }

    #[test]
    fn other_episodes_do_not_fit() {
        for seed in 10..22 {
            let p = against_builtin(&file(&episode(seed, 340)), &episode(1, 350), 180_000);
            assert_eq!((p.verdict, p.change), (Verdict::Wrong, Change::None), "{}", p.why);
        }
    }

    #[test]
    fn ad_break_against_builtin() {
        let real = episode(3, 300);
        let cut: Spans = real.iter().enumerate().map(|(i, s)| if i >= 120 { (s.0 + 30_000, s.1 + 30_000) } else { *s }).collect();
        let p = against_builtin(&file(&cut), &real, 180_000);
        assert_eq!((p.verdict, p.change), (Verdict::Good, Change::Piecewise), "{}", p.why);
        let ok = p.file.spans().iter().zip(&real).filter(|(a, b)| (a.0 - b.0).abs() <= 150).count();
        assert!(ok >= 297, "{ok}/300");
    }

    #[test]
    fn few_lines_and_half_subtitles_are_never_good() {
        let real = episode(4, 350);
        let two = against_builtin(&file(&real[100..102]), &real, 180_000);
        assert_ne!(two.verdict, Verdict::Good, "{}", two.why);
        let half = against_builtin(&file(&real[..150]), &real, 180_000);
        assert_ne!(half.verdict, Verdict::Good, "{}", half.why);
        let r = Reference::from_track(engine::track_from_cues(&real.iter().map(|&(start, end)| subs::Cue { start, end, text: "x".into() }).collect::<Vec<_>>(), 0));
        for few in [&real[100..101], &real[100..102], &real[100..112]] {
            let p = against_audio(&file(few), &r, false, 180_000);
            assert_eq!((p.verdict, p.change), (Verdict::Uncertain, Change::None), "{}", p.why);
        }
    }

    #[test]
    fn packet_lists() {
        // one packet per display set, as usual; the clear-screen sets are small
        let usual: String = (0..30).map(|i| format!("pts_time={}.5|dts_time=N/A|duration_time=N/A|size=9000\npts_time={}.25|size=30\n", i * 4, i * 4 + 2)).collect();
        let v = spans_from_packets(&format!("{usual}start_time=-0.015\n"));
        assert_eq!((v.len(), v[1]), (30, (4500, 6250)));
        // a packet per segment, no pts (only dts), clock starting at 10 s, extra fields
        let split: String = (0..30).flat_map(|i| [(i * 4, 19), (i * 4, 8000), (i * 4, 13), (i * 4 + 2, 19), (i * 4 + 2, 13)])
            .map(|(t, n)| format!("pts_time=N/A|dts_time={}.000|size={n}|side_datum=x\n", t + 10)).collect();
        let v = spans_from_packets(&format!("{split}start_time=10.000000\n"));
        assert_eq!((v.len(), v[1]), (30, (4000, 6000)));
        // DVD: each has its own duration
        let dvd: String = (0..30).map(|i| format!("pts_time={}|duration_time=2.500|size=1500\n", i * 5)).collect();
        assert_eq!(spans_from_packets(&dvd)[2], (10_000, 12_500));
        assert!(spans_from_packets("").is_empty());
    }

    #[test]
    fn display_commands() {
        let seg = |ms: u32, kind: u8, body: &[u8]| {
            let mut v = b"PG".to_vec();
            v.extend((ms * 90).to_be_bytes());
            v.extend([0; 4]);
            v.push(kind);
            v.extend((body.len() as u16).to_be_bytes());
            v.extend(body);
            v
        };
        let set = |ms, state, n, picture: bool| {
            let mut v = seg(ms, 0x16, &[7, 128, 4, 56, 16, 0, 1, state, 0, 0, n]);
            if picture {
                v.extend(seg(ms, 0x15, &[0; 20]));
            }
            v.extend(seg(ms, 0x80, &[]));
            v
        };
        let mut sup = vec![];
        sup.extend(set(1000, 0x80, 1, true));
        sup.extend(set(1500, 0, 1, false)); // fade
        sup.extend(set(2000, 0x40, 1, true)); // repeat
        sup.extend(set(3000, 0, 0, false));
        sup.extend(b"junk");
        sup.extend(set(5000, 0x80, 1, true));
        sup.extend(set(6000, 0, 1, true)); // the next line without a clear in between
        sup.extend(set(7000, 0, 0, false));
        sup.extend(&set(9000, 0x80, 1, true)[..30]); // cut off
        assert_eq!(spans_from_sup(&sup), [(1000, 3000), (5000, 6000), (6000, 7000)]);
    }

    #[test]
    fn dialogue_tracks_come_first() {
        let t = |index, codec: &str, lang: &str, title: &str, forced| SubStream { index, codec: codec.into(), lang: lang.into(), title: title.into(), forced,
            kind: if codec == "ass" { "text" } else { "image" }.into(), sdh: false, commentary: false };
        let list = [t(3, "ass", "eng", "Signs & Songs", false), t(4, "ass", "ger", "", false), t(5, "hdmv_pgs_subtitle", "eng", "Full Subtitles", false),
                    t(6, "ass", "eng", "", true)];
        assert_eq!(candidates(&list, "en").iter().map(|c| c.1.index).collect::<Vec<_>>(), [5, 4, 3]);
    }

    /// Measures right and wrong subtitles on real videos: CAL_VIDEOS and CAL_SUBS are folders ("...S01E02..." pairs them).
    #[test]
    #[ignore]
    fn calibrate() {
        let list = |var: &str, ext: &str| -> Vec<(String, PathBuf)> {
            let mut v: Vec<_> = std::env::var(var).unwrap().split(':').flat_map(|d| std::fs::read_dir(d).unwrap().flatten()).map(|e| e.path())
                .filter(|p| p.extension().map(|x| x == ext).unwrap_or(false))
                .map(|p| (name_of(&p).split(" - ").take(2).collect::<Vec<_>>().join(" ").split_whitespace().rev().take(2).collect::<Vec<_>>().join("<"), p)).collect();
            v.sort();
            v
        };
        let videos = list("CAL_VIDEOS", "mkv");
        let mut texts: Vec<(String, SubFile)> = list("CAL_SUBS", "srt").into_iter().map(|(k, p)| (k, subs::read_file(&p).unwrap())).collect();
        for (k, p) in &videos {
            for s in PROBES.get(&p.to_string_lossy(), true).unwrap().iter().filter(|s| s.codec == "hdmv_pgs_subtitle") {
                // both ways of reading a picture track have to see the same lines
                let out = tools::command(tools::ffmpeg()).args(["-v", "error", "-copyts", "-i", &p.to_string_lossy(), "-map", &format!("0:{}", s.index), "-c", "copy", "-f", "sup", "pipe:1"]).output().unwrap();
                let (a, b) = (track_spans(&p.to_string_lossy(), s.index).unwrap(), spans_from_sup(&out.stdout));
                let far = a.iter().zip(&b).filter(|(a, b)| (a.0 - b.0).abs() > 1 || (a.1 - b.1).abs() > 1).count();
                println!("PICTURES {k}: {} lines from packets, {} from display commands, {far} differ", a.len(), b.len());
            }
            for s in PROBES.get(&p.to_string_lossy(), true).unwrap().iter().filter(|s| s.kind == "image") {
                texts.push((k.clone(), file(&track_spans(&p.to_string_lossy(), s.index).unwrap())));
            }
        }
        for (k, p) in &videos {
            let t = Instant::now();
            let r = engine::listen(&p.to_string_lossy(), "en", &|_| {}).unwrap();
            println!("== {k} (audio read in {:.1}s)", t.elapsed().as_secs_f64());
            let sc = Scorer::new(&r);
            let own: Vec<subs::Cue> = texts.iter().filter(|t| &t.0 == k).flat_map(|t| t.1.cues.clone()).collect();
            // the words of the right subtitle, one in four misheard, as speech-to-text would give them
            let mut heard: Vec<(String, f64, f64)> = own.iter().flat_map(|c| wordalign::words_of(&c.text).into_iter().map(|w| (w, c.start as f64 / 1000.0, c.end as f64 / 1000.0))).collect();
            heard.iter_mut().enumerate().filter(|(i, _)| i * 7919 % 4 == 0).for_each(|(i, w)| w.0 = format!("zz{i}"));
            for (tk, f) in texts.iter().filter(|t| t.1.cues[0].text != "line 0") {
                println!("WORDS {} {tk}: {:.0}% of lines found by their words", if tk == k { "RIGHT" } else { "OTHER" }, 100.0 * wordalign::retime(f, &heard).2.coverage);
            }
            let builtin = texts.iter().find(|t| &t.0 == k).map(|t| t.1.spans());
            for (tk, f) in &texts {
                let mut cases = vec![("as it is".to_string(), f.clone())];
                if tk == k {
                    for (s, q) in [(-7300, 1.0), (65_000, 1.0), (-150_000, 1.0), (5450, 25.0 / 23.976), (0, 23.976 / 25.0), (0, 24.0 / 23.976)] {
                        cases.push((format!("{:+.1}s x{q:.4}", s as f64 / 1000.0), moved(f, s, q)));
                    }
                    let n = f.spans().len();
                    let cut: Vec<i64> = (0..n).map(|i| if i < n * 2 / 5 { 0 } else { 25_000 }).collect();
                    cases.push(("25 s break".into(), engine::apply_split(f, &cut)));
                }
                for (what, g) in cases {
                    let t = Instant::now();
                    let s = sc.search(&g.spans(), 180_000);
                    let p = against_audio(&g, &r, false, 180_000);
                    let took = t.elapsed().as_secs_f64();
                    let off = if tk == k { let mut d: Vec<i64> = p.file.spans().iter().zip(f.spans()).map(|(a, b)| (a.0 - b.0).abs()).collect(); d.sort(); format!("{} ms off", d[d.len() * 9 / 10]) } else { String::new() };
                    let b = builtin.as_ref().map(|b| against_builtin(&g, b, 180_000));
                    println!("{} {tk:14} {what:18} audio {:9} now {:4.1} near {:4.1} far {:4.1} stretched {:4.1} {:?} {off} | built-in {} | {took:.1}s", if tk == k { "RIGHT" } else { "OTHER" },
                             p.verdict.name(), s.now, s.near.clarity, s.far.clarity, s.stretched.clarity, p.change, b.map(|b| format!("{} {:.0} {:?}", b.verdict.name(), b.confidence, b.change)).unwrap_or_default());
                }
            }
        }
    }
}
