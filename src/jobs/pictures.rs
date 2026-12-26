//! Videos with a picture subtitle (a Blu-ray/DVD track inside, or a .sup file next to them): getting the same
//! subtitle as text. The picture track is the disc's own subtitle, so its words are right and its times are exact:
//! it's read with OCR first, and a downloaded text is only used when its lines start when the picture's do.
use std::path::{Path, PathBuf};

use super::{download_best, file_name, refresh_jellyfin, save_text, Job, Save};
use crate::history::HISTORY;
use crate::library::{self, lang_matches, Item, LIBRARY};
use crate::probe::{SubStream, PROBES};
use crate::{subs, sync, tools};

type Span = (i64, i64);

/// Fewer lines than this isn't a subtitle of the whole video (signs or songs only), or it couldn't be read.
pub const FEW: usize = 20;

// ------------------------------------------------------------------------------------------------ comparing
/// How a text subtitle and a picture subtitle of the same video line up, by when their lines START. (Counting
/// overlapping lines says nothing: in dialogue-heavy video the lines of any two episodes overlap 80–97%.)
#[derive(Clone, Copy, Debug, Default)]
pub struct Fit {
    /// share of lines starting together (the smaller of both ways), 0–100
    pub score: f64,
    /// how much of that is lost by moving the subtitle a few seconds: near zero means the matches are chance
    pub contrast: f64,
    /// it's the same subtitle, start to finish
    pub ok: bool,
}

impl Fit {
    /// Nothing but chance matches: a subtitle of something else.
    pub fn wrong(&self) -> bool {
        self.contrast < 10.0
    }
}

const NEAR_MS: i64 = 400;

fn share(a: &[i64], b: &[i64], shift: i64) -> f64 {
    if a.is_empty() {
        return 0.0;
    }
    let hit = a.iter().filter(|&&x| {
        let i = b.partition_point(|&y| y < x + shift - NEAR_MS);
        b.get(i).map(|&y| y <= x + shift + NEAR_MS).unwrap_or(false)
    });
    hit.count() as f64 / a.len() as f64
}

pub fn fit(text: &[Span], pics: &[Span]) -> Fit {
    let starts = |v: &[Span]| { let mut s: Vec<i64> = v.iter().map(|x| x.0).collect(); s.sort(); s };
    let (t, p) = (starts(text), starts(pics));
    if t.len() < FEW || p.len() < FEW {
        return Fit::default();
    }
    let at = |d: i64| share(&t, &p, d).min(share(&p, &t, -d));
    let here = at(0);
    let chance = [-9000, -6000, -4000, -2500, 2500, 4000, 6000, 9000].iter().map(|&d| at(d)).fold(0.0, f64::max);
    // every quarter of the video has to line up, not just most of it (another cut, or only half a subtitle)
    let (first, last) = (p[0], *p.last().unwrap());
    let quarters = (0..4).all(|q| {
        let lo = first + (last - first) * q / 4;
        let hi = first + (last - first) * (q + 1) / 4;
        let part: Vec<i64> = p.iter().copied().filter(|x| *x >= lo && *x <= hi).collect();
        part.len() < 8 || share(&part, &t, 0) >= 0.45
    });
    Fit { score: here * 100.0, contrast: (here - chance) * 100.0, ok: here >= 0.58 && here - chance >= 0.15 && quarters }
}

/// The best the text can line up with the pictures by one shift (and a frame-rate change): (shift ms, ratio, fit).
pub fn align(text: &[Span], pics: &[Span]) -> (i64, f64, Fit) {
    let mut best = (0, 1.0, fit(text, pics));
    for ratio in [1.0, 24.0 / 25.0, 25.0 / 24.0, 23.976 / 25.0, 25.0 / 23.976, 23.976 / 24.0, 24.0 / 23.976] {
        let t: Vec<Span> = text.iter().map(|x| ((x.0 as f64 * ratio) as i64, (x.1 as f64 * ratio) as i64)).collect();
        // most common distance between a text line and a picture line, in 200 ms steps
        let mut count = std::collections::HashMap::<i64, u32>::new();
        for a in &t {
            for b in pics {
                let d = b.0 - a.0;
                if d.abs() <= 180_000 {
                    *count.entry(d.div_euclid(200)).or_default() += 1;
                }
            }
        }
        let at = |k: i64| count.get(&k).copied().unwrap_or(0);
        let Some(k) = count.keys().copied().max_by_key(|&k| (at(k - 1) + at(k) + at(k + 1), -k.abs())) else { continue };
        let shift = k * 200 + 100;
        let moved: Vec<Span> = t.iter().map(|x| (x.0 + shift, x.1 + shift)).collect();
        let f = fit(&moved, pics);
        if f.contrast > best.2.contrast + 3.0 {
            best = (shift, ratio, f);
        }
    }
    best
}

pub fn spans_of(sub: &Path) -> Vec<Span> {
    subs::read_file(sub).map(|f| f.spans()).unwrap_or_default()
}

// ------------------------------------------------------------------------------------------------ the picture
/// Where a picture subtitle is.
pub enum Picture<'a> {
    Track(&'a SubStream),
    File(PathBuf),
}

/// The full (not forced, not commentary) picture track in the user's language, if the video has one.
pub fn full_track(video: &str, language: &str) -> Option<SubStream> {
    pick_track(&PROBES.get(video, false)?, language)
}

pub fn pick_track(tracks: &[SubStream], language: &str) -> Option<SubStream> {
    let mine = |s: &SubStream| s.lang != "und" && lang_matches(&s.lang, language);
    let tagged = tracks.iter().any(mine);
    tracks.iter()
        .filter(|s| s.kind == "image" && !s.forced && !s.commentary && (mine(s) || (s.lang == "und" && !tagged)))
        .min_by_key(|s| s.sdh)
        .cloned()
}

/// What came out of reading the pictures: the srt, and the few words that aren't certain.
#[derive(Default)]
struct Read {
    text: String,
    doubts: Vec<String>,
    to_settle: Vec<crate::words::Doubt>,
}

/// Read the pictures as text (OCR): the srt, and the few words that aren't certain.
fn read_picture(job: &Job, video: &str, picture: &Picture, language: &str) -> Result<Read, String> {
    #[cfg(debug_assertions)]
    if let Ok(f) = std::env::var("CAPTIONARR_TEST_OCR") {
        return std::fs::read_to_string(f).map(|t| Read { text: t, ..Default::default() }).map_err(|e| e.to_string());
    }
    if !crate::config::flag("ocr_pictures") {
        return Err("reading picture subtitles is switched off in Settings".into());
    }
    if !lang_matches("eng", language) {
        return Err("picture subtitles can only be read in English".into());
    }
    let sup = match picture {
        Picture::File(p) => std::fs::read(p).map_err(|e| e.to_string())?,
        Picture::Track(s) => {
            if !matches!(s.codec.as_str(), "hdmv_pgs_subtitle" | "pgssub") {
                return Err(format!("only Blu-ray picture subtitles can be read, not {}", s.codec));
            }
            job.set(Some("Taking the picture subtitle out"), None, None);
            let mut cmd = tools::command(tools::ffmpeg());
            cmd.args(["-nostdin", "-v", "error", "-copyts", "-i", video, "-map", &format!("0:{}", s.index), "-c:s", "copy", "-f", "sup", "pipe:1"]);
            let out = tools::output(&mut cmd).map_err(|e| e.to_string())?;
            if !out.status.success() || out.stdout.is_empty() {
                return Err(format!("the picture subtitle couldn't be taken out ({})", String::from_utf8_lossy(&out.stderr).lines().last().unwrap_or("no data")));
            }
            out.stdout
        }
    };
    job.set(Some("Reading picture subtitle"), None, None);
    crate::live::begin(job.noted("title").as_str().unwrap_or(&job.title));
    // the audio can settle a doubtful word, if it's in the subtitle's language (and not a dub of something else)
    let listen = || {
        let pick = crate::engine::pick_audio(video, language, crate::engine::Purpose::Words);
        if pick.none_in_language || pick.dub || !crate::config::flag("deep_sync") {
            return None;
        }
        job.say("A few words are unclear — checking them against the audio…");
        crate::deep::transcript(job, video, 5.0, 95.0).ok()
    };
    let read = crate::ocr::convert(&sup, &listen, &|s| job.say(s), &|| job.cancelled());
    crate::live::end(read.as_ref().ok().map(|(_, r)| (r.lines, r.doubts.len())));
    let (srt, r) = read?;
    let misread = r.fixed.len();
    job.say(format!("Read {} lines; {} against the disc's own lettering{}{}{}", r.lines,
        if r.doubts.is_empty() { "every letter checked".into() } else { format!("all but {} words certain when checked", r.doubts.len()) },
        if misread > 0 { format!(", {misread} misreads corrected") } else { String::new() },
        if r.heard.is_empty() { String::new() } else { format!(", {} words settled by the audio", r.heard.len()) },
        if r.names.is_empty() { String::new() } else { format!(". Names and unusual words: {}", r.names.iter().take(12).cloned().collect::<Vec<_>>().join(", ")) }));
    Ok(Read { text: srt, doubts: r.doubts, to_settle: r.to_settle })
}

/// Read the pictures and check the result against their own times. `perfect`: no doubtful words at all.
fn read_checked(job: &Job, video: &str, picture: &Picture, language: &str, pics: &[Span], perfect: bool) -> Result<Read, String> {
    let read = read_picture(job, video, picture, language)?;
    let doubts = &read.doubts;
    let f = fit(&subs::SubFile::parse(&read.text, "srt").spans(), pics);
    if !f.ok {
        return Err(format!("the text read from the pictures doesn't line up with them ({:.0}%)", f.score));
    }
    if perfect && !doubts.is_empty() {
        return Err(format!("{} word{} couldn't be read with certainty ({})", doubts.len(), if doubts.len() == 1 { "" } else { "s" }, doubts.join(", ")));
    }
    Ok(read)
}

/// Save text read from the pictures. With doubtful words it's marked as needing a look, naming them.
fn save_read(job: &Job, it: &Item, video: &str, language: &str, Read { text, doubts, to_settle }: Read) -> Result<(String, String), String> {
    let unclear = if doubts.is_empty() { String::new() } else { format!("{UNCLEAR}{}", doubts.join(", ")) };
    let name = save_text(job, it, video, language, &text, Save { source: "picture", replace: true, unclear: unclear.clone(), ..Default::default() })?;
    crate::words::keep(&it.id, job.noted("title").as_str().unwrap_or(&it.title), &name, to_settle);
    job.warn(!doubts.is_empty()); // doubts about the subtitle that was there before no longer matter
    Ok((name, unclear))
}

/// How a record or message names the words that couldn't be read with certainty.
pub const UNCLEAR: &str = " ⚠ check these words: ";

/// Was this subtitle read from the pictures with a few words left uncertain?
pub fn has_unclear_words(video: &str, id: &str, sub: &Path) -> bool {
    HISTORY.find(video, id).map(|e| e.how == "picture" && e.info.contains(UNCLEAR.trim()) && e.subtitle == file_name(sub)).unwrap_or(false)
}

/// Fewer lines a minute than this is signs or songs, not what people say.
const FEW_A_MINUTE: f64 = 2.0;

pub fn is_thin(lines: usize, minutes: f64) -> bool {
    lines < FEW || (lines as f64) < FEW_A_MINUTE * minutes
}

fn spans(job: &Job, video: &str, picture: &Picture) -> Result<Vec<Span>, String> {
    let v = match picture {
        Picture::Track(s) => sync::track_spans(video, s.index).map_err(|e| format!("the picture subtitle's times couldn't be read: {e}")),
        Picture::File(p) => sync::picture_spans(p).ok_or_else(|| "the picture subtitle's times couldn't be read".to_string()),
    };
    let minutes = crate::engine::duration(video).unwrap_or(0.0) / 60.0;
    let v = v.and_then(|v| if is_thin(v.len(), minutes) {
        Err(format!("the picture subtitle has only {} lines in {minutes:.0} minutes: signs or songs, not the dialogue", v.len()))
    } else { Ok(v) });
    if let Err(why) = &v {
        job.say(why.clone());
    }
    v
}

/// Text for a picture subtitle, saved next to the video (an existing regular subtitle is replaced and kept for
/// Undo). Reading the pictures comes first; a download is used only if it lines up with them. The video itself is
/// never touched. Ok(message) only when the text can be trusted to stand in for the picture.
/// `perfect`: the picture is about to go, so a text with even one doubtful word won't do.
pub fn text_from_picture(job: &Job, it: &Item, video: &str, language: &str, picture: &Picture, perfect: bool) -> Result<String, String> {
    let pics = spans(job, video, picture)?;
    let ocr = match read_checked(job, video, picture, language, &pics, perfect) {
        Ok(read) => {
            let (name, unclear) = save_read(job, it, video, language, read)?;
            return Ok(format!("Read the picture subtitle as text: {name}{unclear}"));
        }
        Err(why) => why,
    };
    if job.cancelled() {
        return Err("cancelled".into());
    }
    job.say(format!("Couldn't use the pictures' own text: {ocr} — looking for a text subtitle that lines up with them"));
    let k = download_best(job, it, video, language, false, Some(&pics), None)?;
    let (prov, info) = (k.provider, k.info.clone());
    let name = save_text(job, it, video, language, &k.text.clone(), Save { source: prov, replace: true, kept: Some(k), ..Default::default() })?;
    Ok(format!("Downloaded + synced: {name} from {prov} (lines up with the picture subtitle; {info})"))
}

/// Find / Find + Sync on a video with a full picture track: try the pictures before anything else. None when the
/// job should carry on as usual (nothing to compare with, or the subtitle that's there is fine).
pub fn first(job: &Job, it: &Item, video: &str, language: &str, track: &SubStream, existing: &[PathBuf]) -> Option<(bool, String)> {
    let picture = Picture::Track(track);
    // a track with hardly any lines (only signs or songs, whatever its name says) is no use: carry on without it
    let pics = spans(job, video, &picture).ok()?;
    job.say(format!("This video has a full {} picture subtitle inside ({} lines) — using that", track.lang, pics.len()));
    let regular: Vec<&PathBuf> = existing.iter().filter(|p| !super::is_sdh_file(p)).collect();
    let Some(sub) = regular.first() else {
        return Some(match text_from_picture(job, it, video, language, &picture, false) {
            Ok(m) => {
                refresh_jellyfin(it);
                (true, m)
            }
            Err(why) => (false, format!("No text version of the picture subtitle inside could be made or found — {why}. The picture subtitle still plays")),
        });
    };
    let name = file_name(sub);
    // words corrected by hand on the page make it the user's own, whatever was downloaded here before
    let corrected = HISTORY.find(video, &it.id).map(|e| e.how == "picture" && e.subtitle == name && e.sub_key == crate::history::file_key(sub)).unwrap_or(false);
    let made = HISTORY.made_by_app(sub) || (!corrected && super::JOBS.downloaded_by_app(&it.id, &name));
    let (_, _, f) = align(&spans_of(sub), &pics);
    job.say(format!("{name}: {:.0}% of its lines start with the picture subtitle's{}", f.score, if f.ok { "" } else { " — it doesn't belong with it" }));
    if f.ok && !made {
        return None; // the user's own, and right
    }
    // read by an earlier version from these same pictures: this one reads better and names what it isn't sure of
    let was_read = HISTORY.find(video, &it.id).map(|e| e.how == "picture" && e.subtitle == name).unwrap_or(false);
    // a download that lines up stays, unless the pictures can be read without a single doubt
    match read_checked(job, video, &picture, language, &pics, f.ok && !was_read).and_then(|r| save_read(job, it, video, language, r)) {
        Ok((new, unclear)) => {
            refresh_jellyfin(it);
            Some((true, format!("Read the picture subtitle as text: {new} — it takes the place of {} (Undo brings that back){unclear}", if new == name { "the one that was there" } else { &name })))
        }
        Err(why) => {
            job.say(format!("Couldn't use the pictures' own text: {why}"));
            if made && !f.ok && f.wrong() && !job.cancelled() {
                // Captionarr put it there and it's for something else: find a right one, or none at all
                return Some(match text_from_picture(job, it, video, language, &picture, false) {
                    Ok(m) => {
                        refresh_jellyfin(it);
                        (true, format!("{m} — it takes the place of the one that was there, which was for something else"))
                    }
                    Err(why) => match super::undo::retire(job, it, video, sub) {
                        Ok(()) => {
                            refresh_jellyfin(it);
                            (false, format!("Took away {name}: it doesn't belong to this video (Undo brings it back). No better text was found — {why}. The picture subtitle inside still plays"))
                        }
                        Err(e) => (false, format!("{name} doesn't belong to this video, but couldn't be taken away: {e}")),
                    },
                });
            }
            if !f.ok {
                job.warn(true);
            }
            None
        }
    }
}

/// The video has a picture subtitle file (.sup) and no text one: get the text, and delete the .sup once a trusted
/// text is in its place. Otherwise the .sup stays.
pub fn replace_files(job: &Job, it: &Item, video: &str, language: &str) -> (bool, String) {
    let pics = library::picture_files(video, language, None);
    job.say(format!("Only a picture subtitle here ({}) — getting a text subtitle to replace it", pics.join(", ")));
    let folder = Path::new(video).parent().unwrap_or(Path::new("."));
    // the fullest one is what the text is checked against
    let Some(sup) = pics.iter().map(|n| folder.join(n)).max_by_key(|p| std::fs::metadata(p).map(|m| m.len()).unwrap_or(0)) else {
        return (false, "No picture subtitle here any more".into());
    };
    match text_from_picture(job, it, video, language, &Picture::File(sup), true) {
        Err(why) => (false, format!("{} stays — {why}", pics.join(", "))),
        Ok(msg) => {
            for n in &pics {
                if let Err(e) = std::fs::remove_file(folder.join(n)) {
                    job.say(format!("Couldn't delete {n}: {e}"));
                }
            }
            LIBRARY.rescan(&it.id, false);
            refresh_jellyfin(it);
            (true, format!("{msg} · removed the picture subtitle {}", pics.join(", ")))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A made-up episode: line starts that look random but are the same every time.
    fn episode(seed: u64, n: usize) -> Vec<Span> {
        let mut x = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        let mut t = 5000i64;
        (0..n).map(|_| {
            x = x.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            t += 1200 + ((x >> 33) % 4200) as i64;
            (t, t + 1900)
        }).collect()
    }

    #[test]
    fn only_the_same_episode_lines_up() {
        let pics = episode(1, 350);
        let same: Vec<Span> = pics.iter().enumerate().filter(|(i, _)| i % 9 != 0).map(|(i, s)| (s.0 + (i as i64 % 5) * 100 - 200, s.1)).collect();
        assert!(fit(&same, &pics).ok);
        for seed in 2..30 {
            let (_, _, f) = align(&episode(seed, 350), &pics);
            assert!(!f.ok && f.wrong(), "episode {seed}: {f:?}");
        }
        // half a subtitle, or one that goes out of step halfway, isn't trusted
        assert!(!fit(&same[..150], &pics).ok);
        let cut: Vec<Span> = same.iter().enumerate().map(|(i, s)| if i > 200 { (s.0 + 3000, s.1 + 3000) } else { *s }).collect();
        assert!(!fit(&cut, &pics).ok);
        assert!(!fit(&[], &pics).ok);
    }

    #[test]
    fn finds_shift_and_frame_rate() {
        let pics = episode(3, 350);
        let ratio = 24.0 / 25.0;
        let text: Vec<Span> = pics.iter().map(|s| (((s.0 - 7300) as f64 / ratio) as i64, ((s.1 - 7300) as f64 / ratio) as i64)).collect();
        let (shift, r, f) = align(&text, &pics);
        assert!(f.ok && (shift - 7300).abs() <= 200 && (r - ratio).abs() < 1e-9, "{shift} {r} {f:?}");
    }

    #[test]
    fn which_track() {
        let t = |kind: &str, lang: &str, forced: bool, sdh: bool| SubStream {
            index: 3, codec: "hdmv_pgs_subtitle".into(), kind: kind.into(), lang: lang.into(), title: String::new(), forced, sdh, commentary: false,
        };
        assert!(pick_track(&[t("image", "eng", true, false)], "en").is_none());
        assert!(pick_track(&[t("image", "jpn", false, false)], "en").is_none());
        assert!(pick_track(&[t("text", "eng", false, false)], "en").is_none());
        assert!(!pick_track(&[t("image", "eng", false, true), t("image", "eng", false, false)], "en").unwrap().sdh);
        assert!(pick_track(&[t("image", "und", false, false)], "en").is_some());
    }
}
