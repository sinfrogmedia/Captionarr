//! Deep sync: transcribe the video with whisper.cpp (free, runs on this computer) and retime every line.
//! whisper.cpp and the speech model are downloaded the first time they are needed.
use anyhow::{anyhow, bail, Result};
use serde_json::{json, Value};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Instant;

use crate::jobs::Job;
use crate::stats::STATS;
use crate::subs;
use crate::sync::{self, Verdict};
use crate::{config, engine, paths, setup, tools, wordalign};

/// % of lines heard from which a deep sync counts as good
pub const SURE_COVERAGE: f64 = 45.0;

const CHUNK_SECS: u64 = 1200; // audio is transcribed in 20-minute pieces
/// Pause after one speech-to-text run before the next may start (another video), so the computer gets breathing
/// room between jobs. Pieces of the same video wait a few seconds.
const COOLDOWN: std::time::Duration = std::time::Duration::from_secs(0);
const CHUNK_PAUSE: std::time::Duration = std::time::Duration::from_secs(0);

/// Only one whisper run at a time, anywhere in the app; remembers when the last one ended.
static GATE: parking_lot::Mutex<Option<Instant>> = parking_lot::Mutex::new(None);
/// Set when the GPU build failed once; the regular build is used from then on (until restart).
static GPU_FAILED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// One whisper-cli run over one piece of audio. Returns its JSON output.
#[allow(clippy::too_many_arguments)]
fn run_whisper(job: &Job, cli: &Path, gpu: bool, model: &Path, wav: &Path, out_base: &Path, lang: &str, t: usize,
               start: u64, total: f64, lo: f64, hi: f64) -> Result<Value> {
    let run_start = Instant::now();
    let mut cmd = tools::command_with(cli, tools::Priority::Idle);
    cmd.args(["-m"]).arg(model).args(["-f"]).arg(wav)
        .args(["-l", lang, "-t", &t.to_string(), "-mc", "0", "-ml", "1", "-sow", "-oj", "-pp", "-of"])
        .arg(out_base);
    if !gpu {
        cmd.arg("-ng"); // regular build: never touch the GPU
    }
    let mut child = cmd.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().map_err(|e| anyhow!("can't run whisper ({e})"))?;
    let pid = child.id();
    tools::track(pid);
    // it also writes down each word as it hears it: that is what the page shows meanwhile
    let words = child.stdout.take().map(|out| {
        let id = job.id.clone();
        std::thread::spawn(move || {
            let mut said = Said::default();
            for line in BufReader::new(out).split(b'\n').map_while(|l| l.ok()) {
                if let Some((at, word)) = spoken(&String::from_utf8_lossy(&line)) {
                    said.hear(&word);
                    crate::jobs::hear(&id, (start as f64 + at).min(total), total, &said.text());
                }
            }
        })
    });
    let (prio, _) = tools::child_info(&child);
    let mut errors: Vec<String> = vec![];
    let mut last_line = String::new();
    let mut device = String::new();
    if let Some(err) = child.stderr.take() {
        // byte by byte: a name with an accent isn't always UTF-8 here
        for line in BufReader::new(err).split(b'\n').map_while(|l| l.ok()).map(|l| String::from_utf8_lossy(&l).trim_end().to_string()) {
            // "whisper_print_progress_callback: progress =  37%"
            if let Some(p) = line.split("progress =").nth(1).and_then(|s| s.trim().trim_end_matches('%').trim().parse::<f64>().ok()) {
                // (the last piece is shorter than the others)
                let done = (start as f64 + p / 100.0 * (total - start as f64).clamp(0.0, CHUNK_SECS as f64)) / total;
                job.progress(lo + (hi - lo) * done);
            } else if line.contains("ggml_vulkan: 0 =") && device.is_empty() {
                // "ggml_vulkan: 0 = AMD Radeon RX 7600 (AMD proprietary driver) | uma: 0 | fp16: 1 ..."
                device = line.split("0 =").nth(1).unwrap_or("").split('|').next().unwrap_or("").trim().to_string();
            } else if ["error", "fail", "couldn't", "cannot"].iter().any(|w| line.to_lowercase().contains(w)) {
                errors.push(line.trim().chars().take(160).collect());
            } else if !line.trim().is_empty() {
                last_line = line.trim().chars().take(160).collect();
            }
        }
    }
    #[cfg(not(windows))]
    let (_, cpu_secs) = tools::child_info(&child);
    let status = child.wait();
    tools::untrack(pid);
    if let Some(w) = words {
        let _ = w.join();
    }
    let status = status?;
    // on Windows the exited process's total CPU time (all its threads) is still readable here
    #[cfg(windows)]
    let (_, cpu_secs) = tools::child_info(&child);
    let wall = run_start.elapsed().as_secs_f64().max(0.1);
    let cores = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1) as f64;
    let on = if gpu && !device.is_empty() { format!("GPU ({device})") } else if gpu { "GPU build, no GPU found".into() } else { "processor".into() };
    let line = format!("whisper-cli on {on}: priority {prio}, {t} threads, average CPU {:.0}% of one thread ({:.0}% of the whole computer) over {:.0}s",
                       100.0 * cpu_secs / wall, 100.0 * cpu_secs / wall / cores, wall);
    tracing::info!("{line}");
    job.say(line);
    let json_path = PathBuf::from(format!("{}.json", out_base.to_string_lossy()));
    #[cfg(windows)]
    if status.code() == Some(0xC000_0135u32 as i32) {
        bail!("it needs Microsoft's Visual C++ runtime: install it from https://aka.ms/vs/17/release/vc_redist.x64.exe");
    }
    let raw = std::fs::read(&json_path).map_err(|_| anyhow!("speech-to-text stopped ({})", if status.success() { "no output".to_string() } else { if errors.is_empty() { format!("{status}{}{last_line}", if last_line.is_empty() { "" } else { ": " }) } else { errors[errors.len().saturating_sub(3)..].join(" / ") } }))?;
    let _ = std::fs::remove_file(&json_path);
    if gpu && device.is_empty() {
        // the GPU build ran without a usable GPU; that's fine for this piece, but use the regular build next time
        GPU_FAILED.store(true, std::sync::atomic::Ordering::Relaxed);
    }
    Ok(serde_json::from_slice(&raw)?)
}

/// One word as whisper-cli prints it: "[00:00:11.260 --> 00:00:11.500]   Hello" gives (11.5, "Hello").
fn spoken(line: &str) -> Option<(f64, String)> {
    let (times, word) = line.trim_start().strip_prefix('[')?.split_once(']')?;
    let at = times.split_once("-->")?.1.trim().split(':').try_fold(0.0, |t, p| p.parse::<f64>().ok().map(|p| t * 60.0 + p))?;
    let word = word.trim();
    (!word.is_empty()).then(|| (at, word.to_string()))
}

/// The sentence being said, for the page. Sounds ("[Music]", "(gunshot)") aren't speech and wipe it.
#[derive(Default)]
struct Said {
    words: std::collections::VecDeque<String>,
    in_tag: u8,
}

impl Said {
    fn hear(&mut self, word: &str) {
        let (opens, closes) = (word.contains(['[', '(']), word.contains([']', ')']));
        if self.in_tag > 0 || opens || word.starts_with('*') || word.ends_with('*') || word.contains('♪') {
            // (a bracket that is never closed must not swallow the rest)
            self.in_tag = if closes || self.in_tag >= 12 { 0 } else if opens { 1 } else if self.in_tag > 0 { self.in_tag + 1 } else { 0 };
            self.words.clear();
            return;
        }
        self.words.push_back(word.to_string());
        if self.words.len() > 16 {
            self.words.pop_front();
        }
    }

    /// From the start of the last sentence, or of the one before when that one has only just begun.
    fn text(&self) -> String {
        let n = self.words.len();
        let from = (1..n.saturating_sub(3)).rev().find(|&i| self.words[i - 1].ends_with(['.', '?', '!', '"'])).unwrap_or(0);
        self.words.iter().skip(from).cloned().collect::<Vec<_>>().join(" ")
    }
}

/// While this lives, the page shows how far the listening is; gone again however it ends.
struct Hearing<'a>(&'a Job);
impl<'a> Hearing<'a> {
    fn new(job: &'a Job, total: f64) -> Self {
        crate::jobs::hear(&job.id, 0.0, total, "");
        Hearing(job)
    }
}
impl Drop for Hearing<'_> {
    fn drop(&mut self) {
        self.0.note("heard", Value::Null);
    }
}

fn model_name() -> String {
    let mut m = config::get("whisper_model");
    if m.trim().is_empty() {
        m = "base.en".into();
    }
    if config::language() != "en" && m.ends_with(".en") {
        m.truncate(m.len() - 3);
    }
    m
}

fn threads() -> usize {
    let n = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4);
    // never more than half the computer's threads, whatever the setting says
    config::get("whisper_threads").trim().parse::<usize>().unwrap_or(2).clamp(1, (n / 2).max(1))
}

/// What a saved transcript has to say it is for (this very file, model and language), and where it is kept.
fn record(video: &str) -> Result<(String, std::path::PathBuf)> {
    let (model, lang, meta) = (model_name(), config::language(), std::fs::metadata(video)?);
    let mtime = meta.modified()?.duration_since(std::time::UNIX_EPOCH)?.as_secs();
    let key = format!("{}:{mtime}:{model}:{lang}{}", meta.len(), if lang == "en" { "" } else { ":2" }); // 2: with accents
    Ok((key, paths::sub("transcripts").join(format!("{}.json", crate::auth::hex(&crate::web::sha1_bytes(video.as_bytes()))))))
}

/// What is said in a video, if it was listened to before.
pub fn heard(video: &str) -> Option<Vec<(String, f64, f64)>> {
    let (key, file) = record(video).ok()?;
    let v: Value = serde_json::from_slice(&std::fs::read(file).ok()?).ok()?;
    let words = drop_loops(parse_words(&v["words"])).0;
    (v["key"] == key.as_str() && real_words(&words) >= 50).then_some(words)
}

/// Words spoken in the video with their times (seconds), cached per file.
pub fn transcript(job: &Job, video: &str, lo: f64, hi: f64) -> Result<Vec<(String, f64, f64)>> {
    let (model, lang) = (model_name(), config::language());
    let (key, file) = record(video)?;
    if let Ok(b) = std::fs::read(&file) {
        if let Ok(v) = serde_json::from_slice::<Value>(&b) {
            let saved = parse_words(&v["words"]);
            let (words, looped) = drop_loops(saved.clone());
            if v["key"] == key.as_str() && real_words(&words) < 30 {
                job.say("The saved transcript has almost no speech in it — listening again");
            } else if v["key"] == key.as_str() && looped * 5 > saved.len() {
                job.say("The saved transcript got stuck repeating one phrase — listening again");
            } else if v["key"] == key.as_str() {
                job.say(format!("Using the saved transcript of this video ({} words)", words.len()));
                return Ok(words);
            }
        }
    }
    let model_path = setup::whisper_model(&model, &|m| job.say(m))?;
    let total = engine::duration(video).filter(|t| *t >= 1.0).ok_or_else(|| anyhow!("couldn't read the video's length"))?;
    let t = threads();
    job.set(Some("Listening"), Some(lo), Some(format!("Listening to the dialogue (speech-to-text, lowest priority, {t} CPU threads)…")));
    let _hearing = Hearing::new(job, total);
    let t0 = Instant::now();
    let pick = engine::pick_audio(video, &lang, engine::Purpose::Words);
    let center = pick.center();
    let mut words = drop_loops(listen(job, video, &pick.args, &pick.desc, &model_path, &lang, t, total, lo, hi)?).0;
    // some videos are labelled 5.1 but keep the dialogue elsewhere (an empty or music-only center channel):
    // if the center channel gave next to nothing, listen to the whole mix instead
    let minutes = (total / 60.0).max(1.0);
    if center && (real_words(&words) as f64) < 8.0 * minutes {
        job.say("Hardly any speech on the center channel — listening to the full audio mix instead");
        let full = pick.all_channels();
        let desc = pick.desc.replace(", center (dialogue) channel", ", all channels");
        let again = drop_loops(listen(job, video, &full, &desc, &model_path, &lang, t, total, lo, hi)?).0;
        if real_words(&again) > real_words(&words) {
            words = again;
        }
    }
    let data = json!({"key": key, "model": model, "words": words.iter().map(|w| json!([w.0, w.1, w.2])).collect::<Vec<_>>()});
    let _ = paths::write_atomic(&file, data.to_string().as_bytes());
    job.say(format!("Heard {} words in {}s", real_words(&words), t0.elapsed().as_secs()));
    Ok(words)
}

/// Speech-to-text sometimes gets stuck and writes one phrase over and over ("let me see what I can do" × 150),
/// usually over music or speech in another language. Keep the first two times a phrase of 1–8 words repeats back
/// to back and drop the rest. Returns the cleaned words and how many were dropped.
fn drop_loops(words: Vec<(String, f64, f64)>) -> (Vec<(String, f64, f64)>, usize) {
    let mut out: Vec<(String, f64, f64)> = Vec::with_capacity(words.len());
    let mut i = 0;
    let mut dropped = 0;
    while i < words.len() {
        let mut skipped = false;
        for n in 1..=8usize {
            // how many times does the phrase words[i..i+n] repeat right after itself?
            if i + n > words.len() {
                break;
            }
            let same = |a: usize, b: usize| (0..n).all(|k| words.get(a + k).map(|w| &w.0) == words.get(b + k).map(|w| &w.0));
            let mut reps = 1;
            while i + (reps + 1) * n <= words.len() && same(i, i + reps * n) {
                reps += 1;
            }
            let min = if n == 1 { 4 } else { 3 };
            if reps >= min {
                out.extend_from_slice(&words[i..i + 2 * n]);
                dropped += (reps - 2) * n;
                i += reps * n;
                skipped = true;
                break;
            }
        }
        if !skipped {
            out.push(words[i].clone());
            i += 1;
        }
    }
    (out, dropped)
}

/// Words that aren't whisper's sound labels (older saved transcripts still have "music", "blankaudio" …).
fn real_words(words: &[(String, f64, f64)]) -> usize {
    const LABELS: &[&str] = &["music", "sound", "blankaudio", "silence", "noise", "applause", "laughter", "inaudible", "static"];
    words.iter().filter(|w| !LABELS.contains(&w.0.as_str())).count()
}

/// Deletes a temp file when dropped.
struct Tidy(PathBuf);
impl Drop for Tidy {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

#[allow(clippy::too_many_arguments)]
fn listen(job: &Job, video: &str, audio: &[String], which: &str, model_path: &Path, lang: &str, t: usize, total: f64, lo: f64, hi: f64)
    -> Result<Vec<(String, f64, f64)>> {
    let work = paths::sub("tmp");
    let mut words: Vec<(String, f64, f64)> = vec![];
    job.say(format!("Listening to {which}"));
    let mut start = 0u64;
    while (start as f64) < total {
        let wav = work.join(format!("chunk-{}-{start}.wav", job.id));
        let _tidy = Tidy(wav.clone()); // removed however this piece ends
        if job.cancelled() {
            bail!("cancelled");
        }
        // a sliver of audio left at the very end (the pieces overlap by 2 s) has no speech worth transcribing
        if start > 0 && total - (start as f64) < 3.0 {
            break;
        }
        // nothing heavy while someone is watching Jellyfin
        if !crate::playback::wait_while_playing(&|m| job.say(m), &|| job.cancelled()) {
            bail!("cancelled");
        }
        let mut cmd = tools::command(tools::ffmpeg());
        cmd.args(["-nostdin", "-v", "error", "-y", "-ss", &start.to_string(), "-t", &(CHUNK_SECS + 2).to_string(), "-i", video])
            .args(audio)
            .args(["-vn", "-ac", "1", "-ar", "16000", "-c:a", "pcm_s16le"])
            .arg(&wav);
        let st = tools::status(&mut cmd)?;
        if !st.success() {
            bail!("couldn't read the audio");
        }
        // the sound can end before the picture: a piece without any is just silence
        if std::fs::metadata(&wav).map(|m| m.len() < 32_000).unwrap_or(true) {
            start += CHUNK_SECS;
            continue;
        }
        let out_base = work.join(format!("words-{}-{start}", job.id));
        // one run at a time, with a pause after the previous one
        let mut gate = GATE.lock();
        if let Some(end) = *gate {
            let pause = if start == 0 { COOLDOWN } else { CHUNK_PAUSE };
            let wait = pause.saturating_sub(end.elapsed());
            if !wait.is_zero() {
                if start == 0 {
                    job.say(format!("Pausing {}s before speech-to-text so the computer gets a break…", wait.as_secs()));
                }
                std::thread::sleep(wait);
            }
        }
        // the GPU build first (when there is one and it hasn't failed), the regular build as the fallback
        let mut builds: Vec<(PathBuf, bool)> = vec![];
        if config::flag("whisper_gpu") && !GPU_FAILED.load(std::sync::atomic::Ordering::Relaxed) {
            if let Some(g) = setup::whisper_gpu() {
                builds.push((g, true));
            }
        }
        let mut result = None;
        let mut gpu_err = false;
        for (i, (bin, gpu)) in builds.iter().cloned().chain(std::iter::once((PathBuf::new(), false))).enumerate() {
            let bin = if bin.as_os_str().is_empty() {
                match setup::whisper(&|m| job.say(m)) {
                    Ok(b) => b,
                    Err(e) => {
                        result = Some(Err(e));
                        break;
                    }
                }
            } else {
                bin
            };
            let _ = i;
            let mut r = run_whisper(job, &bin, gpu, &model_path, &wav, &out_base, &lang, t, start, total, lo, hi);
            // it couldn't open a file: something else (a virus scanner) had it for a moment
            if r.as_ref().err().map(|e| e.to_string().contains("input file(s) failed")).unwrap_or(false) && !job.cancelled() {
                std::thread::sleep(std::time::Duration::from_secs(3));
                r = run_whisper(job, &bin, gpu, &model_path, &wav, &out_base, &lang, t, start, total, lo, hi);
            }
            match r {
                Ok(v) => {
                    if gpu_err && !gpu {
                        GPU_FAILED.store(true, std::sync::atomic::Ordering::Relaxed);
                        job.say("Using the processor for speech-to-text from now on (the GPU version failed where the processor worked)");
                    }
                    result = Some(Ok(v));
                    break;
                }
                Err(e) if gpu => {
                    // only blame the GPU if the processor version then manages this same piece (checked below)
                    job.say(format!("GPU speech-to-text didn't work on this piece ({e}) — trying the processor"));
                    tracing::warn!("GPU whisper failed: {e}");
                    // a file that something else held isn't the graphics card's fault
                    gpu_err = !e.to_string().contains("input file(s) failed");
                }
                Err(e) => {
                    result = Some(Err(e));
                    break;
                }
            }
        }
        *gate = Some(Instant::now());
        drop(gate);
        let v: Value = result.unwrap_or_else(|| Err(anyhow!("speech-to-text didn't run")))?;
        let mut in_tag = 0; // words since an opening bracket; one that is never closed must not swallow the rest
        for seg in v["transcription"].as_array().into_iter().flatten() {
            // whisper marks non-speech as "[Music]", "(gunshot)", "[BLANK_AUDIO]", "*sigh*" — not words anyone said
            let raw = seg["text"].as_str().unwrap_or("");
            let opens = raw.contains(['[', '(']);
            let closes = raw.contains([']', ')']);
            let starred = raw.trim().starts_with('*') || raw.trim().ends_with('*');
            let skip = in_tag > 0 || opens || starred;
            in_tag = if closes || in_tag >= 12 { 0 } else if opens { 1 } else if in_tag > 0 { in_tag + 1 } else { 0 };
            if skip {
                continue;
            }
            let parts = wordalign::tokens(raw); // "well-known" is two words in a subtitle too
            let from = seg["offsets"]["from"].as_f64().unwrap_or(0.0) / 1000.0;
            let to = seg["offsets"]["to"].as_f64().unwrap_or(0.0) / 1000.0;
            if parts.is_empty() || from >= CHUNK_SECS as f64 {
                continue; // the 2 s of overlap only finishes words that started before the cut
            }
            let step = (to - from).max(0.0) / parts.len() as f64;
            for (k, w) in parts.into_iter().enumerate() {
                let s = start as f64 + from + step * k as f64;
                words.push((w, s, s + step));
            }
        }
        start += CHUNK_SECS;
    }
    Ok(wordalign::in_order(words))
}

fn parse_words(v: &Value) -> Vec<(String, f64, f64)> {
    v.as_array()
        .into_iter()
        .flatten()
        .filter_map(|w| Some((w[0].as_str()?.to_string(), w[1].as_f64()?, w[2].as_f64()?)))
        .collect()
}

/// The share of a subtitle's lines that are said in one stretch of the video (seconds). None: it can't be told.
pub fn share_said(job: &Job, video: &str, file: &crate::subs::SubFile, from: f64, to: f64) -> Option<f64> {
    if !config::flag("deep_sync") || job.noted("_deep_unavailable") == true {
        return None;
    }
    let lang = config::language();
    let pick = engine::pick_audio(video, &lang, engine::Purpose::Words);
    if pick.none_in_language || pick.dub || pick.guessed {
        return None;
    }
    let words: Vec<_> = transcript(job, video, 90.0, 95.0).ok()?.into_iter().filter(|w| w.1 >= from && w.1 <= to).collect();
    (real_words(&words) >= 50).then(|| wordalign::retime(file, &words).2.coverage)
}

/// Retime every line of `sub` from the transcript. Some((ok, info)) when it decided; None if it couldn't run.
pub fn run(job: &Job, video: &str, sub: &Path, lo: f64, hi: f64) -> Option<(bool, String)> {
    let name = sub.file_name().map(|f| f.to_string_lossy().to_string()).unwrap_or_default();
    // Deep sync matches the subtitle's words to the spoken words, so it needs the dialogue in the subtitle's
    // language. Translated subtitles (anime, foreign films) don't follow a dub's wording either.
    let lang = config::language();
    let pick = engine::pick_audio(video, &lang, engine::Purpose::Words);
    if pick.none_in_language {
        job.say(format!("Deep sync skipped: this video has no {lang} audio (it's {}), and Deep sync matches spoken words", if pick.original.is_empty() { "another language".into() } else { pick.original.clone() }));
        job.note("_deep_unavailable", json!(true)); // the same for every subtitle of this video
        return None;
    }
    if pick.dub {
        job.say(format!("Deep sync skipped: the original audio is {} and the {} track is a dub — translated subtitles don't follow a dub's wording, so the quick sync (timed to the original audio) is used", pick.original, pick.lang));
        job.note("_deep_unavailable", json!(true)); // the same for every subtitle of this video
        return None;
    }
    let t0 = Instant::now();
    let words = match transcript(job, video, lo, lo + (hi - lo) * 0.9) {
        Ok(w) => w,
        Err(e) => {
            job.say(format!("Deep sync couldn't run: {e}"));
            job.note("_deep_unavailable", json!(true)); // the same for every subtitle of this video
        return None;
        }
    };
    if real_words(&words) < 50 {
        job.say("Deep sync: almost no speech was recognised in this video");
        job.note("_deep_unavailable", json!(true)); // the same for every subtitle of this video
        return None;
    }
    let file = match subs::read_file(sub) {
        Ok(f) => f,
        Err(e) => return Some((false, format!("couldn't read the subtitle ({e})"))),
    };
    let (fits, out, st) = wordalign::retime(&file, &words);
    let sure_match = fits && (lang == "en" || st.coverage * 100.0 >= SURE_COVERAGE);
    if lang != "en" && !sure_match && !pick.guessed {
        // sound in another language than English is a dub more often than not, and a dub has its own wording: that it
        // says the same proves something, that it doesn't proves nothing
        job.say(format!("Deep sync isn't used: only {:.0}% of the lines are said in the {} sound, which may be a dub", st.coverage * 100.0, pick.lang));
        return None;
    }
    if !fits && pick.guessed {
        // the main sound is another language: the words may follow that one, so this proves nothing
        job.say(format!("Deep sync isn't used: only {:.0}% of the lines are said in the {} sound, which may be a dub", st.coverage * 100.0, pick.lang));
        return None;
    }
    if !fits {
        sync::report(job, Verdict::Wrong, 0.0);
        let note = format!("doesn't match this video — only {:.0}% of its lines are said in it (wrong episode or version?); left unchanged", st.coverage * 100.0);
        job.set(Some("Syncing"), Some(hi), Some(format!("{name}: {note}")));
        return Some((false, note));
    }
    if let Err(e) = sync::save(job, sub, &out.write(&|_| true), "deep", (st.shift_median * 1000.0) as i64, 1.0) {
        job.say(format!("Deep sync worked but {e}"));
        return Some((false, format!("sync failed — {e}")));
    }
    let cov = st.coverage * 100.0;
    let secs = t0.elapsed().as_secs();
    job.note("_deep_heard", json!(100.0 * st.matched as f64 / st.lines.max(1) as f64));
    let sure = cov >= SURE_COVERAGE;
    STATS.synced(Some(st.shift_median), secs, None, None, !sure);
    let mut info = format!("deep sync: each line retimed to the dialogue ({} of {} lines heard", st.matched, st.lines);
    if (2..=8).contains(&st.sections) {
        info += &format!(", {} sections — a different cut", st.sections);
    }
    if st.dropped > 0 {
        info += &format!(", {} lines of a scene this version doesn't have left out", st.dropped);
    }
    info += ")";
    if !sure {
        info += " ⚠ few lines heard — check it";
    }
    sync::report(job, if sure { Verdict::Good } else { Verdict::Uncertain }, if sure { sync::GOOD_MATCH + cov / 4.0 } else { cov });
    job.set(Some("Syncing"), Some(hi), Some(format!("Synced {name}: {info} in {secs}s")));
    crate::history::HISTORY.record(video, &job.item_id, &job.title, Some(sub), "deep", &info);
    Some((true, info))
}

#[cfg(test)]
mod sign_tests {
    #[test]
    fn signs() {
        for t in [r"{\an8\pos(640,50)}Academy City", r"{\k20}ka{\k30}na", r"{\p1}m 0 0 l 10 10", r"{\fad(200,200)\move(1,2,3,4)}Next"] {
            assert!(crate::subs::is_typeset(t), "{t}");
        }
        for t in [r"{\i1}What are you doing?{\i0}", r"Hello\Nthere", r"{\an8}Over here!"] {
            assert!(!crate::subs::is_typeset(t), "{t}");
        }
    }
}

#[cfg(test)]
mod loop_tests {
    #[test]
    fn loops_are_dropped() {
        let mut w = vec![];
        let mut t = 0.0;
        let mut add = |s: &str| for x in s.split(' ') { w.push((x.to_string(), t, t + 0.2)); t += 0.3; };
        add("all right bye guys");
        for _ in 0..150 { add("let me see what i can do"); }
        add("hey hey you know what today is");
        let (out, dropped) = super::drop_loops(w);
        let text: Vec<&str> = out.iter().map(|x| x.0.as_str()).collect();
        assert_eq!(dropped, 148 * 7);
        assert_eq!(text.join(" "), "all right bye guys let me see what i can do let me see what i can do hey hey you know what today is");
    }

    #[test]
    fn the_words_it_hears() {
        use super::{spoken, Said};
        assert_eq!(spoken("[00:00:11.260 --> 00:01:11.500]   Hello"), Some((71.5, "Hello".into())));
        assert_eq!(spoken("[00:00:11.260 --> 00:01:11.500]   "), None);
        assert_eq!(spoken("whisper_init: [x] y"), None);
        let say = |t: &str| {
            let mut s = Said::default();
            t.split(' ').for_each(|w| s.hear(w));
            s.text()
        };
        assert_eq!(say("Good morning, USA. I got a feeling"), "I got a feeling");
        assert_eq!(say("Good morning, USA. I got a"), "Good morning, USA. I got a");
        assert_eq!(say("Hello there [Music playing] now this is it"), "now this is it");
        assert_eq!(say("Hello there *sigh*"), "");
        assert_eq!(say(&vec!["la"; 40].join(" ")).split(' ').count(), 16);
        assert_eq!(say(""), "");
    }
}
