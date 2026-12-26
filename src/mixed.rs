//! Episodes whose files carry each other's names. A subtitle that belongs to the name then says something else than
//! the video does — but it is exactly what another file of the show needs. So a subtitle that turned out wrong is kept
//! for a while, and compared (by its words, which costs nothing) with what is said in the other episodes.
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

use crate::{deep, library::Item, paths, subs::SubFile, wordalign};

/// At least this share of a subtitle's lines has to be said in the video. The right one gets 60–95 %, the subtitle of
/// another episode 3–10 %.
const SAME: f64 = 0.5;
/// How long a subtitle that fitted nothing is kept, in seconds, and how many for one show.
const KEEP: i64 = 30 * 24 * 3600;
const MANY: usize = 300;

#[derive(Clone, Serialize, Deserialize)]
pub struct Spare {
    pub season: i64,
    pub episode: i64,
    pub title: String,
    pub provider: String,
    pub text: String,
    at: i64,
}

static LOCK: Mutex<()> = Mutex::new(());

fn file(series: &str) -> PathBuf {
    let name: String = series.chars().filter(|c| c.is_ascii_alphanumeric()).collect();
    paths::sub("spares").join(format!("{name}.json"))
}

fn load(series: &str) -> Vec<Spare> {
    let now = chrono::Utc::now().timestamp();
    let mut v: Vec<Spare> = std::fs::read(file(series)).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
    v.retain(|s| now - s.at < KEEP);
    v
}

fn applies(it: &Item) -> bool {
    it.kind == "episode" && !it.series_id.is_empty() && it.episode_end <= it.episode
}

/// Is there a subtitle on record that belongs to this episode's name?
pub fn has(it: &Item) -> bool {
    !applies(it) || load(&it.series_id).iter().any(|s| (s.season, s.episode) == (it.season, it.episode))
}

/// A subtitle that was found under this episode's name, but isn't what is said in its video.
pub fn keep(it: &Item, provider: &str, text: &str) {
    if !applies(it) {
        return;
    }
    let _one = LOCK.lock();
    let mut v = load(&it.series_id);
    if v.iter().any(|s| s.text == text) {
        return;
    }
    v.push(Spare { season: it.season, episode: it.episode, title: it.title.clone(), provider: provider.into(), text: text.into(), at: chrono::Utc::now().timestamp() });
    let extra = v.len().saturating_sub(MANY);
    v.drain(..extra);
    let _ = paths::write_atomic(&file(&it.series_id), &serde_json::to_vec(&v).unwrap_or_default());
}

fn parse(text: &str) -> SubFile {
    SubFile::parse(text, if text.trim_start().starts_with("[Script Info]") { "ass" } else { "srt" })
}

/// Which of these (subtitles of other episodes) is what is said in the video: its place in the list, and the share said.
fn best(words: &[(String, f64, f64)], spares: &[Spare], own: (i64, i64)) -> Option<(usize, f64)> {
    spares.iter().enumerate().filter(|(_, s)| (s.season, s.episode) != own)
        .map(|(i, s)| (i, wordalign::retime(&parse(&s.text), words).2.coverage))
        .filter(|x| x.1 >= SAME).max_by(|a, b| a.1.total_cmp(&b.1))
}

/// The subtitle that belongs to this video going by what is said in it, although it was found under another episode.
/// Only for videos that were listened to before.
pub fn find(it: &Item, video: &str) -> Option<(Spare, f64)> {
    if !applies(it) {
        return None;
    }
    let mut v = load(&it.series_id);
    if v.iter().all(|s| (s.season, s.episode) == (it.season, it.episode)) {
        return None;
    }
    let (i, share) = best(&deep::heard(video)?, &v, (it.season, it.episode))?;
    Some((v.swap_remove(i), share))
}

/// How the result says it.
pub fn note(s: &Spare) -> String {
    let name = if s.title.is_empty() { String::new() } else { format!(", “{}”", s.title.replace(['(', ')'], "")) };
    format!("the video has the wrong name: going by what is said, it is season {} episode {}{name}", s.season, s.episode)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_episode_by_what_is_said() {
        let line = |e: usize, i: usize| {
            let w = ["river", "castle", "engine", "purple", "window", "doctor", "basket", "thunder", "ladder", "market", "silver", "garden", "pirate"];
            format!("{} {} {} number {} {}", w[(i * 3 + e) % 13], w[(i * 5 + e * 2) % 13], w[(i * 7 + e * 4 + 1) % 13], i * 17 + e * 1000, w[(i + e * 6) % 13])
        };
        let sub = |e: usize| (0..120).map(|i| format!("{}\n{} --> {}\n{}\n\n", i + 1, crate::subs::fmt_srt(i as i64 * 5000), crate::subs::fmt_srt(i as i64 * 5000 + 3000), line(e, i))).collect::<String>();
        let spare = |e: i64| Spare { season: 2, episode: e, title: format!("Part {e} (1)"), provider: "Test".into(), text: sub(e as usize), at: 0 };
        let said = |e: usize| (0..120).flat_map(|i| line(e, i).split(' ').enumerate().map(|(k, w)| (w.to_string(), i as f64 * 5.0 + 1.0 + k as f64 * 0.4, i as f64 * 5.0 + 1.3 + k as f64 * 0.4)).collect::<Vec<_>>()).collect::<Vec<_>>();
        let all = [spare(1), spare(2), spare(3)];
        // the file named episode 2 holds episode 3
        let (i, share) = best(&said(3), &all, (2, 2)).unwrap();
        assert!(i == 2 && share > 0.8, "{i} {share}");
        assert!(best(&said(2), &all, (2, 2)).is_none(), "its own name's subtitle isn't a mix-up");
        assert!(best(&said(7), &all, (2, 2)).is_none());
        assert_eq!(note(&all[2]), "the video has the wrong name: going by what is said, it is season 2 episode 3, “Part 3 1”");
    }
}
