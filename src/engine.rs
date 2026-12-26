//! The quick-sync engine.
//!
//! * A "reference" is a 0/1 track at 100 samples per second: when someone is speaking (voice detection on the
//!   audio) or when a built-in subtitle is on screen (exact timing, used when the video has one).
//! * Single shift: the subtitle is tried at every position within ±max offset, also with the common frame-rate
//!   mix-ups (23.976 / 24 / 25 fps).
//! * Section by section: the best few shifts, one per stretch of lines, for a subtitle made for a different cut.
//! * Speech match: the share of subtitle on-screen time that lands on the reference (100% = all of it). It is only
//!   shown to people: a wrong subtitle easily reaches 60-90% by chance.
//! * Clarity (what decisions are based on): how far the best position stands out from all other positions, in
//!   standard deviations, after slow changes (songs, quiet scenes) are filtered out. Measured on 10 videos with 12
//!   subtitles (and those reversed in time), 230 wrong pairs: wrong ones reach 4.8 at most, right ones 5.4-12.5.
use anyhow::{anyhow, bail, Result};
use std::io::Read;
use std::process::Stdio;

use crate::probe::AudioStream;
use crate::subs::{Cue, SubFile};
use crate::tools;

pub const RATE: i64 = 100; // samples per second
const MS: i64 = 1000 / RATE;

#[derive(Clone, Copy, PartialEq)]
pub enum Purpose {
    /// when people speak (quick sync): the ORIGINAL soundtrack, because subtitles are timed to it — for anime or
    /// foreign films that's the Japanese/French/... track even when there is an English dub
    Timing,
    /// what people say (Deep sync): a track in the subtitle's language
    Words,
}

#[derive(Default)]
pub struct AudioPick {
    /// the track's number among the sound tracks
    pub n: usize,
    pub args: Vec<String>,
    pub desc: String,
    /// language of the chosen track ("" if untagged)
    pub lang: String,
    /// language of the original (default) track
    pub original: String,
    /// the chosen track is a dub (not the original soundtrack)
    pub dub: bool,
    /// there is no track in the subtitle's language (all tracks are tagged with other languages)
    pub none_in_language: bool,
    /// the main sound is another language, and the one in yours is taken for the original without the file saying so
    pub guessed: bool,
    /// the track that plays first, when another one was taken for the original: it could be the original after all
    pub other: Option<usize>,
}

impl AudioPick {
    fn take(&mut self, stream: &serde_json::Value, a: &AudioStream) {
        self.n = a.n;
        // keep the video's clock: sound that starts late, or has a hole in it, is filled up with silence
        let mut filter = "aresample=async=1:first_pts=0".to_string();
        self.lang = a.lang.clone();
        let layout = stream["channel_layout"].as_str().unwrap_or("").to_lowercase();
        self.desc = format!("audio track {}{}", a.n + 1, if a.lang.is_empty() { String::new() } else { format!(" ({})", a.lang) });
        if a.channels >= 3 && (layout.contains("5.1") || layout.contains("7.1") || layout.contains("6.1") || layout.contains("3.0") || layout.contains("4.0") || layout.is_empty() && a.channels >= 6) {
            filter = format!("pan=mono|c0=FC,{filter}");
            self.desc += ", center (dialogue) channel";
        }
        self.args = vec!["-map".into(), format!("0:a:{}", a.n), "-af".into(), filter];
    }

    /// Only the center channel is used.
    pub fn center(&self) -> bool {
        self.args.iter().any(|a| a.contains("c0=FC"))
    }

    /// The same track with all its channels mixed.
    pub fn all_channels(&self) -> Vec<String> {
        self.args.iter().map(|a| a.replace("pan=mono|c0=FC,", "")).collect()
    }
}

/// The languages of films and series that are mostly watched in the original with subtitles: when one of these is a
/// file's main sound, it is the original. Any other main sound next to one in your language is taken for a dub:
/// release groups put their own country's dub first (a Spanish "dual audio" release of an American cartoon).
const ORIGINALS: &[&str] = &["ja", "ko", "zh", "th"];

/// Which audio to listen to: commentary and audio-description tracks are skipped; on surround tracks only the
/// center channel is used, where nearly all dialogue is (music and effects in the other channels drown it).
pub fn pick_audio(video: &str, language: &str, purpose: Purpose) -> AudioPick {
    match crate::probe::ffprobe(video) {
        Ok(info) => pick_from(&info, language, purpose),
        Err(_) => AudioPick { args: vec!["-map".into(), "0:a:0".into()], desc: "first audio track".into(), ..Default::default() },
    }
}

/// The same, from what ffprobe says about the file.
pub fn pick_from(info: &serde_json::Value, language: &str, purpose: Purpose) -> AudioPick {
    let mut pick = AudioPick { args: vec!["-map".into(), "0:a:0".into()], desc: "first audio track".into(), ..Default::default() };
    let audio: Vec<&serde_json::Value> = info["streams"].as_array().into_iter().flatten().filter(|s| s["codec_type"] == "audio").collect();
    let list = crate::probe::audio_streams(info);
    if audio.is_empty() {
        return pick;
    }
    let mine = |a: &AudioStream| !a.lang.is_empty() && crate::library::lang_matches(&a.lang, language);
    let mut usable: Vec<&AudioStream> = list.iter().filter(|a| !a.extra).collect();
    if usable.is_empty() {
        usable = list.iter().collect();
    }
    let flag = |a: &AudioStream, k: &str| audio[a.n]["disposition"][k] == 1;
    // the original soundtrack: the one the file says is, else the one marked default (unless it's marked as a dub), else the first
    let said = usable.iter().find(|a| flag(a, "original") && !a.lang.is_empty());
    let mut orig: &AudioStream = said.or(usable.iter().find(|a| a.default && !flag(a, "dub"))).or(usable.iter().find(|a| !flag(a, "dub"))).unwrap_or(&usable[0]);
    let plays = orig.n;
    let key = |a: &AudioStream| crate::library::lang_key(&a.lang);
    // a Japanese track among only a few languages is the original, whichever one plays first: English releases of anime
    // put their dub first. (A cartoon dubbed into many languages has a Japanese one as well.)
    let languages: std::collections::HashSet<String> = usable.iter().filter(|a| !a.lang.is_empty()).map(|a| crate::library::lang_key(&a.lang)).collect();
    if let (true, Some(ja)) = (said.is_none() && languages.len() <= 3, usable.iter().find(|a| crate::library::lang_key(&a.lang) == "ja" && !flag(a, "dub"))) {
        orig = ja;
    }
    // for subtitles in another language than English: an English track is the original far more often than not, and the
    // one in your language is its dub, whichever plays first
    if said.is_none() && language != "en" && !ORIGINALS.contains(&key(orig).as_str()) {
        if let Some(en) = usable.iter().find(|a| key(a) == "en" && !flag(a, "dub")) {
            orig = en;
        }
    }
    let known = said.is_some() || key(orig) == "en" || orig.lang.is_empty() || mine(orig) || ORIGINALS.contains(&crate::library::lang_key(&orig.lang).as_str());
    if let (false, Some(m)) = (known, usable.iter().find(|a| mine(a))) {
        orig = m;
        pick.guessed = true;
    }
    pick.other = (said.is_none() && plays != orig.n).then_some(plays);
    pick.original = orig.lang.clone();
    let best: &AudioStream = match purpose {
        Purpose::Timing => orig,
        Purpose::Words => {
            let hit = if mine(orig) { Some(orig) } else { usable.iter().find(|a| mine(a)).copied() };
            pick.none_in_language = hit.is_none() && usable.iter().all(|a| !a.lang.is_empty());
            hit.unwrap_or(orig)
        }
    };
    pick.dub = best.n != orig.n && !pick.original.is_empty() && !crate::library::lang_matches(&pick.original, language);
    pick.take(audio[best.n], best);
    pick
}

/// One certain sound track (its number among the sound tracks).
pub fn audio_track(video: &str, n: usize) -> Option<AudioPick> {
    let info = crate::probe::ffprobe(video).ok()?;
    let a = crate::probe::audio_streams(&info).into_iter().nth(n)?;
    let mut pick = AudioPick::default();
    pick.take(info["streams"].as_array()?.iter().filter(|s| s["codec_type"] == "audio").nth(n)?, &a);
    Some(pick)
}

/// What a subtitle is timed against.
#[derive(Clone)]
pub struct Reference {
    /// 0/1 per 10 ms: someone speaks / the built-in subtitle is on screen
    pub on: Vec<u8>,
    /// the same, graded (how sure the voice detection is), for finding the position
    level: Vec<f32>,
}

impl Reference {
    pub fn from_track(on: Vec<u8>) -> Reference {
        Reference { level: on.iter().map(|&x| x as f32).collect(), on }
    }

    pub fn from_cues(cues: &[Cue]) -> Reference {
        Self::from_track(track_from_cues(cues, 0))
    }

    /// Length in ms.
    pub fn len_ms(&self) -> i64 {
        self.on.len() as i64 * MS
    }
}

/// Speech track (0/1) of the video's dialogue audio. `progress(0..=1)` is called as it reads.
pub fn speech(video: &str, language: &str, progress: &dyn Fn(f64)) -> Result<Vec<u8>> {
    listen(video, language, progress).map(|r| r.on)
}

/// Listen to the video's dialogue audio: when does someone speak?
pub fn listen(video: &str, language: &str, progress: &dyn Fn(f64)) -> Result<Reference> {
    listen_pick(video, &pick_audio(video, language, Purpose::Timing), progress)
}

pub fn listen_pick(video: &str, pick: &AudioPick, progress: &dyn Fn(f64)) -> Result<Reference> {
    let r = listen_to(video, &pick.args, progress)?;
    // some videos are labelled 5.1 but keep the dialogue elsewhere: an empty center channel says nothing
    if pick.center() && r.on.iter().filter(|&&x| x > 0).count() * 50 < r.on.len() {
        return listen_to(video, &pick.all_channels(), progress);
    }
    Ok(r)
}

fn listen_to(video: &str, audio: &[String], progress: &dyn Fn(f64)) -> Result<Reference> {
    use webrtc_vad::{SampleRate::Rate16kHz, Vad, VadMode};
    let duration = duration(video).unwrap_or(0.0);
    let mut child = tools::command(tools::ffmpeg())
        .args(["-nostdin", "-v", "error", "-i", video])
        .args(audio)
        .args(["-vn", "-ac", "1", "-ar", "16000", "-f", "s16le", "pipe:1"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| anyhow!("can't run ffmpeg ({e})"))?;
    let pid = child.id();
    tools::track(pid);
    // read the messages on the side: a damaged file can produce more than the pipe holds, which would stall ffmpeg
    let messages = child.stderr.take().map(|mut e| std::thread::spawn(move || {
        let mut b = vec![];
        let _ = e.read_to_end(&mut b);
        String::from_utf8_lossy(&b).trim().lines().last().unwrap_or("").chars().take(200).collect::<String>()
    }));
    let mut out = child.stdout.take().unwrap();
    let mut vads: Vec<Vad> = [VadMode::Quality, VadMode::LowBitrate, VadMode::Aggressive, VadMode::VeryAggressive]
        .into_iter().map(|m| Vad::new_with_rate_and_mode(Rate16kHz, m)).collect();
    let cap = (duration.clamp(0.0, 86_400.0) * RATE as f64) as usize + 16;
    let mut on = Vec::with_capacity(cap);
    let mut level = Vec::with_capacity(cap);
    let mut buf = vec![0u8; 320 * 200];
    let mut carry: Vec<u8> = vec![];
    let mut frame = [0i16; 160];
    let read = loop {
        let n = match out.read(&mut buf) {
            Ok(0) => break Ok(()),
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => break Err(e),
        };
        carry.extend_from_slice(&buf[..n]);
        let whole = carry.len() / 320 * 320;
        for chunk in carry[..whole].chunks_exact(320) {
            for (i, s) in chunk.chunks_exact(2).enumerate() {
                frame[i] = i16::from_le_bytes([s[0], s[1]]);
            }
            // four strictness levels; the strictest counts three times
            let votes: Vec<u8> = vads.iter_mut().map(|v| v.is_voice_segment(&frame).unwrap_or(false) as u8).collect();
            on.push(votes[3]);
            level.push((votes[0] + votes[1] + votes[2] + 3 * votes[3]) as f32);
        }
        carry.drain(..whole);
        if duration > 0.0 && on.len() % 3000 < 200 {
            progress((on.len() as f64 / RATE as f64 / duration).min(1.0));
        }
    };
    if read.is_err() {
        let _ = child.kill();
    }
    let status = child.wait()?;
    tools::untrack(pid);
    let err = messages.and_then(|m| m.join().ok()).unwrap_or_default();
    read?;
    let why = |other: &str| if err.is_empty() { other.to_string() } else { err.clone() };
    if on.len() < 3 * RATE as usize {
        bail!("couldn't read the audio ({})", why(if status.success() { "no audio track?" } else { "ffmpeg failed" }));
    }
    let heard = on.len() as f64 / RATE as f64;
    if !status.success() && heard < 0.9 * duration {
        bail!("the audio could only be read up to {:.0} of {:.0} minutes ({})", heard / 60.0, duration / 60.0, why("ffmpeg failed"));
    }
    Ok(Reference { on, level })
}

pub fn duration(video: &str) -> Option<f64> {
    let o = tools::command(tools::ffprobe())
        .args(["-v", "error", "-show_entries", "format=duration", "-of", "csv=p=0", video])
        .output()
        .ok()?;
    String::from_utf8_lossy(&o.stdout).trim().parse().ok()
}

/// Reference track from subtitle cues (a built-in subtitle).
pub fn track_from_cues(cues: &[Cue], len_hint: usize) -> Vec<u8> {
    let end = cues.iter().map(|c| c.end).max().unwrap_or(0) / MS + 1;
    let mut t = vec![0u8; len_hint.max(end as usize)];
    for c in cues.iter().filter(|c| !c.text.trim().is_empty()) {
        let (a, b) = ((c.start / MS).max(0) as usize, (c.end / MS).max(0) as usize);
        let lim = b.min(t.len());
        for x in t.iter_mut().take(lim).skip(a) {
            *x = 1;
        }
    }
    t
}

/// % of subtitle on-screen time (excluding .ass comments and empty lines) that lands on the reference.
pub fn match_pct(reference: &[u8], spans: &[(i64, i64)]) -> f64 {
    let (mut on, mut hit) = (0u64, 0u64);
    for &(s, e) in spans {
        for i in (s / MS).max(0)..(e / MS).max(0) {
            on += 1;
            if reference.get(i as usize).copied().unwrap_or(0) > 0 {
                hit += 1;
            }
        }
    }
    if on == 0 { 0.0 } else { (1000.0 * hit as f64 / on as f64).round() / 10.0 }
}

// ------------------------------------------------------------------------------------------ finding the position

/// frame-rate mix-ups that happen (23.976 / 24 / 25 fps)
const RATIOS: [f64; 6] = [23.976 / 24.0, 24.0 / 23.976, 25.0 / 23.976, 23.976 / 25.0, 25.0 / 24.0, 24.0 / 25.0];
const STEP: i64 = 4; // positions are tried every 40 ms, then refined to 10 ms
const SECTION_STEP: i64 = 5;
/// positions this far apart are always looked at, whatever the largest allowed shift: they show what chance gives
const WINDOW: i64 = 180 * RATE;
/// a frame-rate change has to stand out this much more than the plain shift (it is one of many tries)
const RATIO_FACTOR: f64 = 1.2;

/// One position of the subtitle and how clearly it stands out.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Fit {
    pub shift: i64, // ms
    pub ratio: f64,
    pub clarity: f64,
}

/// A stretch of lines that shares one shift (`lines` counts them in order of time).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Section {
    pub lines: usize,
    pub shift: i64,
    pub clarity: f64,
    pub share: f64,
}

/// Everything the position search found for one subtitle.
#[derive(Clone, Debug)]
pub struct Search {
    /// clarity of the subtitle exactly as it is
    pub now: f64,
    /// best position close by (±15 s, no frame-rate change)
    pub near: Fit,
    /// best position anywhere, no frame-rate change
    pub far: Fit,
    /// best position with a frame-rate change
    pub stretched: Fit,
}

/// Prepared reference: slow changes and jitter filtered out, summed up, so the score of any line at any
/// position is one subtraction.
pub struct Scorer {
    sum: Vec<f64>,
}

/// Mean over ±half samples, mirrored at the ends.
fn box_mean(x: &[f64], half: usize) -> Vec<f64> {
    let n = x.len();
    let half = half.min(n.saturating_sub(1));
    let mut sum = Vec::with_capacity(n + 2 * half + 1);
    sum.push(0.0);
    let mut t = 0.0;
    for v in x[..half].iter().rev().chain(x.iter()).chain(x[n - half..].iter().rev()) {
        t += v;
        sum.push(t);
    }
    (0..n).map(|i| (sum[i + 2 * half + 1] - sum[i]) / (2 * half + 1) as f64).collect()
}

/// Keep changes between about 0.1 s and 30 s.
fn band(x: &[f64]) -> Vec<f64> {
    if x.is_empty() {
        return vec![];
    }
    let slow = box_mean(x, 1500);
    // three passes of a small box come close to a 0.1 s bell curve
    let fast = box_mean(&box_mean(&box_mean(x, 10), 10), 10);
    fast.iter().zip(&slow).map(|(f, s)| f - s).collect()
}

impl Scorer {
    pub fn new(r: &Reference) -> Scorer {
        let x: Vec<f64> = r.level.iter().map(|&v| v as f64).collect();
        let mut sum = vec![0.0];
        let mut t = 0.0;
        for v in band(&band(&x)) {
            t += v;
            sum.push(t);
        }
        Scorer { sum }
    }

    fn len(&self) -> i64 {
        self.sum.len() as i64 - 1
    }

    fn line(&self, s: i64, e: i64, lag: i64) -> f64 {
        let n = self.len();
        self.sum[(e + lag).clamp(0, n) as usize] - self.sum[(s + lag).clamp(0, n) as usize]
    }

    fn total(&self, lines: &[(i64, i64)], lag: i64) -> f64 {
        lines.iter().map(|&(s, e)| self.line(s, e, lag)).sum()
    }

    /// Scores of the whole subtitle at every position in ±reach, and their spread away from the best one.
    fn curve(&self, lines: &[(i64, i64)], reach: i64) -> (Vec<(i64, f64)>, f64) {
        let k = reach / STEP;
        let c: Vec<(i64, f64)> = (-k..=k).map(|i| (i * STEP, self.total(lines, i * STEP))).collect();
        let top = c.iter().fold((0, f64::MIN), |b, x| if x.1 > b.1 { *x } else { b }).0;
        (c.clone(), spread(c.iter().filter(|x| (x.0 - top).abs() > 150).map(|x| x.1)))
    }

    fn refine(&self, lines: &[(i64, i64)], at: i64) -> (i64, f64) {
        (at - STEP..=at + STEP).map(|l| (l, self.total(lines, l))).fold((at, f64::MIN), |b, x| if x.1 > b.1 { x } else { b })
    }

    /// Look for the subtitle's position within ±max_offset ms.
    pub fn search(&self, spans: &[(i64, i64)], max_offset_ms: i64) -> Search {
        let max = (max_offset_ms / MS).max(1);
        let reach = max.max(WINDOW);
        let best = |lines: &[(i64, i64)], c: &[(i64, f64)], sd: f64, lim: i64, ratio: f64| {
            let b = c.iter().filter(|x| x.0.abs() <= lim).fold((0, f64::MIN), |b, x| if x.1 > b.1 { *x } else { b });
            let (lag, v) = self.refine(lines, b.0);
            Fit { shift: lag * MS, ratio, clarity: v / sd }
        };
        let lines = samples(spans, 1.0);
        let (c, sd) = self.curve(&lines, reach);
        let near = best(&lines, &c, sd, max.min(15 * RATE), 1.0);
        let far = best(&lines, &c, sd, max, 1.0);
        let stretched = RATIOS.iter().map(|&r| {
            let l = samples(spans, r);
            let (c, sd) = self.curve(&l, reach);
            best(&l, &c, sd, max, r)
        }).fold(Fit { shift: 0, ratio: 1.0, clarity: f64::MIN }, |b, f| if f.clarity > b.clarity { f } else { b });
        Search { now: self.total(&lines, 0) / sd, near, far, stretched }
    }

    /// The best few shifts, one per stretch of lines, in order of time. Lines never pass each other, and every
    /// stretch has to stand out by itself (`min_clarity`, `min_share` of the subtitle); others join a neighbour.
    /// None if there is nothing to split (or far too many lines).
    pub fn sections(&self, spans: &[(i64, i64)], max_offset_ms: i64, min_clarity: f64, min_share: f64) -> Option<Vec<Section>> {
        let lines = samples(spans, 1.0);
        if lines.len() < 2 || lines.len() > 8000 {
            return None;
        }
        let k = (max_offset_ms / MS).clamp(SECTION_STEP, 300 * RATE) / SECTION_STEP;
        let lags: Vec<i64> = (-k..=k).map(|i| i * SECTION_STEP).collect();
        let m = lags.len();
        let (_, sd) = self.curve(&lines, WINDOW.max(k * SECTION_STEP));
        // best path: each line keeps the shift of the one before it, or jumps (at a price) to one where it
        // doesn't start before the previous line ends
        let price = sd;
        let outside = 0.15 * sd; // a line that would fall outside the video
        let mut score = vec![0.0f64; m];
        let mut from: Vec<u16> = vec![u16::MAX; lines.len() * m];
        let mut weight = Vec::with_capacity(lines.len());
        for (i, &(s, e)) in lines.iter().enumerate() {
            if i > 0 {
                let gap = (s - lines[i - 1].1 + 3 * SECTION_STEP * 2).div_euclid(SECTION_STEP);
                let mut top: Vec<u16> = Vec::with_capacity(m);
                let mut b = 0usize;
                for (j, v) in score.iter().enumerate() {
                    if *v > score[b] {
                        b = j;
                    }
                    top.push(b as u16);
                }
                let mut next = score.clone();
                for (j, n) in next.iter_mut().enumerate() {
                    let lim = j as i64 + gap;
                    if lim < 0 {
                        continue;
                    }
                    let t = top[(lim as usize).min(m - 1)];
                    if score[t as usize] - price > *n {
                        *n = score[t as usize] - price;
                        from[i * m + j] = t;
                    }
                }
                score = next;
            }
            let (mut sum, mut sq, mut cnt) = (0.0, 0.0, 0.0f64);
            for (j, &l) in lags.iter().enumerate() {
                let v = self.line(s, e, l);
                if s + l < -200 || e + l > self.len() + 200 {
                    score[j] -= outside;
                } else {
                    sum += v;
                    sq += v * v;
                    cnt += 1.0;
                }
                score[j] += v;
            }
            let c = cnt.max(1.0);
            weight.push((sq / c - (sum / c).powi(2)).max(0.0));
        }
        let mut at = (0..m).fold(0, |b, j| if score[j] > score[b] { j } else { b });
        let mut path = vec![0i64; lines.len()];
        for i in (0..lines.len()).rev() {
            path[i] = lags[at];
            let f = from[i * m + at];
            if f != u16::MAX {
                at = f as usize;
            }
        }
        // stretches, weakest first joined to the neighbour that suits them better
        let total: f64 = weight.iter().sum::<f64>().max(1e-9);
        let mut secs: Vec<(usize, usize, i64)> = vec![];
        for (i, &l) in path.iter().enumerate() {
            match secs.last_mut() {
                Some(x) if (x.2 - l).abs() <= 30 => x.1 = i + 1,
                _ => secs.push((i, i + 1, l)),
            }
        }
        let share = |a: usize, b: usize| weight[a..b].iter().sum::<f64>() / total;
        let sum = |a: usize, b: usize, l: i64| self.total(&lines[a..b], l);
        let clarity = |x: &(usize, usize, i64)| sum(x.0, x.1, x.2) / sd / share(x.0, x.1).max(1e-9).sqrt();
        while secs.len() > 1 {
            let (i, worst) = secs.iter().map(|x| if share(x.0, x.1) < min_share { -1.0 / share(x.0, x.1).max(1e-9) } else { clarity(x) })
                .enumerate().fold((0, f64::MAX), |b, x| if x.1 < b.1 { x } else { b });
            if worst >= min_clarity {
                break;
            }
            let (a, b, _) = secs[i];
            let j = [i.checked_sub(1), Some(i + 1).filter(|j| *j < secs.len())].into_iter().flatten()
                .max_by(|&p, &q| sum(a, b, secs[p].2).total_cmp(&sum(a, b, secs[q].2))).unwrap();
            secs[j].0 = secs[j].0.min(a);
            secs[j].1 = secs[j].1.max(b);
            secs.remove(i);
            let mut merged: Vec<(usize, usize, i64)> = vec![];
            for x in secs {
                match merged.last_mut() {
                    Some(p) if (p.2 - x.2).abs() <= 30 => p.1 = x.1,
                    _ => merged.push(x),
                }
            }
            secs = merged;
        }
        for x in secs.iter_mut() {
            x.2 = (x.2 - 20..=x.2 + 20).fold((x.2, f64::MIN), |b, l| { let v = sum(x.0, x.1, l); if v > b.1 { (l, v) } else { b } }).0;
        }
        Some(secs.iter().map(|x| Section { lines: x.1 - x.0, shift: x.2 * MS, clarity: clarity(x), share: share(x.0, x.1) }).collect())
    }
}

/// Standard deviation (never 0).
fn spread(v: impl Iterator<Item = f64> + Clone) -> f64 {
    let n = v.clone().count().max(1) as f64;
    let mean = v.clone().sum::<f64>() / n;
    (v.map(|x| (x - mean).powi(2)).sum::<f64>() / n).sqrt().max(1e-6)
}

/// Lines in samples, sorted; exact copies (layers of the same .ass line) count once.
fn samples(spans: &[(i64, i64)], ratio: f64) -> Vec<(i64, i64)> {
    let f = |t: i64| (t as f64 * ratio / MS as f64) as i64;
    let mut v: Vec<(i64, i64)> = spans.iter().map(|&(s, e)| (f(s), f(e.max(s)))).collect();
    v.sort_unstable();
    v.dedup();
    v
}

/// Best single shift (ms) within ±max_offset, trying frame-rate fixes. Returns (shift_ms, ratio).
pub fn best_shift(reference: &[u8], spans: &[(i64, i64)], max_offset_ms: i64) -> (i64, f64) {
    let s = Scorer::new(&Reference::from_track(reference.to_vec())).search(spans, max_offset_ms);
    let f = s.best();
    (f.shift, f.ratio)
}

impl Search {
    /// The position to believe in: close by unless one further off is clearly better, without a frame-rate change
    /// unless one is clearly needed.
    pub fn best(&self) -> Fit {
        let plain = if self.far.clarity > self.near.clarity + 0.8 { self.far } else { self.near };
        let s = self.stretched;
        let better = if (s.ratio - 1.0).abs() < 0.01 {
            // 23.976 against 24 fps drifts only 1.4 s in 24 minutes, so the plain shift still half fits. Measured:
            // 0.2-3.2 clearer when it's right, at most 0.2 when it isn't
            plain.clarity + 0.4
        } else {
            (plain.clarity.max(0.0) * RATIO_FACTOR).max(plain.clarity + 1.0)
        };
        if s.clarity > better { s } else { plain }
    }
}

/// Section-by-section shifts (ms, one per span).
pub fn split_shifts(reference: &[u8], spans: &[(i64, i64)]) -> Vec<i64> {
    let sc = Scorer::new(&Reference::from_track(reference.to_vec()));
    match sc.sections(spans, 180_000, 4.5, 0.05) {
        Some(s) => shifts_per_line(&s, spans),
        None => vec![sc.search(spans, 180_000).best().shift; spans.len()],
    }
}

/// The shift of each span (in the order given) for these sections.
pub fn shifts_per_line(sections: &[Section], spans: &[(i64, i64)]) -> Vec<i64> {
    // sections count lines as `samples` lists them: in order of time, exact copies once
    let key = |&(s, e): &(i64, i64)| samples(&[(s, e)], 1.0)[0];
    let order = samples(spans, 1.0);
    let mut shift = Vec::with_capacity(order.len());
    for s in sections {
        shift.extend(std::iter::repeat_n(s.shift, s.lines));
    }
    spans.iter().map(|x| order.binary_search(&key(x)).ok().and_then(|i| shift.get(i).copied()).unwrap_or(0)).collect()
}

/// Share (0-100) of lines that start together (within 0.35 s) in two subtitles of the same video, the average of
/// both directions. Measured: 65-95 for the same episode, at most 45 for another one at its luckiest position.
pub fn starts_together(a: &[(i64, i64)], b: &[(i64, i64)]) -> f64 {
    let starts = |x: &[(i64, i64)]| { let mut v: Vec<i64> = x.iter().map(|s| s.0).collect(); v.sort_unstable(); v.dedup(); v };
    let (a, b) = (starts(a), starts(b));
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    let part = |a: &[i64], b: &[i64]| a.iter().filter(|&&t| {
        let i = b.partition_point(|&x| x < t - 350);
        b.get(i).map(|&x| x <= t + 350).unwrap_or(false)
    }).count() as f64 / a.len() as f64;
    50.0 * (part(&a, &b) + part(&b, &a))
}

/// Apply per-cue shifts from split_shifts (which follow `spans`, i.e. visible non-empty cues) to a file.
pub fn apply_split(file: &SubFile, shifts: &[i64]) -> SubFile {
    let mut out = file.clone();
    let idx = file.spoken();
    let mut spoken: Vec<(i64, i64)> = idx.iter().enumerate().map(|(k, &i)| (file.cues[i].start, shifts.get(k).copied().unwrap_or(0))).collect();
    let mut shift_of = vec![None; file.cues.len()];
    for (k, &i) in idx.iter().enumerate() {
        shift_of[i] = Some(spoken[k].1);
    }
    // other lines (signs, empty lines) move with the spoken line before them in time (or the first one); .ass files
    // often list all signs after the dialogue, so the order in the file says nothing
    spoken.sort_by_key(|x| x.0);
    for (i, c) in out.cues.iter_mut().enumerate() {
        let d = shift_of[i].unwrap_or_else(|| {
            let p = spoken.partition_point(|x| x.0 <= c.start);
            spoken.get(p.saturating_sub(1)).map(|x| x.1).unwrap_or(0)
        });
        c.start += d;
        c.end += d;
    }
    out
}

/// Runs of consecutive lines with the same shift (within 0.3 s).
pub fn sections(shifts: &[i64]) -> Vec<usize> {
    let mut runs: Vec<usize> = vec![];
    let mut last: Option<i64> = None;
    for &d in shifts {
        if last.map(|l| (d - l).abs() > 300).unwrap_or(true) {
            runs.push(0);
        }
        *runs.last_mut().unwrap() += 1;
        last = Some(d);
    }
    runs
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fake_reference(spans: &[(i64, i64)], len: usize) -> Vec<u8> {
        let mut r = vec![0u8; len];
        for &(s, e) in spans {
            for x in r.iter_mut().take((e / MS) as usize).skip((s / MS) as usize) {
                *x = 1;
            }
        }
        r
    }

    #[test]
    fn finds_shift_and_framerate() {
        // 120 lines of irregular "speech"
        let mut spans = vec![];
        let mut t = 2000i64;
        for i in 0..120 {
            let d = 900 + (i * 137 % 1900);
            spans.push((t, t + d));
            t += d + 300 + (i * 251 % 2200);
        }
        let reference = fake_reference(&spans, 40_000);
        let late: Vec<(i64, i64)> = spans.iter().map(|&(s, e)| (s + 3500, e + 3500)).collect();
        let (shift, ratio) = best_shift(&reference, &late, 60_000);
        assert_eq!(ratio, 1.0);
        assert!((shift + 3500).abs() <= 10, "shift {shift}");
        assert!(match_pct(&reference, &late) < 80.0);
        let fixed: Vec<(i64, i64)> = late.iter().map(|&(s, e)| (s + shift, e + shift)).collect();
        assert!(match_pct(&reference, &fixed) > 98.0);
        // made for 25 fps, video is 23.976: times are compressed
        let pal: Vec<(i64, i64)> = spans.iter().map(|&(s, e)| ((s as f64 * 23.976 / 25.0) as i64, (e as f64 * 23.976 / 25.0) as i64)).collect();
        let (_, ratio) = best_shift(&reference, &pal, 60_000);
        assert!((ratio - 25.0 / 23.976).abs() < 1e-6, "ratio {ratio}");
    }

    #[test]
    fn split_finds_ad_break() {
        let mut spans = vec![];
        let mut t = 1000i64;
        for i in 0..80 {
            let d = 1000 + (i * 173 % 1700);
            spans.push((t, t + d));
            t += d + 400 + (i * 311 % 1500);
        }
        // the video has a 20 s break after line 40: lines after it are 20 s later in the video
        let video: Vec<(i64, i64)> = spans.iter().enumerate().map(|(i, &(s, e))| if i >= 40 { (s + 20_000, e + 20_000) } else { (s, e) }).collect();
        let reference = fake_reference(&video, 20_000);
        let shifts = split_shifts(&reference, &spans);
        let ok = shifts.iter().enumerate().filter(|(i, &d)| (d - if *i >= 40 { 20_000 } else { 0 }).abs() <= 200).count();
        assert!(ok >= 78, "{ok}/80 lines right");
        assert!(sections(&shifts).len() <= 3);
    }
}

#[cfg(test)]
mod audio_pick_tests {
    use super::*;

    #[test]
    fn a_dub_put_first_is_not_the_original() {
        let t = |lang: &str, on: &[&str]| serde_json::json!({"codec_type": "audio", "codec_name": "aac", "channels": 2, "tags": {"language": lang}, "disposition": on.iter().map(|k| (k.to_string(), 1)).collect::<std::collections::HashMap<_, _>>()});
        let p = |tracks: Vec<serde_json::Value>, w: Purpose| { let k = pick_from(&serde_json::json!({"streams": tracks}), "en", w); (k.n, k.dub, k.none_in_language, k.guessed) };
        // Adventure Time as a Spanish "dual" release: Spanish first and marked default, English second
        for w in [Purpose::Timing, Purpose::Words] {
            assert_eq!(p(vec![t("es", &["default"]), t("en", &[])], w), (1, false, false, true));
        }
        // anime: Japanese stays the original, the English one is a dub
        assert_eq!(p(vec![t("jpn", &["default"]), t("eng", &[])], Purpose::Timing), (0, false, false, false));
        assert_eq!(p(vec![t("jpn", &["default"]), t("eng", &[])], Purpose::Words), (1, true, false, false));
        // the file says which is the original
        assert_eq!(p(vec![t("eng", &["default", "dub"]), t("fre", &["original"])], Purpose::Timing), (1, false, false, false));
        // only another language
        assert_eq!(p(vec![t("spa", &["default"])], Purpose::Words), (0, false, true, false));
        assert_eq!(p(vec![t("eng", &["default"]), t("spa", &[])], Purpose::Words), (0, false, false, false));
        assert_eq!(p(vec![t("eng", &["comment"]), t("und", &["default"])], Purpose::Words), (1, false, false, false));
    }

    #[test]
    fn anime_dub() {
        if !std::path::Path::new("/tmp/at/anime.mkv").exists() { return; }
        let t = pick_audio("/tmp/at/anime.mkv", "en", Purpose::Timing);
        assert_eq!(t.args[1], "0:a:0");
        let w = pick_audio("/tmp/at/anime.mkv", "en", Purpose::Words);
        assert_eq!(w.args[1], "0:a:1");
        assert!(w.dub && !w.none_in_language);
        let f = pick_audio("/tmp/at/foreign.mkv", "en", Purpose::Words);
        assert!(f.none_in_language);
    }
}

