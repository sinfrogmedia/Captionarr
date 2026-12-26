//! .ass / .ssa -> .srt, for TVs and players that only show plain subtitles.
//! * Every line people say stays, with its times, line breaks and italics.
//! * Signs are often hundreds of animation steps of the same words: they become one line for as long as they show.
//! * Drawings go, and so do song lines that aren't in English when the dialogue is (romaji next to its translation).
//! * No two lines are on screen as separate entries at once (many TVs then show only one): they are joined.
use std::collections::{BTreeMap, HashMap};
use std::sync::LazyLock;

use regex::Regex;

use crate::subs::{fmt_srt, SubFile};

#[derive(Debug, Default)]
pub struct Report {
    pub said: usize,
    pub signs: usize,
    pub songs_left_out: usize,
}

static DRAWING: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\\p[1-9]").unwrap());
static SONG_STYLE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)(^|[^a-z])(songs?|op|ed|opening|ending|karaoke|kara|lyrics?|romaji|kanji|insert)([^a-z]|$)").unwrap());
static WORD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[\p{L}']+").unwrap());

#[derive(Clone)]
struct Shown {
    start: i64,
    end: i64,
    text: String,
    sign: bool,
}

/// The text without its codes; slanted parts in <i>…</i>, as .srt has it.
fn plain(raw: &str, slanted: bool) -> String {
    let mut runs: Vec<(bool, String)> = vec![(slanted, String::new())];
    let mut rest = raw;
    while !rest.is_empty() {
        if rest.starts_with('{') {
            if let Some(z) = rest.find('}') {
                let mut now = runs.last().unwrap().0;
                for code in rest[1..z].split('\\').skip(1) {
                    match code.trim() {
                        "i1" => now = true,
                        "i0" => now = false,
                        "i" | "r" => now = slanted,
                        _ => {}
                    }
                }
                if now != runs.last().unwrap().0 {
                    runs.push((now, String::new()));
                }
                rest = &rest[z + 1..];
                continue;
            }
        }
        let out = &mut runs.last_mut().unwrap().1;
        if let Some(r) = rest.strip_prefix("\\N") {
            out.push('\n');
            rest = r;
        } else if let Some(r) = rest.strip_prefix("\\n").or_else(|| rest.strip_prefix("\\h")) {
            out.push(' ');
            rest = r;
        } else {
            let c = rest.chars().next().unwrap();
            out.push(c);
            rest = &rest[c.len_utf8()..];
        }
    }
    let any = |i: bool| runs.iter().any(|r| r.0 == i && !r.1.trim().is_empty());
    let whole = any(true) && !any(false);
    let joined: String = runs.iter().map(|(i, t)| if *i && !whole && !t.trim().is_empty() {
        // the spaces and breaks around it stay outside
        let core = t.trim();
        let a = t.find(core).unwrap_or(0);
        format!("{}<i>{core}</i>{}", &t[..a], &t[a + core.len()..])
    } else { t.clone() }).collect();
    let tidy: Vec<String> = joined.lines().map(|l| l.split_whitespace().collect::<Vec<_>>().join(" ")).filter(|l| !l.is_empty()).collect();
    let t = tidy.join("\n");
    if whole && !t.is_empty() { format!("<i>{t}</i>") } else { t }
}

fn one_line(t: &str) -> String {
    t.replace("<i>", "").replace("</i>", "").split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Share of the words that are English ones.
fn english(texts: &[&str]) -> f64 {
    let (mut n, mut yes) = (0, 0);
    for t in texts {
        for w in WORD.find_iter(&one_line(t).replace('’', "'")) {
            n += 1;
            yes += crate::ocr::known(w.as_str()) as usize;
        }
    }
    if n == 0 { 0.0 } else { yes as f64 / n as f64 }
}

/// The .srt text of an .ass file. Err when nothing sensible is left, or a spoken line would be lost.
pub fn convert(file: &SubFile) -> Result<(String, Report), String> {
    let mut report = Report::default();
    let spoken: std::collections::HashSet<usize> = file.spoken().into_iter().collect();
    let mut shown: Vec<Shown> = vec![];
    let mut signs: BTreeMap<String, Vec<(i64, i64)>> = BTreeMap::new();
    let mut songs: HashMap<String, Vec<Shown>> = HashMap::new();
    for (i, c) in file.visible() {
        if c.end <= c.start || DRAWING.is_match(&c.text) {
            continue;
        }
        let style = file.style_of(i);
        let text = plain(&c.text, file.slanted(i));
        if text.is_empty() {
            continue;
        }
        let s = Shown { start: c.start.max(0), end: c.end, text, sign: false };
        if spoken.contains(&i) {
            shown.push(s);
        } else if SONG_STYLE.is_match(style) {
            songs.entry(style.to_string()).or_default().push(s);
        } else {
            signs.entry(one_line(&s.text)).or_default().push((s.start, s.end));
        }
    }
    // layers of one line (outline, shadow) are the same words at the same time
    shown.sort_by(|a, b| (a.start, a.end, &a.text).cmp(&(b.start, b.end, &b.text)));
    shown.dedup_by(|a, b| a.start == b.start && a.end == b.end && a.text == b.text);
    report.said = shown.len();
    if shown.is_empty() {
        return Err("no spoken lines were found in it".into());
    }
    let said: Vec<String> = shown.iter().map(|s| s.text.clone()).collect();

    let dialogue_english = english(&said.iter().map(|s| s.as_str()).collect::<Vec<_>>()) > 0.8;
    for (_, mut lines) in songs {
        lines.sort_by_key(|s| (s.start, s.end));
        lines.dedup_by(|a, b| a.text == b.text && a.start <= b.end + 500 && { b.end = b.end.max(a.end); true });
        let letters: usize = lines.iter().map(|s| one_line(&s.text).chars().count()).sum();
        // karaoke cut into syllables can't be put together again
        let pieces = letters < lines.len() * 6;
        if pieces || (dialogue_english && english(&lines.iter().map(|s| s.text.as_str()).collect::<Vec<_>>()) < 0.8) {
            report.songs_left_out += lines.len();
        } else {
            shown.extend(lines);
        }
    }
    for (text, mut times) in signs {
        if text.chars().filter(|c| c.is_alphanumeric()).count() < 2 {
            continue; // a sign animated letter by letter
        }
        times.sort();
        let mut runs: Vec<(i64, i64)> = vec![];
        for (a, b) in times {
            match runs.last_mut() {
                Some(r) if a <= r.1 + 500 => r.1 = r.1.max(b),
                _ => runs.push((a, b)),
            }
        }
        report.signs += runs.len();
        shown.extend(runs.into_iter().map(|(start, end)| Shown { start, end: end.max(start + 700), text: text.clone(), sign: true }));
    }

    let cues = flatten(shown);
    let all: String = cues.iter().map(|c| format!("{}\n", c.2)).collect();
    if let Some(lost) = said.iter().find(|t| !all.contains(t.as_str())) {
        return Err(format!("the line \"{}\" would have been lost", one_line(lost)));
    }
    let srt = cues.iter().enumerate().map(|(n, (a, b, t))| format!("{}\n{} --> {}\n{}\n\n", n + 1, fmt_srt(*a), fmt_srt(*b), t)).collect();
    Ok((srt, report))
}

/// One entry at a time: where things overlap, an entry holds everything on screen, signs above what is said.
fn flatten(mut v: Vec<Shown>) -> Vec<(i64, i64, String)> {
    v.sort_by_key(|s| (s.start, s.end));
    // starts and ends that differ by a blink are the same moment
    let mut edges: Vec<i64> = v.iter().flat_map(|s| [s.start, s.end]).collect();
    edges.sort();
    edges.dedup();
    let mut moment: HashMap<i64, i64> = HashMap::new();
    let mut last = i64::MIN / 2;
    for e in edges {
        if e - last > 200 {
            last = e;
        }
        moment.insert(e, last);
    }
    for s in v.iter_mut() {
        let (a, b) = (moment[&s.start], moment[&s.end]);
        if b > a {
            (s.start, s.end) = (a, b);
        } else {
            // shorter than a blink itself: keep it as it is
            s.start = a;
            s.end = s.end.max(a + 1);
        }
    }
    let mut edges: Vec<i64> = v.iter().flat_map(|s| [s.start, s.end]).collect();
    edges.sort();
    edges.dedup();
    let mut out: Vec<(i64, i64, String)> = vec![];
    for w in edges.windows(2) {
        let on: Vec<&Shown> = v.iter().filter(|s| s.start <= w[0] && s.end >= w[1]).collect();
        if on.is_empty() {
            continue;
        }
        let mut lines: Vec<String> = vec![];
        let signs: Vec<&str> = on.iter().filter(|s| s.sign).map(|s| s.text.as_str()).collect();
        if !signs.is_empty() {
            lines.push(signs.join(" / "));
        }
        for s in on.iter().filter(|s| !s.sign) {
            if !lines.contains(&s.text) {
                lines.push(s.text.clone());
            }
        }
        let text = lines.join("\n");
        match out.last_mut() {
            Some(l) if l.1 == w[0] && l.2 == text && on.iter().all(|s| s.start < w[0]) => l.1 = w[1],
            _ => out.push((w[0], w[1], text)),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEAD: &str = "[V4+ Styles]\nFormat: Name, Fontname, Fontsize, Italic\nStyle: main,Arial,20,0\nStyle: thoughts,Arial,20,-1\n\n[Events]\nFormat: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n";
    fn d(a: &str, b: &str, style: &str, text: &str) -> String {
        format!("Dialogue: 0,0:00:{a},0:00:{b},{style},,0,0,0,,{text}\n")
    }
    fn srt(lines: &[String]) -> Vec<String> {
        let t = convert(&SubFile::parse(&format!("{HEAD}{}", lines.concat()), "ass")).unwrap().0;
        t.trim_end().split("\n\n").map(|c| c.splitn(2, '\n').nth(1).unwrap().to_string()).collect()
    }

    #[test]
    fn codes_and_slant() {
        assert_eq!(plain(r"{\an8\i1}Hello \Nthere,{\i0} you", false), "<i>Hello\nthere,</i> you");
        assert_eq!(plain(r"All of\Nit", true), "<i>All of\nit</i>");
        assert_eq!(plain(r"{\r\fad(0,100)}Plain {not closed", false), "Plain {not closed");
        assert_eq!(plain(r"{\i1}one {\i0}two", false), "<i>one</i> two");
    }

    #[test]
    fn signs_become_one_line_and_nothing_overlaps() {
        let mut l = vec![d("01.00", "03.00", "main", "First of all"), d("05.00", "08.00", "thoughts", "Where is he?")];
        for i in 0..40 {
            l.push(d(&format!("06.{:02}", i * 2), &format!("06.{:02}", i * 2 + 2), "Sign - Shop", &format!("{{\\pos({i},5)}}SHOP")));
        }
        l.push(d("06.00", "06.80", "Sign - Shop", "{\\p1}m 0 0 l 5 5"));
        assert_eq!(srt(&l), ["00:00:01,000 --> 00:00:03,000\nFirst of all", "00:00:05,000 --> 00:00:06,000\n<i>Where is he?</i>",
            "00:00:06,000 --> 00:00:06,800\nSHOP\n<i>Where is he?</i>", "00:00:06,800 --> 00:00:08,000\n<i>Where is he?</i>"]);
    }

    #[test]
    fn songs_stay_in_the_dialogues_language() {
        let l = [d("01.00", "03.00", "main", "This is the story"), d("10.00", "12.00", "OP Romaji", "Wakatteru wakatterun da"), d("10.00", "12.00", "OP English", "I know that")];
        assert_eq!(srt(&l), ["00:00:01,000 --> 00:00:03,000\nThis is the story", "00:00:10,000 --> 00:00:12,000\nI know that"]);
    }

    #[test]
    fn same_words_twice_in_a_row_stay_two_lines() {
        let l = [d("01.00", "03.00", "main", "No."), d("03.00", "05.00", "main", "No.")];
        assert_eq!(srt(&l).len(), 2);
        assert!(convert(&SubFile::parse(HEAD, "ass")).is_err());
    }
}
