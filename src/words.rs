//! The words the picture reader wasn't sure of, with the picture from the disc, so a person can settle them on the
//! page. Kept in the data folder (`words`), one file per video; gone once everything in it is settled.
use std::path::{Path, PathBuf};

use base64::Engine;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::history::HISTORY;
use crate::library::LIBRARY;
use crate::subs::{fmt_srt, Cue, SubFile};
use crate::{jobs, paths};

/// One doubtful spot.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Doubt {
    #[serde(default)]
    pub key: usize,
    pub start: i64,
    pub end: i64,
    /// what isn't certain
    pub word: String,
    /// the whole line as it was saved ("" when it was left out)
    pub text: String,
    /// the picture, as a PNG in base64
    pub png: String,
}

#[derive(Serialize, Deserialize)]
struct File {
    title: String,
    subtitle: String,
    items: Vec<Doubt>,
}

pub fn encode(png: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(png)
}

fn file(id: &str) -> Option<PathBuf> {
    (!id.is_empty() && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')).then(|| paths::sub("words").join(format!("{id}.json")))
}

fn load(id: &str) -> Option<File> {
    serde_json::from_slice(&std::fs::read(file(id)?).ok()?).ok()
}

/// The kept words of a video as they are on disk, to put back when an answer is taken back.
pub fn raw(id: &str) -> Option<Vec<u8>> {
    std::fs::read(file(id)?).ok()
}

pub fn put_raw(id: &str, data: Option<&[u8]>) {
    let Some(f) = file(id) else { return };
    let r = match data {
        Some(d) => paths::write_atomic(&f, d),
        None if f.exists() => std::fs::remove_file(&f),
        None => Ok(()),
    };
    if let Err(e) = r {
        tracing::warn!("couldn't put the unclear words back: {e}");
    }
}

/// The subtitle the kept words are about, if it's still that one.
pub fn subtitle(id: &str) -> Option<PathBuf> {
    Some(subtitle_of(id, &load(id)?)?.1)
}

/// Remember the doubts of a subtitle just read (none: forget older ones).
pub fn keep(id: &str, title: &str, subtitle: &str, mut items: Vec<Doubt>) {
    let Some(f) = file(id) else { return };
    if items.is_empty() {
        let _ = std::fs::remove_file(f);
        return;
    }
    // several words of one line are one question: the whole line is on show
    items = items.into_iter().fold(vec![], |mut v: Vec<Doubt>, d| {
        match v.last_mut().filter(|l| l.start == d.start && l.text == d.text && !d.text.is_empty()) {
            Some(l) => l.word = format!("{}  {}", l.word, d.word),
            None => v.push(d),
        }
        v
    });
    items.iter_mut().enumerate().for_each(|(i, d)| d.key = i);
    let data = serde_json::to_vec(&File { title: title.into(), subtitle: subtitle.into(), items }).unwrap_or_default();
    if let Err(e) = paths::write_atomic(&f, &data) {
        tracing::warn!("couldn't keep the unclear words of {title}: {e}");
    }
}

/// Where the subtitle is, if it is still the one these words are about.
fn subtitle_of(id: &str, f: &File) -> Option<(String, PathBuf)> {
    let video = LIBRARY.get(id)?.path?;
    let sub = Path::new(&video).parent()?.join(&f.subtitle);
    let e = HISTORY.find(&video, id)?;
    (e.how == "picture" && e.subtitle == f.subtitle && crate::history::file_key(&sub) == e.sub_key).then_some((video, sub))
}

/// Every video with words to settle: id, title, how many.
pub fn list() -> Vec<Value> {
    let mut v: Vec<(String, Value)> = std::fs::read_dir(paths::sub("words")).into_iter().flatten().flatten().filter_map(|e| {
        let id = e.path().file_stem()?.to_string_lossy().to_string();
        let f = load(&id)?;
        if subtitle_of(&id, &f).is_none() {
            // replaced or deleted since. (An unreachable drive looks the same, so only clear up when the video is there.)
            if LIBRARY.get(&id).and_then(|i| i.path).map(|p| Path::new(&p).exists()).unwrap_or(false) {
                let _ = std::fs::remove_file(e.path());
            }
            return None;
        }
        let order = LIBRARY.get(&id).map(|i| format!("{}{:04}{:05}", i.series_title, i.season, i.episode)).unwrap_or_default();
        Some((order, json!({"item_id": id, "title": f.title, "count": f.items.len()})))
    }).collect();
    v.sort_by(|a, b| a.0.cmp(&b.0));
    v.into_iter().map(|x| x.1).collect()
}

pub fn of(id: &str) -> Option<Value> {
    let f = load(id)?;
    subtitle_of(id, &f)?;
    let items: Vec<Value> = f.items.iter().map(|d| {
        let mut v = json!(d);
        v["maybe"] = json!(guesses(&d.text, &d.word));
        v
    }).collect();
    Some(json!({"title": f.title, "items": items}))
}

/// What a doubtful line could say instead: the word that isn't one, with a letter that is easily misread put right.
/// Nothing for a word that is in the dictionary: then there is nothing to go by.
fn guesses(text: &str, doubted: &str) -> Vec<String> {
    let tidy = |w: &str| w.replace("<i>", "").replace("</i>", "");
    let mut out: Vec<(usize, String)> = vec![];
    for w in doubted.split_whitespace().map(tidy) {
        let c: Vec<char> = w.chars().collect();
        if c.len() < 2 || c.len() > 24 || crate::ocr::known(w.trim_matches(|c: char| !c.is_alphanumeric())) || !text.contains(&w) {
            continue;
        }
        let mut tries: Vec<String> = vec![];
        let mut with = |i: usize, n: usize, new: &str| tries.push(c[..i].iter().collect::<String>() + new + &c[i + n..].iter().collect::<String>());
        for i in 0..c.len() {
            const LIKE: &[(&str, &str)] = &[("l", "I"), ("l", "!"), ("l", "i"), ("l", "t"), ("I", "l"), ("I", "!"), ("i", "l"), ("i", "!"), ("!", "l"), ("!", "I"), ("1", "l"), ("1", "I"), ("|", "I"),
                ("|", "l"), ("0", "O"), ("0", "o"), ("O", "o"), ("c", "e"), ("e", "c"), ("o", "c"), ("c", "o"), ("rn", "m"), ("m", "rn"), ("vv", "w"), ("ii", "u"), ("u", "ii"), ("t", "l"), ("t", "f"), ("f", "t"),
                ("h", "b"), ("b", "h"), ("n", "u"), ("u", "n"), ("5", "s"), ("5", "S"), ("a", "o"), ("o", "a"), ("e", "o"), ("o", "e")];
            for (bad, good) in LIKE {
                let n = bad.chars().count();
                if i + n <= c.len() && c[i..i + n].iter().collect::<String>() == *bad {
                    with(i, n, good);
                }
            }
            if i + 1 < c.len() {
                if c[i] == c[i + 1] {
                    with(i, 1, "");
                } else {
                    with(i, 2, &format!("{}{}", c[i + 1], c[i]));
                }
            }
        }
        for t in tries {
            let core = t.trim_matches(|c: char| !c.is_alphanumeric());
            let line = text.replacen(&w, &t, 1);
            // no capital in the middle of a word ("willI"), unless the whole word is in capitals
            let odd = core.chars().skip(1).any(|c| c.is_uppercase()) && core.chars().any(|c| c.is_lowercase());
            if let (true, Some(r)) = (core.chars().count() >= 2 && !odd && t.chars().all(|c| !c.is_ascii_digit()), crate::ocr::common(core)) {
                if out.iter().all(|x| x.1 != line) {
                    out.push((r, line));
                }
            }
        }
    }
    out.sort_by_key(|x| x.0);
    out.truncate(3);
    out.into_iter().map(|x| x.1).collect()
}

/// Settle one: `text` is the line as it should be, None when it's right as it is. Returns how many are left.
pub fn settle(id: &str, key: usize, text: Option<&str>) -> Result<usize, String> {
    let mut f = load(id).ok_or("these words were settled already")?;
    let (video, sub) = subtitle_of(id, &f).ok_or("the subtitle was changed or replaced since it was read")?;
    let Some(d) = f.items.iter().find(|d| d.key == key).cloned() else { return Ok(f.items.len()) };
    let mut changed = false;
    if let Some(new) = text.map(|t| t.replace("\r\n", "\n").trim().to_string()).filter(|t| *t != d.text) {
        let mut srt = crate::subs::read_file(&sub).map_err(|e| format!("couldn't read the subtitle ({e})"))?;
        apply(&mut srt, &d, &new)?;
        let tmp = sub.with_file_name(format!(".captionarr-tmp-words-{}.srt", crate::auth::hex(&crate::web::sha1_bytes(id.as_bytes()))));
        std::fs::write(&tmp, srt.write(&|_| true)).map_err(|e| format!("couldn't write the subtitle ({e})"))?;
        jobs::swap(&tmp, &sub)?;
        HISTORY.touched(&video, id, &sub);
        // the same line elsewhere got the same text
        f.items.iter_mut().filter(|x| x.text == d.text && !d.text.is_empty()).for_each(|x| x.text = new.clone());
        changed = true;
    }
    f.items.retain(|x| x.key != key);
    let left = f.items.len();
    if left == 0 {
        if let Some(p) = file(id) {
            let _ = std::fs::remove_file(p);
        }
        LIBRARY.mark_synced(id, true).map_err(|e| e.to_string())?;
    } else if let Some(p) = file(id) {
        paths::write_atomic(&p, &serde_json::to_vec(&f).unwrap_or_default()).map_err(|e| e.to_string())?;
    }
    if changed {
        if let Some(it) = LIBRARY.get(id) {
            jobs::refresh_jellyfin(&it);
        }
    }
    Ok(left)
}

/// Put the new text on the line, and on any other with exactly the same words. A line that was left out is added.
fn apply(srt: &mut SubFile, d: &Doubt, new: &str) -> Result<(), String> {
    if d.text.is_empty() {
        if !new.is_empty() {
            srt.cues.push(Cue { start: d.start, end: d.end.max(d.start + 500), text: new.into() });
        }
        return Ok(());
    }
    let mut n = 0;
    for c in srt.cues.iter_mut().filter(|c| c.text == d.text) {
        c.text = new.into();
        n += 1;
    }
    if n == 0 {
        return Err(format!("the line at {} isn't in the subtitle any more", fmt_srt(d.start)));
    }
    if new.is_empty() {
        srt.cues.retain(|c| !c.text.is_empty());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guesses_are_words() {
        assert_eq!(guesses("Yes, it willl", "willl"), ["Yes, it will", "Yes, it will!"]);
        assert_eq!(guesses("Say helIo", "helIo"), ["Say hello"]);
        assert!(guesses("--Asta...", "--Asta...").len() <= 4);
        assert!(guesses("Yes, it will", "will").is_empty(), "a real word: nothing to go by");
        assert!(guesses("", "?").is_empty());
    }

    #[test]
    fn fixes_go_to_the_right_line() {
        let mut s = SubFile::parse("1\n00:00:01,000 --> 00:00:02,000\nThat's allt\n\n2\n00:00:03,000 --> 00:00:04,000\nHi\n\n3\n00:00:05,000 --> 00:00:06,000\nThat's allt\n", "srt");
        let d = |text: &str| Doubt { key: 0, start: 2500, end: 2800, word: "allt".into(), text: text.into(), png: String::new() };
        apply(&mut s, &d("That's allt"), "That's all!").unwrap();
        apply(&mut s, &d(""), "SHOP").unwrap();
        assert!(apply(&mut s, &d("gone"), "x").is_err());
        let out = SubFile::parse(&s.write(&|_| true), "srt");
        assert_eq!(out.cues.iter().map(|c| c.text.as_str()).collect::<Vec<_>>(), ["That's all!", "SHOP", "Hi", "That's all!"]);
    }
}
