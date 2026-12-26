//! Reading and writing .srt / .ass / .ssa subtitles. Only the timestamps are ever changed: every line's text
//! (and, for .ass, every other field and section) is written back exactly as it was.
use regex::Regex;
use std::sync::LazyLock;

#[derive(Clone, Debug)]
pub struct Cue {
    pub start: i64, // milliseconds
    pub end: i64,
    pub text: String,
}

#[derive(Clone, Debug)]
enum Piece {
    Raw(String),
    Cue(usize), // index into cues
}

/// A parsed subtitle file that can be written back with new times.
#[derive(Clone, Debug)]
pub struct SubFile {
    pub format: Format,
    pub cues: Vec<Cue>,
    pieces: Vec<Piece>,          // .ass: the file, line by line; .srt: unused
    ass_fields: Vec<(usize, usize, usize)>, // .ass: per cue (text index, start field, end field) – unused for srt
    ass_lines: Vec<Vec<String>>, // .ass: per cue the comma-split Dialogue fields
    ass_prefix: Vec<String>,     // .ass: "Dialogue: " / "Comment: "
    ass_sign: Vec<bool>,         // .ass: per cue, its style is one for signs or songs
    ass_style: Vec<String>,      // .ass: per cue, the name of its style
    slanted: std::collections::HashSet<String>, // .ass: styles in italics
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Format {
    Srt,
    Ass,
}

static SRT_TIME: LazyLock<Regex> = LazyLock::new(|| {
    // also the shapes other tools write: no hours (WebVTT), no fraction, a minus sign from a shift too far
    let t = r"(-?)(?:(\d+):)?(\d{1,3}):(\d{1,2})(?:\s?[,.:](\d{1,3}))?";
    Regex::new(&format!(r"^\s*{t}\s*-{{1,3}}>\s*{t}")).unwrap()
});

/// A "start --> end" line, in ms.
fn srt_times(line: &str) -> Option<(i64, i64)> {
    if !line.contains("->") {
        return None;
    }
    let c = SRT_TIME.captures(line)?;
    let g = |i: usize| c.get(i).map(|m| m.as_str()).unwrap_or("");
    let t = |i: usize| ms(g(i + 1), g(i + 2), g(i + 3), g(i + 4)) * if g(i).is_empty() { 1 } else { -1 };
    Some((t(1), t(6)))
}

fn ms(h: &str, m: &str, s: &str, f: &str) -> i64 {
    let frac: i64 = f.parse().unwrap_or(0);
    let frac = match f.len() {
        1 => frac * 100,
        2 => frac * 10,
        _ => frac,
    };
    h.parse::<i64>().unwrap_or(0) * 3_600_000 + m.parse::<i64>().unwrap_or(0) * 60_000 + s.parse::<i64>().unwrap_or(0) * 1000 + frac
}

pub fn fmt_srt(t: i64) -> String {
    let t = t.max(0);
    format!("{:02}:{:02}:{:02},{:03}", t / 3_600_000, t / 60_000 % 60, t / 1000 % 60, t % 1000)
}

fn fmt_ass(t: i64) -> String {
    let cs = (t.max(0) + 5) / 10;
    format!("{}:{:02}:{:02}.{:02}", cs / 360_000, cs / 6000 % 60, cs / 100 % 60, cs % 100)
}

fn parse_ass_time(s: &str) -> Option<i64> {
    let mut p = s.trim().split(':');
    let h: i64 = p.next()?.parse().ok()?;
    let m: i64 = p.next()?.parse().ok()?;
    let rest = p.next()?;
    let (sec, frac) = rest.split_once('.').unwrap_or((rest, "0"));
    let frac_ms = match frac.len() {
        0 => 0,
        1 => frac.parse::<i64>().ok()? * 100,
        2 => frac.parse::<i64>().ok()? * 10,
        _ => frac.get(..3)?.parse::<i64>().ok()?,
    };
    Some(h * 3_600_000 + m * 60_000 + sec.parse::<i64>().ok()? * 1000 + frac_ms)
}

impl SubFile {
    pub fn parse(text: &str, ext: &str) -> SubFile {
        let text = text.trim_start_matches('\u{feff}');
        if ext.eq_ignore_ascii_case("ass") || ext.eq_ignore_ascii_case("ssa") || text.trim_start().starts_with("[Script Info]") {
            Self::parse_ass(text)
        } else {
            Self::parse_srt(text)
        }
    }

    fn parse_srt(text: &str) -> SubFile {
        let norm = text.replace("\r\n", "\n").replace('\r', "\n");
        let mut cues = vec![];
        let lines: Vec<&str> = norm.split('\n').collect();
        let mut i = 0;
        // where a cue ends: at the next time line, or at the number just before it
        let next_cue = |j: usize| lines.get(j).map(|l| srt_times(l).is_some()).unwrap_or(false);
        while i < lines.len() {
            let Some((start, end)) = srt_times(lines[i]) else {
                i += 1;
                continue;
            };
            let mut j = i + 1;
            let mut body = vec![];
            while j < lines.len() && !next_cue(j) {
                let number = !lines[j].trim().is_empty() && lines[j].trim().chars().all(|c| c.is_ascii_digit());
                if number && next_cue(j + 1) {
                    break;
                }
                // a blank line inside the text isn't allowed in .srt and would cut off the rest: leave it out
                if !lines[j].trim().is_empty() {
                    body.push(lines[j]);
                }
                j += 1;
            }
            cues.push(Cue { start, end, text: body.join("\n") });
            i = j;
        }
        SubFile { format: Format::Srt, cues, pieces: vec![], ass_fields: vec![], ass_lines: vec![], ass_prefix: vec![], ass_sign: vec![], ass_style: vec![], slanted: Default::default() }
    }

    fn parse_ass(text: &str) -> SubFile {
        let mut pieces = vec![];
        let mut cues = vec![];
        let mut fields_idx = vec![];
        let mut ass_lines = vec![];
        let mut prefixes = vec![];
        let mut signs = vec![];
        let mut styles = vec![];
        let mut slanted = std::collections::HashSet::new();
        let mut italic_at: Option<usize> = None;
        let mut fmt_style = Some(3usize);
        let (mut fmt_start, mut fmt_end, mut fmt_text, mut nfields) = (1usize, 2usize, 9usize, 10usize);
        let mut in_events = false;
        for line in text.split_inclusive('\n') {
            let body = line.trim_end_matches(['\n', '\r']);
            let t = body.trim_start();
            if t.starts_with('[') {
                in_events = t.eq_ignore_ascii_case("[events]");
            }
            if in_events && t.to_lowercase().starts_with("format:") {
                let names: Vec<String> = t[7..].split(',').map(|s| s.trim().to_lowercase()).collect();
                nfields = names.len();
                let last = nfields - 1;
                fmt_start = names.iter().position(|n| n == "start").unwrap_or(1).min(last);
                fmt_end = names.iter().position(|n| n == "end").unwrap_or(2).min(last);
                fmt_style = names.iter().position(|n| n == "style");
                fmt_text = names.iter().position(|n| n == "text").unwrap_or(nfields - 1);
            }
            if !in_events && t.to_lowercase().starts_with("format:") {
                italic_at = t[7..].split(',').position(|n| n.trim().eq_ignore_ascii_case("italic"));
            }
            if let (false, Some(k), Some(v)) = (in_events, italic_at, t.strip_prefix("Style:")) {
                let f: Vec<&str> = v.split(',').map(|x| x.trim()).collect();
                if f.get(k).map(|x| *x != "0" && !x.is_empty()).unwrap_or(false) {
                    slanted.insert(f[0].to_string());
                }
            }
            let is_dialogue = t.starts_with("Dialogue:");
            if in_events && (is_dialogue || t.starts_with("Comment:")) {
                let (prefix, rest) = t.split_once(':').unwrap();
                let parts: Vec<String> = rest.trim_start().splitn(nfields, ',').map(String::from).collect();
                if parts.len() == nfields {
                    if let (Some(s), Some(e)) = (parse_ass_time(&parts[fmt_start]), parse_ass_time(&parts[fmt_end])) {
                        let idx = ass_lines.len();
                        let ending = &line[body.len()..];
                        pieces.push(Piece::Cue(idx));
                        pieces.push(Piece::Raw(ending.to_string()));
                        fields_idx.push((fmt_text, fmt_start, fmt_end));
                        ass_lines.push(parts.clone());
                        prefixes.push(format!("{prefix}: "));
                        signs.push(fmt_style.map(|k| SIGN_STYLE.is_match(&parts[k])).unwrap_or(false));
                        styles.push(fmt_style.map(|k| parts[k].trim().trim_start_matches('*').to_string()).unwrap_or_default());
                        // comments keep their slot but aren't shown, so they never take part in syncing
                        cues.push(Cue { start: s, end: e, text: if is_dialogue { parts[fmt_text].clone() } else { String::new() } });
                        continue;
                    }
                }
            }
            pieces.push(Piece::Raw(line.to_string()));
        }
        SubFile { format: Format::Ass, cues, pieces, ass_fields: fields_idx, ass_lines, ass_prefix: prefixes, ass_sign: signs, ass_style: styles, slanted }
    }

    /// Cues that are shown (not .ass comments), with their index.
    pub fn visible(&self) -> impl Iterator<Item = (usize, &Cue)> {
        self.cues.iter().enumerate().filter(move |(i, c)| self.format == Format::Srt || !c.text.is_empty() || self.ass_prefix[*i].starts_with('D'))
    }

    /// Write the file back. `keep(i)` false drops a cue (srt only).
    pub fn write(&self, keep: &dyn Fn(usize) -> bool) -> String {
        match self.format {
            Format::Srt => {
                let mut order: Vec<usize> = (0..self.cues.len()).filter(|i| keep(*i)).collect();
                order.sort_by_key(|i| (self.cues[*i].start, *i));
                let mut out = String::new();
                for (n, i) in order.iter().enumerate() {
                    let c = &self.cues[*i];
                    out += &format!("{}\n{} --> {}\n{}\n\n", n + 1, fmt_srt(c.start), fmt_srt(c.end.max(c.start)), c.text);
                }
                out
            }
            Format::Ass => {
                let mut out = String::new();
                for p in &self.pieces {
                    match p {
                        Piece::Raw(s) => out += s,
                        Piece::Cue(i) => {
                            let (_, fs, fe) = self.ass_fields[*i];
                            let mut parts = self.ass_lines[*i].clone();
                            parts[fs] = fmt_ass(self.cues[*i].start);
                            parts[fe] = fmt_ass(self.cues[*i].end.max(self.cues[*i].start));
                            out += &self.ass_prefix[*i];
                            out += &parts.join(",");
                        }
                    }
                }
                out
            }
        }
    }

    pub fn style_of(&self, i: usize) -> &str {
        self.ass_style.get(i).map(|s| s.as_str()).unwrap_or("")
    }

    /// Is this cue's style in italics?
    pub fn slanted(&self, i: usize) -> bool {
        self.slanted.contains(self.style_of(i))
    }

    pub fn shift(&mut self, delta_ms: i64) {
        for c in &mut self.cues {
            c.start += delta_ms;
            c.end += delta_ms;
        }
    }

    pub fn scale(&mut self, ratio: f64) {
        for c in &mut self.cues {
            c.start = (c.start as f64 * ratio).round() as i64;
            c.end = (c.end as f64 * ratio).round() as i64;
        }
    }

    /// Indexes of the lines people say: visible, with text, and in .ass files not a typeset sign, karaoke lyric
    /// or drawing (those sit on top of the dialogue and nobody says them).
    pub fn spoken(&self) -> Vec<usize> {
        let text: Vec<usize> = self.visible().filter(|(_, c)| !c.text.trim().is_empty()).map(|(i, _)| i).collect();
        if self.format == Format::Srt {
            return text;
        }
        let said: Vec<usize> = text.iter().copied().filter(|&i| !self.ass_sign[i] && !is_typeset(&self.cues[i].text)).collect();
        // some files place every line on screen by hand: then those are the dialogue
        // (counted by different texts: one animated sign can be hundreds of lines)
        let texts = |v: &[usize]| v.iter().map(|&i| TAGS.replace_all(&self.cues[i].text, "").trim().to_string()).collect::<std::collections::HashSet<_>>().len();
        if texts(&said) * 10 < texts(&text) {
            let undrawn = |i: &usize| !DRAWN.is_match(&self.cues[*i].text);
            return text.into_iter().filter(undrawn).collect();
        }
        said
    }

    /// Lines that start more than half a second before the previous one ends ("piled up").
    pub fn overlaps(&self) -> usize {
        let mut v: Vec<&Cue> = self.spoken().into_iter().map(|i| &self.cues[i]).collect();
        if self.format == Format::Ass {
            v.sort_by_key(|c| (c.start, c.end)); // .ass lines are often listed by style, not by time
            v.dedup_by_key(|c| (c.start, c.end));
        }
        v.windows(2).filter(|w| w[1].start < w[0].end - 500).count()
    }

    pub fn spans(&self) -> Vec<(i64, i64)> {
        self.spoken().into_iter().map(|i| (self.cues[i].start, self.cues[i].end)).collect()
    }
}

static TYPESET: std::sync::LazyLock<regex::Regex> =
    std::sync::LazyLock::new(|| regex::Regex::new(r"\\(pos|move|org|clip|iclip|p[1-9]|k[fo]?\d|K\d|fr[xyz]?-?\d)").unwrap());

static TAGS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\{[^}]*\}").unwrap());
static DRAWN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\\(p[1-9]|k[fo]?\d|K\d)").unwrap());
/// names of styles used for on-screen text and songs ("Signs", "OP Romaji", "Ending", "Karaoke")
static SIGN_STYLE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)(^|[^a-z])(signs?|songs?|op|ed|opening|ending|karaoke|kara|lyrics?|romaji|kanji|title|credits?|typeset(ting)?)([^a-z]|$)").unwrap());

/// An .ass line placed or drawn on screen (a sign), or a karaoke song line.
pub fn is_typeset(text: &str) -> bool {
    TYPESET.is_match(text)
}

pub fn read_file(path: &std::path::Path) -> anyhow::Result<SubFile> {
    let raw = std::fs::read(path)?;
    let text = crate::providers::to_utf8(&raw);
    let ext = path.extension().map(|e| e.to_string_lossy().to_string()).unwrap_or_default();
    Ok(SubFile::parse(&text, &ext))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn srt_roundtrip_shift() {
        let t = "1\n00:00:01,000 --> 00:00:02,500\n<i>Hello</i>\nthere\n\n2\n00:01:00,250 --> 00:01:01,000\nBye\n";
        let mut s = SubFile::parse(t, "srt");
        assert_eq!(s.cues.len(), 2);
        assert_eq!(s.cues[1].start, 60_250);
        s.shift(-1500);
        let out = s.write(&|_| true);
        assert!(out.contains("00:00:00,000 --> 00:00:01,000\n<i>Hello</i>\nthere"));
        assert!(out.contains("00:00:58,750 --> 00:00:59,500\nBye"));
    }

    #[test]
    fn odd_srt_files_keep_every_line() {
        // no fraction, WebVTT times, a blank line inside the text, a missing blank line, a minus sign, no text
        let t = "WEBVTT\n\n00:00:01 --> 00:00:02\nOne\n\n00:03.500 --> 00:04.000 align:left\nTwo\n\nstill two\n3\n00:00:05,000 -> 00:00:06,000\n1984\n4\n-00:00:01,500 --> 00:00:07,000\nFour\n\n5\n00:00:09,000 --> 00:00:09,500\n\n6\n00:00:10,000 --> 00:00:11,000\nSix";
        let s = SubFile::parse(t, "srt");
        let got: Vec<(i64, i64, &str)> = s.cues.iter().map(|c| (c.start, c.end, c.text.as_str())).collect();
        assert_eq!(got, [(1000, 2000, "One"), (3500, 4000, "Two\nstill two"), (5000, 6000, "1984"), (-1500, 7000, "Four"), (9000, 9500, ""), (10000, 11000, "Six")]);
    }

    #[test]
    fn odd_ass_files_do_not_panic() {
        for t in ["[Events]\nFormat: Text\nDialogue: 0:00:01.,x", "[Events]\nFormat:\nDialogue: 1", "[Events]\nDialogue: 0,0:00:01.,0:00:02.é12,Default,,0,0,0,,Hi",
                  "[Events]\nFormat: Start, End\nDialogue: 0:00:01.00,0:00:02.00"] {
            let s = SubFile::parse(t, "ass");
            s.spans();
            s.write(&|_| true);
        }
    }

    #[test]
    fn signs_and_songs_are_not_dialogue() {
        let line = |style: &str, t: i64, text: &str| format!("Dialogue: 0,{},{},{style},,0,0,0,,{text}\n", fmt_ass(t), fmt_ass(t + 1000));
        let head = "[Events]\nFormat: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n";
        let t = format!("{head}{}{}{}{}", line("Default", 1000, "Hi"), line("Signs", 2000, "SHOP"), line("OP - Romaji", 3000, "la la"), line("Top", 4000, "Edited"));
        assert_eq!(SubFile::parse(&t, "ass").spoken(), [0, 3]);
        // every line placed by hand: still a dialogue subtitle
        let t = format!("{head}{}", (0..30).map(|i| line("Default", i * 2000, "{\\pos(1,2)}Hi")).collect::<String>());
        assert_eq!(SubFile::parse(&t, "ass").spoken().len(), 30);
    }

    #[test]
    fn ass_keeps_everything_but_times() {
        let t = "[Script Info]\nTitle: x\n\n[Events]\nFormat: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\nDialogue: 0,0:00:01.00,0:00:02.50,Default,,0,0,0,,{\\i1}Hi, you{\\i0}\nComment: 0,0:00:03.00,0:00:04.00,Default,,0,0,0,,note\r\n";
        let mut s = SubFile::parse(t, "ass");
        assert_eq!(s.cues.len(), 2);
        s.shift(1000);
        let out = s.write(&|_| true);
        assert!(out.contains("Dialogue: 0,0:00:02.00,0:00:03.50,Default,,0,0,0,,{\\i1}Hi, you{\\i0}\n"));
        assert!(out.contains("Comment: 0,0:00:04.00,0:00:05.00,Default,,0,0,0,,note\r\n"));
        assert!(out.starts_with("[Script Info]\nTitle: x\n"));
    }
}
