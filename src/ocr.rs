//! Turns Blu-ray picture subtitles into an SRT with OCR (Tesseract), "perfect or nothing": every word has to be
//! a known word, a confident fix of a classic misread, a name read with high confidence, or confirmed by the
//! audio. A few words may stay doubtful: they are reported, so nobody takes the text for perfect.
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use crate::glyphs::{self, Font, Label, Line};
use crate::pgs::{self, Picture};
use crate::{paths, tools};

/// English words of film and TV subtitles, most common first -> rank
static WORDS: LazyLock<HashMap<&'static str, usize>> =
    LazyLock::new(|| include_str!("../assets/words-en.txt").lines().map(|l| l.trim()).filter(|l| !l.is_empty()).enumerate().map(|(i, w)| (w, i)).collect());

/// The OCR engine and its English model: next to the program (tesseract\), in the data folder, or installed.
pub fn engine() -> Option<(PathBuf, PathBuf)> {
    let exe = if cfg!(windows) { "tesseract.exe" } else { "tesseract" };
    let dirs = [paths::exe_dir().join("tesseract"), paths::sub("tools").join("tesseract")];
    let bin = dirs.iter().map(|d| d.join(exe)).find(|p| p.exists()).or_else(|| tools::find("tesseract"))?;
    let data = [paths::sub("models").join("tessdata"), bin.parent()?.join("tessdata"), PathBuf::from("/usr/share/tesseract-ocr/5/tessdata")]
        .into_iter()
        .find(|d| d.join("eng.traineddata").exists())?;
    Some((bin, data))
}

#[derive(Clone, Debug)]
struct Word {
    text: String,
    conf: f64,
    /// left, top, right, bottom in picture pixels
    at: (i32, i32, i32, i32),
}

#[derive(Debug, Default)]
pub struct Report {
    pub lines: usize,
    /// words the engine misread, corrected from the letter shapes / spelling
    pub fixed: Vec<(String, String)>,
    /// words confirmed or corrected by the audio
    pub heard: Vec<(String, String)>,
    /// words that aren't in the dictionary (names), accepted because every letter shape is certain
    pub names: Vec<String>,
    /// words that stayed doubtful, with their times (only a few: with many there is no result at all)
    pub doubts: Vec<String>,
    /// the same with their pictures, to be settled on the page
    pub to_settle: Vec<crate::words::Doubt>,
}

/// letters, digits, inner apostrophes and hyphens of a word ("I'm," -> "I'm")
fn core(w: &str) -> (&str, &str, &str) {
    let is_edge = |c: char| !c.is_alphanumeric();
    let start = w.find(|c: char| !is_edge(c)).unwrap_or(w.len());
    let end = w.rfind(|c: char| !is_edge(c)).map(|i| i + w[i..].chars().next().unwrap().len_utf8()).unwrap_or(start);
    (&w[..start], &w[start..end], &w[end..])
}

pub fn known(word: &str) -> bool {
    let low = word.to_lowercase().replace(['’', '‘'], "'");
    if low == "l" {
        return false; // always a misread I
    }
    if WORDS.contains_key(low.as_str()) {
        return true;
    }
    // contractions and hyphenated words: every part has to be known ("don't" -> don + t, "well-known")
    let parts: Vec<&str> = low.split(['\'', '-']).filter(|p| !p.is_empty()).collect();
    parts.len() > 1 && parts.iter().all(|p| *p != "l" && WORDS.contains_key(p))
}

/// How common a word is (0 = the most common), if it's one people use every day.
pub fn common(word: &str) -> Option<usize> {
    let low = word.to_lowercase().replace(['’', '‘'], "'");
    let parts: Vec<&str> = low.split(['\'', '-']).filter(|p| !p.is_empty()).collect();
    parts.iter().map(|p| WORDS.get(p).copied()).collect::<Option<Vec<_>>>()?.into_iter().max().filter(|r| *r < 25_000)
}

fn is_number(w: &str) -> bool {
    static NUMBER: LazyLock<regex::Regex> = LazyLock::new(|| regex::Regex::new(r"^\d+([:.,/-]\d+)*(st|nd|rd|th|s|am|pm|AM|PM|%)?$").unwrap());
    NUMBER.is_match(w)
}

fn edit_distance(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    for i in 1..=a.len() {
        let mut cur = vec![i; b.len() + 1];
        for j in 1..=b.len() {
            cur[j] = (prev[j] + 1).min(cur[j - 1] + 1).min(prev[j - 1] + if a[i - 1] == b[j - 1] { 0 } else { 1 });
        }
        prev = cur;
    }
    prev[b.len()]
}

/// keep the OCR word's capitalisation on a word heard in the audio
fn shape_like(heard: &str, ocr: &str) -> String {
    if ocr.chars().all(|c| !c.is_lowercase()) && ocr.chars().count() > 1 {
        heard.to_uppercase()
    } else if ocr.chars().next().map(|c| c.is_uppercase()).unwrap_or(false) {
        let mut c = heard.chars();
        c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default()
    } else {
        heard.to_string()
    }
}

/// What the engine read in one picture: lines of words.
type Lines = Vec<Vec<Word>>;

/// One picture to read: its number, the picture, and which look at it (see `pgs::to_pgm`).
type Look<'a> = (usize, &'a Picture, u8);

/// An image for the engine, and the numbers of the pictures that show it (most often one).
struct Job<'a> {
    pic: &'a Picture,
    variant: u8,
    shown: Vec<usize>,
}

/// About how long the engine takes over an image, in thousandths of a millisecond. Lines are made equally high before
/// they are read, so it's the length of the text that counts: the size of the picture before enlarging. (Measured on 658
/// images of a real episode: this explains 95% of the differences.)
fn effort(j: &Job) -> u64 {
    let k = pgs::scale(j.pic, j.variant);
    let enlarged = (j.pic.width * k + 2 * pgs::BORDER) * (j.pic.height * k + 2 * pgs::BORDER);
    (j.pic.width * j.pic.height + enlarged / 50 + 13_000) as u64
}

/// Run the OCR engine on the pictures, a few at the same time (idle priority). Returns, per look, its lines of words.
/// The engine reads every image by itself, so it makes no difference which ones are read together or in which order:
/// all looks go into one pool, shared out so that every engine has about as much to do.
fn read_pictures(looks: &[Look], bin: &Path, data: &Path, work: &Path, cancelled: &dyn Fn() -> bool) -> Result<Vec<Lines>, String> {
    if cancelled() {
        return Err("cancelled".into());
    }
    // the same image shown again (redraws, fades) is read once
    let mut jobs: Vec<Job> = vec![];
    let mut place: Vec<usize> = vec![]; // look -> job
    let mut known: HashMap<(u8, usize, usize, &[u8]), usize> = HashMap::new();
    for &(n, pic, variant) in looks {
        let j = *known.entry((variant, pic.width, pic.height, &pic.gray)).or_insert_with(|| {
            jobs.push(Job { pic, variant, shown: vec![] });
            jobs.len() - 1
        });
        jobs[j].shown.push(n);
        place.push(j);
    }
    // idle priority, so nearly every thread can help: whatever else runs comes first
    let threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(2);
    let at_once = if threads > 4 { (threads - 2).min(12) } else { (threads / 2).max(1) };
    static RUN: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let run = RUN.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let parts = share_work(&jobs.iter().map(effort).collect::<Vec<_>>(), at_once.min(jobs.len().div_ceil(4)));
    let read: Vec<Result<Vec<Lines>, String>> = std::thread::scope(|s| {
        let runs: Vec<_> = parts.iter().enumerate().map(|(n, part)| {
            let mine: Vec<&Job> = part.iter().map(|j| &jobs[*j]).collect();
            s.spawn(move || read_part(&mine, &format!("{run}-{n}"), bin, data, work))
        }).collect();
        runs.into_iter().map(|r| r.join().unwrap_or_else(|_| Err("the OCR reader crashed".into()))).collect()
    });
    // an engine stopped by Cancel leaves half a table behind
    if cancelled() {
        return Err("cancelled".into());
    }
    let mut done: Vec<Lines> = vec![vec![]; jobs.len()];
    for (part, r) in parts.iter().zip(read) {
        for (j, lines) in part.iter().zip(r?) {
            done[*j] = lines;
        }
    }
    Ok(place.into_iter().map(|j| done[j].clone()).collect())
}

/// Share out work over `n` workers so they finish at about the same time: the biggest first, each to whoever has the
/// least so far. Every worker keeps the order of the list.
fn share_work(effort: &[u64], n: usize) -> Vec<Vec<usize>> {
    let mut parts: Vec<(u64, Vec<usize>)> = vec![(0, vec![]); n.max(1)];
    let mut order: Vec<usize> = (0..effort.len()).collect();
    order.sort_by_key(|i| std::cmp::Reverse(effort[*i]));
    for i in order {
        let least = parts.iter_mut().min_by_key(|p| p.0).unwrap();
        least.0 += effort[i];
        least.1.push(i);
    }
    parts.into_iter().map(|mut p| { p.1.sort(); p.1 }).filter(|p| !p.is_empty()).collect()
}

/// One word in the engine's table: (page, line key, text, confidence, place in the picture).
type Row = (usize, (usize, usize, usize, usize), String, f64, (i32, i32, i32, i32));
fn table_row(row: &str, jobs: &[&Job]) -> Option<Row> {
    let c: Vec<&str> = row.split('\t').collect();
    if c.len() < 12 || c[0] != "5" {
        return None;
    }
    let page: usize = c[1].parse().unwrap_or(1);
    let text = c[11].trim();
    if text.is_empty() || page == 0 || page > jobs.len() {
        return None;
    }
    let n = |i: usize| c[i].parse::<i32>().unwrap_or(0);
    let k = pgs::scale(jobs[page - 1].pic, jobs[page - 1].variant) as i32;
    let b = pgs::BORDER as i32;
    let at = ((n(6) - b) / k, (n(7) - b) / k, (n(6) + n(8) - b) / k, (n(7) + n(9) - b) / k);
    Some((page, (page, c[2].parse().unwrap_or(0), c[3].parse().unwrap_or(0), c[4].parse().unwrap_or(0)), tidy(text), c[10].parse().unwrap_or(0.0), at))
}

/// Watch the engine's table grow and pass on each finished picture to the live view.
fn follow(tsv: &Path, jobs: &[&Job], finished: &std::sync::mpsc::Receiver<()>) {
    let mut told = 0; // pages passed on
    let mut read = 0; // bytes of the table seen
    loop {
        // (the sender is dropped as soon as the engine is done: no waiting then)
        let last = finished.recv_timeout(std::time::Duration::from_millis(250)) != Err(std::sync::mpsc::RecvTimeoutError::Timeout);
        let data = std::fs::read(tsv).unwrap_or_default();
        if data.len() > read || last {
            read = data.len();
            let upto = data.iter().rposition(|b| *b == b'\n').map(|i| i + 1).unwrap_or(0);
            let mut pages: std::collections::BTreeMap<usize, Vec<(String, (i32, i32, i32, i32))>> = Default::default();
            for (page, _, text, _, at) in String::from_utf8_lossy(&data[..upto]).lines().filter_map(|l| table_row(l, jobs)) {
                pages.entry(page).or_default().push((text.replace('|', "I"), at));
            }
            // the newest page may not be complete yet
            let ready = if last { jobs.len() } else { pages.keys().last().map(|p| p - 1).unwrap_or(0) };
            for p in told + 1..=ready {
                let words = pages.remove(&p).unwrap_or_default();
                for n in &jobs[p - 1].shown {
                    crate::live::seen(*n, words.iter().map(|(text, at)| crate::live::Seen { text: text.clone(), at: *at }).collect());
                }
            }
            told = told.max(ready);
        }
        if last {
            return;
        }
    }
}

fn read_part(jobs: &[&Job], name: &str, bin: &Path, data: &Path, work: &Path) -> Result<Vec<Lines>, String> {
    let dir = work.join(format!("ocr-{}-{name}", std::process::id()));
    // (nothing may be left from before: `follow` would take an old table for the new one)
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::create_dir_all(&dir);
    let mut list = String::new();
    for (k, j) in jobs.iter().enumerate() {
        let f = dir.join(format!("{k:05}-{}.pgm", j.variant));
        std::fs::write(&f, pgs::to_pgm(j.pic, j.variant)).map_err(|e| e.to_string())?;
        list.push_str(&f.to_string_lossy());
        list.push('\n');
    }
    let list_file = dir.join("list.txt");
    std::fs::write(&list_file, list).map_err(|e| e.to_string())?;
    let out_base = dir.join("out");
    let mut cmd = tools::command_with(bin, tools::Priority::Idle);
    cmd.env("OMP_THREAD_LIMIT", "1").arg(&list_file).arg(&out_base)
        .args(["--tessdata-dir"]).arg(data)
        .args(["-l", "eng", "--oem", "1", "--psm", "6", "-c", "tessedit_create_tsv=1", "-c", "tessedit_create_txt=0"]);
    let st = std::thread::scope(|s| {
        let (finish, finished) = std::sync::mpsc::channel::<()>();
        let table = out_base.with_extension("tsv");
        s.spawn(move || follow(&table, jobs, &finished));
        let st = tools::output(&mut cmd);
        drop(finish);
        st
    }).map_err(|e| format!("the OCR engine didn't run ({e})"))?;
    let tsv = std::fs::read_to_string(out_base.with_extension("tsv")).unwrap_or_default();
    if std::env::var("CAPTIONARR_OCR_KEEP").is_err() {
        let _ = std::fs::remove_dir_all(&dir);
    }
    if !st.status.success() && tsv.is_empty() {
        return Err(format!("the OCR engine failed: {}", String::from_utf8_lossy(&st.stderr).lines().last().unwrap_or("")));
    }
    let mut res: Vec<Lines> = vec![vec![]; jobs.len()];
    let mut last_key = (0usize, 0usize, 0usize, 0usize);
    for (page, key, text, conf, at) in tsv.lines().filter_map(|row| table_row(row, jobs)) {
        let lines = &mut res[page - 1];
        if key != last_key || lines.is_empty() {
            lines.push(vec![]);
            last_key = key;
        }
        lines.last_mut().unwrap().push(Word { text, conf, at });
    }
    Ok(res)
}

fn srt_time(ms: i64) -> String {
    let ms = ms.max(0);
    format!("{:02}:{:02}:{:02},{:03}", ms / 3_600_000, ms / 60_000 % 60, ms / 1000 % 60, ms % 1000)
}

/// straight quotes, three dots
fn tidy(t: &str) -> String {
    t.replace(['“', '”', '„'], "\"").replace(['’', '‘', '`', '´'], "'").replace('…', "...").replace("''", "\"").replace('¢', "c")
}

/// The letter shapes a text should show: a double quote is two strokes, everything else one shape per character.
fn strokes(t: &str) -> Vec<char> {
    t.chars().filter(|c| !c.is_whitespace()).flat_map(|c| if c == '"' { vec!['\'', '\''] } else { vec![c] }).collect()
}

/// A word of the final text: the letter shapes it is made of (indexes into the line) and what the engine read.
struct Spelled {
    glyphs: Vec<usize>,
    read: String,
    conf: f64,
}

/// Which shapes of a line belong to which words the engine read there. Returns the words left to right, plus the
/// shapes no word covers (text the engine skipped).
fn share_out(line: &Line, words: &[&Word]) -> (Vec<Spelled>, Vec<usize>) {
    let mut out: Vec<Spelled> = words.iter().map(|w| Spelled { glyphs: vec![], read: w.text.clone(), conf: w.conf }).collect();
    let mut left_over = vec![];
    let reach = (line.bottom - line.top + 1) / 3;
    for (i, g) in line.glyphs.iter().enumerate() {
        let far = |w: &Word| (w.at.0 - g.right).max(g.left - w.at.2).max(0);
        let over = |w: &Word| g.right.min(w.at.2) - g.left.max(w.at.0);
        match words.iter().enumerate().min_by_key(|(_, w)| (far(w), -over(w))) {
            Some((k, w)) if far(w) <= reach => out[k].glyphs.push(i),
            _ => left_over.push(i),
        }
    }
    (out, left_over)
}

/// When exactly one shape of a word has no name yet, the letters the known shapes don't account for.
fn leftover(font: &Font, line: &Line, w: &Spelled) -> Option<(usize, String)> {
    let cs = strokes(&w.read);
    let fits = |g: usize, c: char| match font.label(line.glyphs[g].shape) {
        Label::Sure(s) => s == c.to_string(),
        Label::Stroke => "Il1|".contains(c),
        Label::Unknown => false,
    };
    let mut a = 0;
    while a < w.glyphs.len() && a < cs.len() && fits(w.glyphs[a], cs[a]) {
        a += 1;
    }
    let mut z = 0;
    while z + a < w.glyphs.len() && z + a < cs.len() && fits(w.glyphs[w.glyphs.len() - 1 - z], cs[cs.len() - 1 - z]) {
        z += 1;
    }
    let rest = cs.len().checked_sub(a + z)?;
    (w.glyphs.len() - a - z == 1 && (2..=3).contains(&rest) && cs.len() > rest).then(|| (w.glyphs[a], cs[a..a + rest].iter().collect()))
}

/// The usual gap between two words, in pixels.
fn typical_space(layout: &[Vec<Line>], read: &[Vec<Vec<Word>>]) -> f32 {
    let mut gaps: Vec<f32> = vec![];
    for (k, lines) in layout.iter().enumerate() {
        for line in lines {
            for pair in share_out(line, &words_on(line, &read[k])).0.windows(2) {
                if let (Some(a), Some(b)) = (pair[0].glyphs.last(), pair[1].glyphs.first()) {
                    let (a, b) = (&line.glyphs[*a], &line.glyphs[*b]);
                    gaps.push(b.order - (a.order + a.width_u));
                }
            }
        }
    }
    gaps.sort_by(|a, b| a.total_cmp(b));
    // the narrow end of the normal range (spaces stretch at quote marks and in wide lines)
    gaps.get(gaps.len() / 4).copied().unwrap_or(0.0)
}

/// The engine's words that lie on this line, left to right.
fn words_on<'a>(line: &Line, read: &'a [Vec<Word>]) -> Vec<&'a Word> {
    let mut v: Vec<&Word> = read.iter().flatten().filter(|w| {
        let mid = (w.at.1 + w.at.3) / 2;
        mid >= line.top - 2 && mid <= line.bottom + 2
    }).collect();
    v.sort_by_key(|w| w.at.0);
    v
}

/// Put I, l and 1 where the letter shape alone can't tell them apart ('\u{1}' marks such a letter). None when more
/// than one spelling is a real word (or none is).
fn settle_strokes(t: &str) -> Option<String> {
    let n = t.chars().filter(|c| *c == '\u{1}').count();
    if n == 0 {
        return Some(t.to_string());
    }
    let (_, c, _) = core_with_marks(t);
    if c == "\u{1}" {
        return Some(t.replace('\u{1}', "I"));
    }
    if n > 6 {
        return None;
    }
    let chars: Vec<char> = t.chars().collect();
    let digits = chars.iter().filter(|c| c.is_ascii_digit()).count();
    if digits > 0 && chars.iter().all(|c| !c.is_alphabetic()) {
        return Some(t.replace('\u{1}', "1"));
    }
    let mut found: Vec<(usize, String)> = vec![];
    for mask in 0..(1u32 << n) {
        let mut k = 0;
        let s: String = chars.iter().map(|c| if *c == '\u{1}' {
            k += 1;
            if mask >> (k - 1) & 1 == 1 { 'I' } else { 'l' }
        } else { *c }).collect();
        let (_, w, _) = core(&s);
        let caps = w.chars().filter(|c| c.is_alphabetic()).all(|c| c.is_uppercase())
            && (!w.contains('\'') || chars.iter().any(|c| c.is_uppercase()));
        // a capital I inside a word only fits when the word is all capitals, or starts a hyphenated part ("I-I'm")
        let inside = w.char_indices().any(|(i, c)| c == 'I' && i > 0 && !matches!(w.as_bytes()[i - 1], b'-'));
        if (inside && !caps) || !known(w) {
            continue;
        }
        let rank = w.to_lowercase().split(['\'', '-']).filter(|p| !p.is_empty()).map(|p| ((WORDS.get(p).copied().unwrap_or(99_999) + 1) as f64).ln() * 1000.0).sum::<f64>() as usize;
        found.push((rank, s));
    }
    found.sort();
    match found.len() {
        0 => {
            // not a known word (a name): the letters around it decide. After a small letter it can only be an l, among
            // capitals only an I; at the start of a word it stays open.
            let others: Vec<char> = chars.iter().copied().filter(|c| c.is_alphabetic()).collect();
            let caps = others.len() >= 2 && others.iter().all(|c| c.is_uppercase());
            let mut out = String::new();
            for (i, c) in chars.iter().enumerate() {
                if *c != '\u{1}' {
                    out.push(*c);
                } else if caps {
                    out.push('I');
                } else if !out.chars().last().map(|p| p.is_alphanumeric()).unwrap_or(false) && !chars.get(i + 1).map(|n| n.is_alphanumeric() || *n == '\u{1}').unwrap_or(false) {
                    out.push('I'); // by itself, after a dash: "Eeek--I don't know"
                } else if out.chars().last().map(|p| p.is_lowercase()).unwrap_or(false) {
                    out.push('l');
                } else if out.chars().last().map(|p| !p.is_alphabetic()).unwrap_or(true) && chars.get(i + 1).map(|n| "bcdfghjkmnpqrstvwxz".contains(*n)).unwrap_or(false) {
                    out.push('I'); // no English word or name starts with l and another consonant
                } else {
                    return None;
                }
            }
            Some(out)
        }
        1 => Some(found.remove(0).1),
        // clearly the common word ("It" and not "lt")
        // (ranks are on a log scale: 2100 = eight times as common)
        _ if found[0].0 + 2100 < found[1].0 => Some(found.remove(0).1),
        _ => None,
    }
}

fn core_with_marks(w: &str) -> (&str, &str, &str) {
    let edge = |c: char| !c.is_alphanumeric() && c != '\u{1}';
    let start = w.find(|c: char| !edge(c)).unwrap_or(w.len());
    let end = w.rfind(|c: char| !edge(c)).map(|i| i + w[i..].chars().next().unwrap().len_utf8()).unwrap_or(start);
    (&w[..start], &w[start..end], &w[end..])
}

/// Two quote strokes side by side are one double quote.
fn join_quotes(cs: &[(char, i32, i32)], line_height: i32) -> String {
    let mut out = String::new();
    let mut i = 0;
    while i < cs.len() {
        if cs[i].0 == '\'' && i + 1 < cs.len() && cs[i + 1].0 == '\'' && cs[i + 1].1 - cs[i].2 < line_height / 3 {
            out.push('"');
            i += 2;
        } else {
            out.push(cs[i].0);
            i += 1;
        }
    }
    out
}

/// Shapes that are a music note: the engine has no such letter and makes something else of it every time ("J)", "»",
/// "D>"). They only ever stand at the edge of a line, by themselves.
fn music_notes(font: &Font, layout: &[Vec<Line>], reads: &[&Vec<Lines>]) -> std::collections::HashSet<usize> {
    let mut seen: HashMap<usize, (bool, Vec<String>)> = HashMap::new(); // may be one, what it was read as
    for (k, lines) in layout.iter().enumerate() {
        for line in lines {
            let height = line.bottom - line.top + 1;
            let dash = |i: usize| { let g = &line.glyphs[i]; (g.bottom - g.top) * 4 < height && g.right - g.left > g.bottom - g.top };
            let first = (0..line.glyphs.len()).find(|&i| !dash(i));
            for (i, g) in line.glyphs.iter().enumerate() {
                if font.label(g.shape) != Label::Unknown && !matches!(font.label(g.shape), Label::Sure(ref c) if "»«>)J".contains(c.as_str())) {
                    continue;
                }
                let edge = (Some(i) == first || i + 1 == line.glyphs.len()) && line.glyphs.len() > 2;
                let big = (g.bottom - g.top + 1) * 2 > height && (g.right - g.left + 1) * 3 > g.bottom - g.top;
                let e = seen.entry(g.shape).or_insert((true, vec![]));
                e.0 &= edge && big;
                for r in reads {
                    e.1.push(over(line, &[i], &r[k]));
                }
            }
        }
    }
    let odd = |c: char| "JDPpf)>»«|/\\¥#&*-–—_' ♪,.;:[](}{".contains(c);
    // every read of it is some odd mark; a real one is seen as a symbol at least once
    let maybe: Vec<(usize, bool)> = seen.into_iter().filter(|(_, (ok, reads))| *ok && reads.iter().any(|r| !r.trim().is_empty()) && reads.iter().all(|r| r.chars().all(odd)))
        .map(|(s, (_, reads))| (s, reads.iter().any(|r| r.chars().any(|c| ")>»«|/\\¥#♪".contains(c))))).collect();
    let sure: Vec<usize> = maybe.iter().filter(|m| m.1).map(|m| m.0).collect();
    // the same note drawn a touch differently counts too
    maybe.iter().filter(|m| m.1 || sure.iter().any(|s| font.alike_in_size(*s, m.0))).map(|m| m.0).collect()
}

/// Find the words in letters whose spaces can't be trusted ("Ye s," / "o fjustice" / "s o clo s e."): the likeliest way
/// to cut them into common words, if no other way comes near. None when that isn't clear.
/// `names`: words the engine read elsewhere in the episode, and how often.
fn put_together(words: &[String], names: &HashMap<String, usize>) -> Option<Vec<String>> {
    let name = |w: &str| names.get(w).map(|n| *n >= 3).unwrap_or(false);
    let mut v = words.to_vec();
    for _ in 0..words.len() {
        if !in_pieces(&v) {
            return Some(v);
        }
        // the first stretch of pieces, with a neighbour on each side that nothing separates from it
        let joint = |a: &String, b: &String| in_pieces(&[a.clone(), b.clone()]);
        let mut a = (0..v.len() - 1).find(|&i| joint(&v[i], &v[i + 1]))?;
        let open = |w: &String| w.chars().last().map(|c| c.is_alphanumeric() || c == '\'').unwrap_or(false);
        let starts = |w: &String| w.chars().next().map(|c| c.is_alphanumeric()).unwrap_or(false);
        let mut b = a + 1;
        while b + 1 < v.len() && open(&v[b]) && starts(&v[b + 1]) && (joint(&v[b], &v[b + 1]) || (b + 2 < v.len() && joint(&v[b + 1], &v[b + 2]) && open(&v[b + 1]))) {
            b += 1;
        }
        if a > 0 && open(&v[a - 1]) && starts(&v[a]) {
            a -= 1;
        }
        if b + 1 < v.len() && open(&v[b]) && starts(&v[b + 1]) {
            b += 1;
        }
        // as little as possible is touched: names stand beside it ("Yuno s aid")
        // what is left has to be words, or names
        let fine = |w: &String| { let (_, c, _) = core(w); c.is_empty() || known(c) || is_number(c) || c.chars().next().map(|x| x.is_uppercase()).unwrap_or(false) };
        let rarity = |ws: &[String]| -> f64 { ws.iter().map(|w| { let most = if core(w).1.chars().count() >= 3 && name(core(w).1) { 7.0 } else { f64::MAX }; (((WORDS.get(core(w).1.to_lowercase().as_str()).copied().unwrap_or(30_000) + 2) as f64).ln() + 2.5).min(most) }).sum() };
        // any part of the stretch may be the one to put together; the plainest English wins, if nothing else comes near
        let mut ways: Vec<(f64, Vec<String>)> = (1..=b - a).flat_map(|n| (a..=b - n).map(move |x| (x, x + n))).filter_map(|(x, y)| {
            let cut = cut_into_words(&v[x..=y], &name)?;
            let whole: Vec<String> = v[a..x].iter().chain(cut.iter()).chain(v[y + 1..=b].iter()).cloned().collect();
            (!in_pieces(&whole) && whole.iter().all(fine)).then(|| (rarity(&whole), whole))
        }).collect();
        ways.sort_by(|a, b| a.0.total_cmp(&b.0));
        ways.dedup_by(|a, b| a.1 == b.1);
        if ways.get(1).map(|w| w.0 - ways[0].0 < 2.0).unwrap_or(false) {
            return None; // two ways to read it
        }
        let found = ways.into_iter().next().map(|w| w.1);
        v.splice(a..=b, found?);
    }
    None
}

fn cut_into_words(parts: &[String], name: &dyn Fn(&str) -> bool) -> Option<Vec<String>> {
    let whole = parts.concat();
    let (pre, body, post) = core(&whole);
    let cs: Vec<char> = body.chars().collect();
    if cs.len() < 2 || cs.len() > 60 {
        return None;
    }
    // where the picture has gaps (a cut there is a little likelier)
    let mut gaps = std::collections::HashSet::new();
    let mut n = 0;
    // a stretch of three letters or more may be a name ("Yuno"): only a letter at its edge can belong to a neighbour
    let mut never = std::collections::HashSet::new();
    let lead = pre.chars().count();
    for (i, p) in parts.iter().enumerate() {
        let len = p.chars().count();
        if len >= 3 {
            never.extend((2..=len.saturating_sub(2)).map(|k| (n + k).saturating_sub(lead)));
        }
        n += len;
        if i + 1 < parts.len() {
            gaps.insert(n.saturating_sub(lead));
        }
    }
    let cost = |w: &str| -> Option<f64> {
        let n = w.chars().count();
        if n == 1 {
            return ["a", "A", "I"].contains(&w).then_some(4.0);
        }
        let most = if n >= 3 && name(w) { 7.0 } else { f64::MAX };
        if most > 7.0 && !known(w) || w.starts_with('\'') || w.chars().skip(1).any(|c| c.is_uppercase()) && !w.contains(['\'', '-']) {
            return None;
        }
        let low = w.to_lowercase();
        let rank = WORDS.get(low.as_str()).copied().unwrap_or_else(|| low.split(['\'', '-']).filter(|p| !p.is_empty()).map(|p| WORDS.get(p).copied().unwrap_or(99_999)).max().unwrap_or(99_999));
        (rank < 20_000 || most <= 7.0).then(|| (((rank + 2) as f64).ln() + 2.5).min(most))
    };
    // the two best ways to cut the first n letters
    let mut best: Vec<Vec<(f64, Vec<usize>)>> = vec![vec![]; cs.len() + 1];
    best[0].push((0.0, vec![]));
    for end in 1..=cs.len() {
        if never.contains(&end) && end < cs.len() {
            continue;
        }
        let mut ways = vec![];
        for start in end.saturating_sub(16)..end {
            if best[start].is_empty() {
                continue;
            }
            let w: String = cs[start..end].iter().collect();
            let Some(c) = cost(&w) else { continue };
            let gap = if start == 0 || gaps.contains(&start) { 0.0 } else { 1.5 };
            for (sum, cuts) in &best[start] {
                let mut cuts = cuts.clone();
                cuts.push(end);
                ways.push((sum + c + gap, cuts));
            }
        }
        ways.sort_by(|a, b| a.0.total_cmp(&b.0));
        ways.truncate(2);
        best[end] = ways;
    }
    let ways = &best[cs.len()];
    let first = ways.first()?;
    if ways.get(1).map(|w| w.0 - first.0 < 2.0).unwrap_or(false) {
        return None;
    }
    let mut out = vec![];
    let mut at = 0;
    for &c in &first.1 {
        out.push(cs[at..c].iter().collect::<String>());
        at = c;
    }
    out[0].insert_str(0, pre);
    out.last_mut()?.push_str(post);
    Some(out)
}

/// Lettering with wide or jumping letters comes out in pieces ("S o rry"): pieces side by side aren't words.
fn in_pieces(words: &[String]) -> bool {
    let piece = |w: &String| {
        let (_, c, _) = core(w);
        let letters = c.chars().all(|x| x.is_alphabetic());
        match c.chars().count() {
            1 => letters && !"aAIO".contains(c),
            2 => letters && WORDS.get(c.to_lowercase().as_str()).copied().unwrap_or(usize::MAX) > 3000,
            _ => false,
        }
    };
    // no English word is a single small letter other than these
    let lone = |w: &String| { let (_, c, _) = core(w); w != "'n'" && c.chars().count() == 1 && c.chars().all(|x| x.is_lowercase()) && !"ao".contains(c) || ["ll", "re", "ve", "nt"].contains(&c) };
    // (a made-up word with a hyphen is one somebody wrote: "Fee fi mo-Muli")
    let odd = |w: &String| { let (_, c, _) = core(w); !c.is_empty() && !known(c) && !is_number(c) && !c.trim_matches('-').contains('-') };
    // a word cut in two has no comma, colon or quote mark at the cut ("Team D: Cesc" is fine)
    let joint = |w: &String| w.chars().last().map(|c| c.is_alphanumeric() || c == '\'').unwrap_or(false);
    words.windows(2).filter(|p| joint(&p[0]) && p[1].chars().next().map(|c| c.is_alphanumeric() || c == '\'').unwrap_or(false)).any(|p| lone(&p[0]) || lone(&p[1]) || (piece(&p[0]) && (piece(&p[1]) || odd(&p[1]))) || (piece(&p[1]) && odd(&p[0])))
}

/// What a read has at the place of these letter shapes.
fn over(line: &Line, glyphs: &[usize], read: &[Vec<Word>]) -> String {
    let left = glyphs.iter().map(|g| line.glyphs[*g].left).min().unwrap_or(0);
    let right = glyphs.iter().map(|g| line.glyphs[*g].right).max().unwrap_or(0);
    words_on(line, read).iter().filter(|w| {
        let shared = w.at.2.min(right) - w.at.0.max(left);
        shared * 2 > (w.at.2 - w.at.0).min(right - left)
    }).map(|w| w.text.as_str()).collect::<Vec<_>>().join(" ")
}

/// Can this text be what the letter shapes show? Every shape that is known has to be its letter; an unknown one can be
/// one to three letters that touch.
fn shapes_allow(cs: &[char], shapes: &[Label]) -> bool {
    let mut at: std::collections::BTreeSet<usize> = [0].into(); // letters used up so far, every way it can be
    for l in shapes {
        at = match l {
            Label::Sure(s) => { let s: Vec<char> = s.chars().collect(); at.iter().filter(|&&n| cs[n..].starts_with(&s)).map(|n| n + s.len()).collect() }
            Label::Stroke => at.iter().filter(|&&n| cs.get(n).map(|c| "Il1|'!".contains(*c)).unwrap_or(false)).map(|n| n + 1).collect(),
            Label::Unknown => at.iter().flat_map(|&n| (n + 1)..=(n + 3)).filter(|n| *n <= cs.len()).collect(),
        };
    }
    at.contains(&cs.len())
}

/// A doubtful word, settled by all six reads of it: nearly all have to say the same, it has to go with the letter shapes
/// that are known, and it has to be a real word (anything else needs every read to agree).
fn vote(line: &Line, glyphs: &[usize], first: &str, second: &[String], again: &[Vec<Vec<Word>>], font: &Font, accents: &HashMap<usize, char>) -> Option<String> {
    if again.is_empty() {
        return None;
    }
    let mut reads: Vec<String> = again.iter().map(|r| over(line, glyphs, r)).collect();
    reads.push(first.to_string());
    if second.iter().any(|w| w == first) {
        reads.push(first.to_string());
    }
    let mut count: HashMap<&str, usize> = HashMap::new();
    for r in &reads {
        *count.entry(r).or_default() += 1;
    }
    let (best, n) = count.iter().map(|(t, n)| (*t, *n)).max_by_key(|x| (x.1, x.0))?;
    let shapes: Vec<Label> = glyphs.iter().map(|g| font.label(line.glyphs[*g].shape)).collect();
    if best.is_empty() || !shapes_allow(&strokes(best), &shapes) {
        return None;
    }
    // the engine leaves the marks off (é, ü): put them on where the shapes have them
    let on: Vec<(usize, char)> = glyphs.iter().enumerate().filter_map(|(n, g)| Some((n, *accents.get(&line.glyphs[*g].shape)?))).collect();
    let mut dressed: Vec<char> = best.chars().collect();
    if !on.is_empty() {
        if dressed.len() != glyphs.len() || on.iter().any(|x| x.1 == '\u{2}' || !base_of(x.1).eq_ignore_ascii_case(&base_of(dressed[x.0]))) {
            return None;
        }
        on.iter().for_each(|&(n, c)| dressed[n] = c);
    }
    let dressed: String = dressed.into_iter().collect();
    let (_, c, _) = core(best);
    let real = !c.is_empty() && (known(c) || is_number(c));
    // another real word that the shapes allow too, seen by even one read, keeps it open
    let rival = count.keys().any(|t| *t != best && { let (_, o, _) = core(t); !o.eq_ignore_ascii_case(c) && known(o) && shapes_allow(&strokes(t), &shapes) });
    ((real && n >= 4 && !rival) || (n >= 6 && reads.len() == 6) || (!on.is_empty() && n >= 5)).then_some(dressed)
}

/// ü -> u
fn base_of(c: char) -> char {
    for (b, marked) in [('a', "äáàâÄÁÀÂ"), ('e', "ëéèêËÉÈÊ"), ('o', "öóòôÖÓÒÔ"), ('u', "üúùûÜÚÙÛ"), ('c', "čČ"), ('s', "šŠ"), ('z', "žŽ"), ('n', "ñÑ"), ('r', "řŘ")] {
        if marked.contains(c) {
            return b;
        }
    }
    c
}

/// With more doubtful words than this, the text is no use.
const MOST_DOUBTS: usize = 10;

/// words speech-to-text heard: (word, start s, end s)
pub type Heard = Vec<(String, f64, f64)>;

/// Convert picture subtitles to SRT text. `listen` gives the words heard in the audio when that's in English; it's
/// only asked when some words are still doubtful after everything else, to confirm or correct those.
pub fn convert(sup: &[u8], listen: &dyn Fn() -> Option<Heard>, say: &dyn Fn(String), cancelled: &dyn Fn() -> bool)
    -> Result<(String, Report), String> {
    let (bin, data) = engine().ok_or("the OCR engine isn't installed")?;
    let pics = std::sync::Arc::new(pgs::parse(sup).map_err(|e| e.to_string())?);
    if pics.len() < 20 {
        return Err(format!("only {} subtitle pictures — looks like signs/songs only, not dialogue", pics.len()));
    }
    say(format!("Reading {} subtitle pictures, each one twice to double-check…", pics.len()));
    crate::live::pictures(&pics);
    crate::live::phase("Reading every picture twice", pics.len() * 2);
    let looks: Vec<Look> = (0..2).flat_map(|variant| pics.iter().enumerate().map(move |(k, p)| (k, p, variant))).collect();
    let mut first = read_pictures(&looks, &bin, &data, &paths::sub("tmp"), cancelled)?;
    let second = first.split_off(pics.len());

    crate::live::phase("Comparing every letter", 0);
    // learn the font: group the letter shapes of all pictures and let both reads vote on what each one is
    let threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(2);
    let mut layout: Vec<Vec<Line>> = std::thread::scope(|s| {
        let runs: Vec<_> = pics.chunks(pics.len().div_ceil(threads)).map(|c| s.spawn(move || c.iter().map(glyphs::lines).collect::<Vec<_>>())).collect();
        runs.into_iter().flat_map(|r| r.join().unwrap()).collect()
    });
    let mut font = Font::default();
    for g in layout.iter_mut().flatten().flat_map(|l| l.glyphs.iter_mut()) {
        font.learn(g);
    }
    for read in [&first, &second] {
        for (k, lines) in layout.iter().enumerate() {
            for line in lines {
                let words = words_on(line, &read[k]);
                let (shared, _) = share_out(line, &words);
                for w in shared {
                    let cs = strokes(&w.read);
                    if cs.len() == w.glyphs.len() {
                        for (g, c) in w.glyphs.iter().zip(cs) {
                            font.vote(line.glyphs[*g].shape, &c.to_string());
                        }
                    }
                }
            }
        }
    }
    // ü and the like: known by their shape, whatever the engine read
    let marked_letters: HashMap<usize, char> = layout.iter().flatten().flat_map(|l| l.glyphs.iter())
        .map(|g| (g.shape, g)).collect::<HashMap<_, _>>().into_iter().filter_map(|(s, g)| Some((s, font.accented(g)?))).collect();
    let notes = music_notes(&font, &layout, &[&first, &second]);
    // letters that touch ("fi", "rt") are one shape: once the letters around it are known, what's left is its name
    let mut joined: Vec<(usize, String)> = vec![];
    for read in [&first, &second] {
        for (k, lines) in layout.iter().enumerate() {
            for line in lines {
                for w in share_out(line, &words_on(line, &read[k])).0 {
                    if let Some((g, s)) = leftover(&font, line, &w) {
                        joined.push((line.glyphs[g].shape, s));
                    }
                }
            }
        }
    }
    for (shape, s) in joined {
        font.vote(shape, &s);
    }
    let space = typical_space(&layout, &first);
    if std::env::var("CAPTIONARR_OCR_DEBUG").is_ok() {
        eprintln!("{} shapes\n{}", font.shapes(), font.describe());
    }

    // how often the engine itself read each word: a name it knows by sight
    let mut by_eye: HashMap<String, usize> = HashMap::new();
    for w in first.iter().chain(second.iter()).flatten().flatten() {
        *by_eye.entry(core(&w.text).1.to_string()).or_default() += 1;
    }
    let heard: std::cell::OnceCell<Option<Heard>> = std::cell::OnceCell::new();
    // `more`: extra reads of the pictures that had a doubtful word the first time round
    let compose = |more: &HashMap<usize, Vec<Lines>>| {
    let mut report = Report::default();
    let mut doubtful: Vec<(usize, String)> = vec![];
    let mut texts: Vec<String> = vec![];
    for (k, lines) in layout.iter().enumerate() {
        let p = &pics[k];
        let again: &[Vec<Vec<Word>>] = more.get(&k).map(|v| v.as_slice()).unwrap_or(&[]);
        let mut out_lines: Vec<(String, bool)> = vec![];
        for line in lines {
            let doubts_before = doubtful.len();
            // the first look at the picture in which the engine passed over none of the letters
            let looks: Vec<&[Vec<Word>]> = [first[k].as_slice(), second[k].as_slice()].into_iter().chain(again.iter().map(|r| r.as_slice())).collect();
            let skipped = |r: &[Vec<Word>]| share_out(line, &words_on(line, r)).1.iter().filter(|i| !notes.contains(&line.glyphs[**i].shape)).count();
            let used = looks.iter().position(|r| skipped(r) == 0).unwrap_or(0);
            let words = words_on(line, looks[used]);
            let (mut shared, mut missed) = share_out(line, &words);
            // music notes the engine skipped are put back where they stand
            for i in missed.iter().copied().filter(|i| notes.contains(&line.glyphs[*i].shape)) {
                shared.push(Spelled { glyphs: vec![i], read: "♪".into(), conf: 0.0 });
            }
            missed.retain(|i| !notes.contains(&line.glyphs[*i].shape));
            // letters no look at the picture noticed: their shapes say what they are. A real word is taken as it is, anything
            // else goes in too but is flagged
            let mut unseen: Vec<Vec<usize>> = vec![];
            for i in std::mem::take(&mut missed) {
                match unseen.last_mut().filter(|u| {
                    let (a, b) = (&line.glyphs[*u.last().unwrap()], &line.glyphs[i]);
                    b.order - (a.order + a.width_u) <= space * 0.8
                }) {
                    Some(u) => u.push(i),
                    None => unseen.push(vec![i]),
                }
            }
            let mut odd_line: Vec<String> = vec![];
            let mut dots: Vec<usize> = vec![];
            for u in unseen {
                let t: Option<String> = u.iter().map(|i| match font.label(line.glyphs[*i].shape) { Label::Sure(s) => Some(s), Label::Stroke => Some("\u{1}".into()), _ => None })
                    .collect::<Option<String>>().and_then(|t| settle_strokes(&t));
                let whole = t.as_ref().map(|t| { let (_, c, _) = core(t); c.chars().count() > 1 && known(c) }).unwrap_or(false);
                // passed over by this look, but others read just what the shapes say ("I...")
                let read_so = t.as_ref().map(|t| looks.iter().filter(|r| strokes(&over(line, &u, r)) == strokes(t)).count() >= 2).unwrap_or(false);
                match &t {
                    // the rest of a row of dots goes with the word before it
                    Some(t) if t.chars().all(|c| c == '.') => dots.push(u[0]),
                    // a stroke and dots, all alone in the picture, is too little for the engine; nothing else looks like it
                    Some(t) if line.glyphs.len() == u.len() && t.starts_with("I..") && t[1..].chars().all(|c| c == '.') => {}
                    Some(t) if !whole && !read_so => odd_line.push(t.clone()),
                    // not in the text at all: that every look passed over them is no comfort
                    None => doubtful.push((k, format!("({} letters the engine skipped)", u.len()))),
                    _ => {}
                }
                if let Some(t) = t {
                    shared.push(Spelled { glyphs: u, read: t, conf: 0.0 });
                }
            }
            shared.sort_by_key(|w| w.glyphs.first().map(|g| line.glyphs[*g].left).unwrap_or(i32::MAX));
            let mut by_shape = true; // every word spelled from known shapes alone
            let other: Vec<String> = words_on(line, looks[if used == 1 { 0 } else { 1 }]).iter().map(|w| w.text.clone()).collect();
            let height = line.bottom - line.top + 1;
            let mut out: Vec<String> = vec![];
            let mut empty: Vec<String> = vec![];
            for (wi, w) in shared.iter().enumerate() {
                if w.glyphs.is_empty() {
                    // its letters went to the word beside it (a missed space), or the engine saw a word that isn't there
                    empty.push(w.read.clone());
                    continue;
                }
                let read_as = strokes(&w.read);
                let agreed = other.contains(&w.read);
                let filled = leftover(&font, line, w);
                let mut unsure = 0;
                let mut spelled: Vec<(char, i32, i32)> = vec![];
                for (n, gi) in w.glyphs.iter().enumerate() {
                    let g = &line.glyphs[*gi];
                    // a short narrow stroke high on the line is a quote mark, whatever the engine made of it
                    let quote = (g.bottom - line.top) * 2 < height && (g.right - g.left) * 10 < (g.bottom - g.top) * 9
                        && (g.bottom - g.top) * 6 > height;
                    let read_here = (read_as.len() == w.glyphs.len()).then(|| read_as[n].to_string());
                    let c = match font.label(g.shape) {
                        _ if notes.contains(&g.shape) => "♪".into(),
                        _ if marked_letters.contains_key(&g.shape) => marked_letters[&g.shape].to_string(),
                        Label::Sure(c) if !quote || c == "'" => {
                            // both reads saw another letter here, and it can't be ruled out by its shape
                            if agreed && read_here.as_ref().map(|r| {
                                let bar = |t: &str| matches!(t, "I" | "l" | "|" | "1" | "/");
                                *r != c && !(bar(r) && (bar(&c) || c == "i" || c == "!")) && font.could_be(g, r)
                            }).unwrap_or(false) {
                                unsure += 1;
                            }
                            c
                        }
                        _ if quote => "'".into(),
                        Label::Sure(c) => c,
                        Label::Stroke => "\u{1}".into(),
                        Label::Unknown => {
                            unsure += 1;
                            read_here.or_else(|| filled.as_ref().filter(|f| f.0 == *gi).map(|f| f.1.clone())).unwrap_or_else(|| "\u{2}".into())
                        }
                    };
                    // a gap as wide as between words, inside a word: the engine missed the space
                    if let Some(prev) = n.checked_sub(1).map(|m| &line.glyphs[w.glyphs[m]]) {
                        if space > 0.0 && g.order - (prev.order + prev.width_u) > space * 0.8 {
                            spelled.push((' ', prev.right, g.left));
                        }
                    }
                    for x in c.chars() {
                        spelled.push((x, g.left, g.right));
                    }
                }
                let mut marked = join_quotes(&spelled, height);
                // the engine has no music note; at the edge of a line it reads one as » « or #
                if (wi == 0 || wi + 1 == shared.len()) && ["»", "«", "#", "¥", "§"].contains(&marked.as_str()) {
                    marked = "♪".into();
                }
                // a lone odd letter at the edge of a line is more likely a symbol than a word
                let odd = shared.len() > 1 && (wi == 0 || wi + 1 == shared.len()) && marked.chars().count() == 1
                    && !"IAaO♪-–—\u{1}&\"!?".contains(&marked) && !marked.chars().all(|c| c.is_ascii_digit());
                let settled = if marked.contains('\u{2}') || odd { None } else { marked.split(' ').map(settle_strokes).collect::<Option<Vec<_>>>().map(|v| v.join(" ")) };
                // wide lettering: gaps inside a word the engine read whole
                let settled = settled.map(|t| {
                    let parts: Vec<String> = t.split(' ').map(String::from).collect();
                    if parts.len() > 1 && in_pieces(&parts) && strokes(&t) == strokes(&w.read) && known(core(&w.read).1) { w.read.clone() } else { t }
                });
                let text = settled.clone().unwrap_or_else(|| w.read.clone());
                let settled_ok = settled.is_some();
                by_shape &= settled_ok && unsure == 0;
                let (pre, c, post) = core(&text);
                let real = c.is_empty() || c.split(' ').all(|c| { let (_, c, _) = core(c); c.is_empty() || known(c) || is_number(c) });
                // certain: every letter shape is known. Otherwise both reads have to agree and the word has to exist
                // (or, for names, be read with high confidence).
                // the shapes spell something that is no word and was never read anywhere, where the engine sees a real one:
                // an animated line can teach the font wrong letters ("anyhody")
                let conflict = settled.is_some() && !real && { let (_, seen, _) = core(&w.read); seen.chars().count() > 2 && known(seen) }
                    && by_eye.get(c).copied().unwrap_or(0) == 0;
                let sure = settled.is_some() && !conflict && (unsure == 0
                    || (agreed && text == w.read && ((real && !c.is_empty()) || (w.conf >= 88.0 && c.chars().next().map(|x| x.is_uppercase()).unwrap_or(false)))));
                // letters run together can't be compared one by one: both reads agreeing on a real word is good enough
                let sure = sure || (settled.is_none() && agreed && real && !c.is_empty() && w.conf >= 85.0 && !marked.contains('\u{1}'));
                let mut word = text.clone();
                if sure {
                    if text != w.read {
                        report.fixed.push((w.read.clone(), text.clone()));
                    }
                    if !real && !report.names.contains(&c.to_string()) {
                        report.names.push(c.to_string());
                    }
                } else {
                    let mut settled = false;
                    // a real word spelled by the shapes, read just so by half of the engine's looks and never as another word
                    let spelled_so = (settled_ok && real && !c.is_empty()).then(|| {
                        let same = |t: &str| strokes(t) == strokes(&text);
                        let looks: Vec<String> = again.iter().map(|r| over(line, &w.glyphs, r)).chain([w.read.clone()]).collect();
                        let other_word = looks.iter().any(|t| { let (_, o, _) = core(t); !same(t) && !o.contains(' ') && known(o) });
                        !again.is_empty() && !other_word && looks.iter().filter(|t| same(t)).count() * 2 > looks.len()
                    }).unwrap_or(false);
                    if spelled_so {
                        settled = true;
                    } else if let Some(t) = vote(line, &w.glyphs, &w.read, &other, again, &font, &marked_letters) {
                        if t != w.read {
                            report.fixed.push((w.read.clone(), t.clone()));
                        }
                        word = t;
                        settled = true;
                    } else if let Some(h) = (!again.is_empty()).then(|| heard.get_or_init(listen).as_ref()).flatten() {
                        let (a, b) = ((p.start - 1500) as f64 / 1000.0, (p.end + 1500) as f64 / 1000.0);
                        let low = c.to_lowercase();
                        let near: Vec<&(String, f64, f64)> = h.iter().filter(|x| x.1 >= a && x.1 <= b).collect();
                        let said = crate::wordalign::norm(&low); // the way words are written down when heard: "don't" is "dont"
                        if !said.is_empty() && near.iter().any(|x| x.0 == said) {
                            settled = true;
                        } else if let Some((_, best)) = near.iter().filter(|x| x.0.len() >= 3 && known(&x.0))
                            .map(|x| (edit_distance(&x.0, &said), x))
                            // a real word isn't swapped for a similar one, and a short one is too much of a guess
                            .filter(|(d, _)| *d <= (said.len() / 4).max(1) && said.chars().count() >= 4 && !low.contains(['\'', '’']) && !known(&low) && !known(&said))
                            .min_by_key(|(d, _)| *d) {
                            let fixed = shape_like(&best.0, c);
                            report.heard.push((c.to_string(), fixed.clone()));
                            word = format!("{pre}{fixed}{post}");
                            settled = true;
                        }
                    }
                    if !settled {
                        let more: Vec<String> = again.iter().map(|r| over(line, &w.glyphs, r)).collect();
                        doubtful.push((k, format!("{} [{}, read {} / {}{}]", text, marked.replace('\u{1}', "▯").replace('\u{2}', "?"), w.read, other.join(" "),
                            if more.is_empty() { String::new() } else { format!(" / {}", more.join(" / ")) })));
                    }
                }
                if word.trim().is_empty() {
                    doubtful.push((k, "(a word that came out empty)".into()));
                }
                match out.last_mut().filter(|o| w.glyphs.first().map(|g| dots.contains(g)).unwrap_or(false) && o.ends_with(|c: char| c.is_alphanumeric() || c == '.')) {
                    Some(o) => o.push_str(&word),
                    None => out.push(word),
                }
            }
            // (words the engine saw where there is no ink don't matter when the ink itself is all accounted for)
            if !empty.is_empty() && !by_shape {
                let all_read: String = words.iter().map(|w| w.text.as_str()).collect();
                if strokes(&out.concat()) != strokes(&all_read) {
                    odd_line.extend(empty);
                }
            }
            // the engine and the picture disagree about how many words there are: fine if the extra reads all give this line
            let same = again.iter().filter(|r| strokes(&words_on(line, r).iter().map(|w| w.text.as_str()).collect::<String>()) == strokes(&out.concat())).count();
            if again.is_empty() || same < again.len() {
                doubtful.extend(odd_line.into_iter().map(|w| (k, w)));
            }
            let words_out: Vec<String> = out.iter().flat_map(|w| w.split(' ')).map(String::from).collect();
            if in_pieces(&words_out) {
                // the same letters with the spaces elsewhere ("nois y" / "noisy"): another look may have them right
                let letters = strokes(&words_out.concat());
                let mut splits: HashMap<Vec<String>, usize> = HashMap::new();
                for r in &looks {
                    let ws: Vec<String> = words_on(line, r).iter().map(|w| w.text.clone()).collect();
                    if strokes(&ws.concat()) == letters {
                        *splits.entry(ws).or_default() += 1;
                    }
                }
                let whole = splits.iter().filter(|(w, _)| !in_pieces(w)).max_by_key(|(w, n)| (**n, std::cmp::Reverse((*w).clone()))).map(|(w, _)| w.clone())
                    .or_else(|| put_together(&words_out, &by_eye));
                // every look splits it the same way, and so do the gaps: short names ("En Ringard", "Sa!")
                let certain = splits.len() == 1 && splits.get(&words_out).map(|n| *n >= 4).unwrap_or(false);
                match whole {
                    Some(w) => {
                        report.fixed.push((out.join(" "), w.join(" ")));
                        out = w;
                    }
                    None if certain => {}
                    None => doubtful.push((k, format!("{} [in pieces]", out.join(" ")))),
                }
            }
            if doubtful.len() > doubts_before && !again.is_empty() {
                // nearly every look gives this very line, in real words, and the letters known for sure go with it
                let mut count: HashMap<String, usize> = HashMap::new();
                for r in &looks {
                    *count.entry(words_on(line, r).iter().map(|w| w.text.as_str()).collect::<Vec<_>>().join(" ")).or_default() += 1;
                }
                let (best, n) = count.into_iter().max_by(|a, b| (a.1, &a.0).cmp(&(b.1, &b.0))).unwrap_or_default();
                let real = best.split(' ').all(|w| { let (_, c, _) = core(w); c.is_empty() || known(c) || is_number(c) });
                let plain = !line.glyphs.iter().any(|g| marked_letters.contains_key(&g.shape) || notes.contains(&g.shape));
                let shapes: Vec<Label> = line.glyphs.iter().map(|g| if font.seen[g.shape] < 10 { Label::Unknown } else { font.label(g.shape) }).collect();
                let words = best.split(' ').count();
                if plain && !best.is_empty() && (n == looks.len() || n + 1 == looks.len() && real) && shapes_allow(&strokes(&best), &shapes) {
                    doubtful.truncate(doubts_before);
                    report.fixed.push((out.join(" "), best.clone()));
                    // the engine's | on its own is always an I
                    out = best.split(' ').map(|w| if w.trim_matches(|c: char| c != '|' && !c.is_alphanumeric()) == "|" { w.replace('|', "I") } else { w.to_string() }).collect();
                } else if doubtful.len() - doubts_before >= 4 && n <= 2 && out.iter().filter(|w| core(w).1.chars().count() > 2 && known(core(w).1)).count() * 3 < words.max(out.len()) {
                    // every look sees something else, hardly a word among it: a drawing or a sign in fancy lettering
                    doubtful.truncate(doubts_before);
                    doubtful.push((k, "(a sign that can't be read was left out)".into()));
                    out.clear();
                }
            }
            if !out.is_empty() {
                out_lines.push((out.join(" "), line.italic));
            }
        }
        if out_lines.is_empty() {
            // an empty picture (nothing drawn) is not a subtitle
            texts.push(String::new());
            continue;
        }
        let all_italic = out_lines.iter().all(|l| l.1);
        for l in out_lines.iter_mut() {
            // wide gaps before these marks are lettering, not spaces
            for m in [":", ";", ",", "!", "?"] {
                l.0 = l.0.replace(&format!(" {m}"), m);
            }
        }
        let mut t = if all_italic {
            format!("<i>{}</i>", out_lines.iter().map(|l| l.0.as_str()).collect::<Vec<_>>().join("\n"))
        } else {
            out_lines.iter().map(|(l, i)| if *i { format!("<i>{l}</i>") } else { l.clone() }).collect::<Vec<_>>().join("\n")
        };
        if (p.y as usize) < p.frame_height / 3 {
            t = format!("{{\\an8}}{t}");
        }
        if t.contains('|') && !doubtful.iter().any(|d| d.0 == k) {
            doubtful.push((k, t.replace('\n', " ")));
        }
        texts.push(t);
    }
    (texts, doubtful, report)
    };
    let (mut texts, mut doubtful, mut report) = compose(&HashMap::new());
    if !doubtful.is_empty() {
        let mut which: Vec<usize> = doubtful.iter().map(|d| d.0).collect();
        which.dedup();
        say(format!("Taking a closer look at {} pictures…", which.len()));
        crate::live::phase("Taking a closer look at unclear words", which.len() * 4);
        let looks: Vec<Look> = (2..=5).flat_map(|variant| which.iter().map(move |k| (*k, variant))).map(|(k, variant)| (k, &pics[k], variant)).collect();
        let mut more: HashMap<usize, Vec<Lines>> = HashMap::new();
        for (look, lines) in looks.iter().zip(read_pictures(&looks, &bin, &data, &paths::sub("tmp"), cancelled)?) {
            more.entry(look.0).or_default().push(lines);
        }
        (texts, doubtful, report) = compose(&more);
    }
    // the same thing on screen several times in a row is one doubt
    let mut told = std::collections::HashSet::new();
    doubtful.retain(|(k, w)| told.insert((pics[*k].start / 60_000, w.split(" [").next().unwrap_or(w).to_string())));
    if !doubtful.is_empty() && std::env::var("CAPTIONARR_OCR_FORCE").is_ok() {
        for (k, w) in &doubtful {
            say(format!("DOUBTFUL {} at {}", w, srt_time(pics[*k].start)));
        }
    } else if !doubtful.is_empty() {
        let show = |(k, w): &(usize, String)| format!("{w} at {}", srt_time(pics[*k].start).split(',').next().unwrap_or(""));
        for d in doubtful.iter().take(40) {
            say(format!("Not certain: {}", show(d)));
        }
        if doubtful.len() > MOST_DOUBTS {
            return Err(format!("{} words couldn't be read with certainty", doubtful.len()));
        }
        report.doubts = doubtful.iter().map(|(k, w)| show(&(*k, format!("\"{}\"", w.split(" [").next().unwrap_or(w))))).collect();
        report.to_settle = doubtful.iter().map(|(k, w)| crate::words::Doubt {
            key: 0, start: pics[*k].start, end: pics[*k].end, word: w.split(" [").next().unwrap_or(w).to_string(), text: texts[*k].clone(),
            png: crate::live::picture_png(&pics[*k]).map(|b| crate::words::encode(&b)).unwrap_or_default(),
        }).collect();
    }
    // build the SRT, joining the same text shown again straight after (fades, redraws)
    let mut cues: Vec<(i64, i64, String)> = vec![];
    for (p, t) in pics.iter().zip(texts) {
        if t.is_empty() {
            continue;
        }
        if let Some(last) = cues.iter_mut().rev().take(3).find(|c| c.2 == t && (p.start - c.1).abs() < 120) {
            last.1 = last.1.max(p.end);
            continue;
        }
        cues.push((p.start, p.end, t));
    }
    report.lines = cues.len();
    let mut srt = String::new();
    for (n, (a, b, t)) in cues.iter().enumerate() {
        srt.push_str(&format!("{}\n{} --> {}\n{}\n\n", n + 1, srt_time(*a), srt_time(*b), t));
    }
    Ok((srt, report))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn work_is_shared_evenly() {
        let effort: Vec<u64> = (0..200).map(|i| 1000 + (i * 7919) % 5000).collect();
        let parts = share_work(&effort, 10);
        let sums: Vec<u64> = parts.iter().map(|p| p.iter().map(|i| effort[*i]).sum()).collect();
        assert!(sums.iter().max().unwrap() - sums.iter().min().unwrap() < 1500, "{sums:?}");
        assert!(parts.iter().all(|p| p.windows(2).all(|w| w[0] < w[1])));
        let mut all: Vec<usize> = parts.concat();
        all.sort();
        assert_eq!(all, (0..200).collect::<Vec<_>>());
        assert_eq!(share_work(&[5, 5], 10).len(), 2);
        assert!(share_work(&[], 0).is_empty());
    }
    #[test]
    fn look_alike_strokes() {
        let s = |t: &str| settle_strokes(&t.replace('_', "\u{1}"));
        assert_eq!(s("_").as_deref(), Some("I"));
        assert_eq!(s("-_").as_deref(), Some("-I"));
        assert_eq!(s("_'__").as_deref(), Some("I'll"));
        assert_eq!(s("he__o,").as_deref(), Some("hello,"));
        assert_eq!(s("__:30").as_deref(), Some("11:30"));
        assert_eq!(s("_t").as_deref(), Some("It"));
        assert_eq!(s("_t's").as_deref(), Some("It's"));
        assert_eq!(s("_t'__").as_deref(), Some("It'll"));
        assert_eq!(s("Charm_eta_").as_deref(), Some("Charmletal"));
        assert_eq!(s("$CAMM_N").as_deref(), Some("$CAMMIN"));
        assert_eq!(s("_orek").as_deref(), None);
        assert_eq!(s("Eeeyikes--_").as_deref(), Some("Eeeyikes--I"));
        assert_eq!(s("_deale.").as_deref(), Some("Ideale."));
        assert_eq!(s("_nfuriatin'.").as_deref(), Some("Infuriatin'."));
        assert_eq!(s("_ove").as_deref(), Some("love"));
        assert!(known("don't") && known("I'll") && known("well-known"));
    }
    #[test]
    fn words_in_pieces() {
        let p = |t: &str| in_pieces(&t.split(' ').map(String::from).collect::<Vec<_>>());
        for t in ["S o rr y", "C o nfu S ed", "I'm S oO r ry", "Y'a Il a re C razy"] {
            assert!(p(t), "{t}");
        }
        for t in ["Team D: Cesc, Adrian, and Willy!", "Do it! Mimo! Sa!", "Mage X and I", "It is so, or if we do it to me", "G-Guess I don't", "Mr. T is on TV", "Vitamin C or D is ok", "\"B\" it is"] {
            assert!(!p(t), "{t}");
        }
    }
    #[test]
    fn pieces_go_together() {
        let names: HashMap<String, usize> = [("Noelle".to_string(), 9), ("Yuno".to_string(), 9)].into();
        let j = |t: &str| put_together(&t.split(' ').map(String::from).collect::<Vec<_>>(), &names).map(|v| v.join(" "));
        assert_eq!(j("Ye s, ma'am!").as_deref(), Some("Yes, ma'am!"));
        assert_eq!(j("You're nois y with everyone").as_deref(), Some("You're noisy with everyone"));
        assert_eq!(j("in the name o fjustice,").as_deref(), Some("in the name of justice,"));
        assert_eq!(j("it's for t he best.").as_deref(), Some("it's for the best."));
        assert_eq!(j("team photo w ith or").as_deref(), Some("team photo with or"));
        assert_eq!(j("--N ext!").as_deref(), Some("--Next!"));
        for (a, b) in [("I'm s o clo s e.", "I'm so close."), ("I'm ho m e.", "I'm home."), ("I'm s ure.", "I'm sure."), ("I'm n o ts u r e.", "I'm not sure."),
            ("I'm g o n na d ie.", "I'm gonna die."), ("I'm s o je alo u s !", "I'm so jealous !"), ("I'm s e rio u s.", "I'm serious."),
            ("I'm s o r ry , I'm s o r ry.", "I'm sorry , I'm sorry."), ("Y'a ll a re c razy !", "Y'all are crazy !"), ("Yuno s aid so", "Yuno said so"), ("and Yuno i s here", "and Yuno is here"), ("Tell N oelle that", "Tell Noelle that"), ("I-It' sm e!", "I-It's me!")] {
            assert_eq!(j(a).as_deref(), Some(b));
        }
        assert_eq!(j("Xerx R q"), None);
        assert!(!in_pieces(&"--♪ Fee fi mo-Muli: Puli! ♪".split(' ').map(String::from).collect::<Vec<_>>()));
    }
    #[test]
    fn quotes_are_two_strokes() {
        assert_eq!(strokes("\"Hi\""), vec!['\'', '\'', 'H', 'i', '\'', '\'']);
        assert_eq!(join_quotes(&[('\'', 0, 3), ('\'', 8, 11), ('H', 14, 30)], 50), "\"H");
    }
}
