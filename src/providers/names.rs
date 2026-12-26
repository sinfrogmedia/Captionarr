//! Reading episode numbers, languages and versions out of file and release names, and choosing the right file from
//! a downloaded archive. The rule everywhere: when a name clearly belongs to another episode it is never used.
use regex::Regex;
use std::sync::LazyLock;

/// What a name says about its episode.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Named {
    /// season, first and last episode ("S02E05", "2x05", "S01E01-E03")
    pub eps: Vec<(i64, i64, i64)>,
    /// a clearly marked number without a season: "E52", "Episode 52", " - 52"
    pub number: Option<(i64, i64)>,
    /// other loose numbers that might be the episode ("Show 052 [1080p]")
    pub loose: Vec<i64>,
    /// a season named without an episode ("Season 2", "S02")
    pub season: Option<i64>,
}

fn re(s: &str) -> Regex {
    Regex::new(s).expect("pattern")
}

static NOISE: LazyLock<Regex> = LazyLock::new(|| {
    re(concat!(r"\[[0-9a-f]{8}\]|\b\d{3,4}[pi]\b|\b\d{3,4}\s?x\s?\d{3,4}\b|\b(?:8|10|12)[ -]?bits?\b|\bhi10p?\b|",
               r"\b(?:aac|ac3|e-?ac3|ddp?|dd\+|dts|flac|opus|truehd|atmos|ma)[ .]?\d?(?:[ .][01])?\b|\b[1-9][ .][01]\s?ch\b|\b(?:2|5|7)\.[01]\b|",
               r"\b\d+(?:\.\d+)?\s?(?:mb|gb|kbps|mbps|fps|hz)\b|\b(?:23|24|25|29|30|59|60)[.,]\d{2,3}\b|\b(?:19|20)\d\d\b|\bmp[34]\b|\bcd\s?\d\b|\bv\d\b"))
});
static SE: LazyLock<Regex> = LazyLock::new(|| {
    re(r"s(\d{1,4})[ ._-]{0,3}(?:e|ep|episode)[ ._]?(\d{1,4})((?:[ ._]?-?[ ._]?ep?\d{1,4}|-\d{1,3})*)(?:[^0-9]|$)")
});
static X: LazyLock<Regex> = LazyLock::new(|| re(r"(?:^|[^a-z0-9])(\d{1,2})x(\d{1,4})(?:-(?:\d{1,2}x)?(\d{2,4}))?(?:[^0-9]|$)"));
static WORDS: LazyLock<Regex> = LazyLock::new(|| re(r"season[ ._-]*(\d{1,3})[ ._,-]*(?:episode|ep|e)[ ._-]*(\d{1,4})"));
static S_DASH: LazyLock<Regex> = LazyLock::new(|| re(r"(?:^|[^a-z0-9])(?:s|season[ ._])(\d{1,2})[ ._]+-[ ._]+(\d{1,4})(?:[^0-9a-z]|$)"));
static NTH_DASH: LazyLock<Regex> = LazyLock::new(|| re(r"(\d{1,2})(?:st|nd|rd|th)[ ._]season[ ._]+-[ ._]+(\d{1,4})(?:[^0-9a-z]|$)"));
static MARKED: LazyLock<Regex> = LazyLock::new(|| re(r"(?:^|[^a-z])(?:e|eps?|episode|episodes|#)[ ._-]?(\d{1,4})(?:[ ._]?-[ ._]?e?p?(\d{1,4}))?(?:[^0-9a-z]|$)"));
static DASH: LazyLock<Regex> = LazyLock::new(|| re(r"[ ._]-[ ._]+(\d{1,4})(?:[^0-9a-z.]|\.[^0-9]|\.?$)"));
static LOOSE: LazyLock<Regex> = LazyLock::new(|| re(r"\d+"));
static SEASON: LazyLock<Regex> = LazyLock::new(|| {
    re(r"(?:^|[^a-z0-9])(?:season[ ._-]*(\d{1,3})|s(\d{1,3})|(\d{1,2})(?:st|nd|rd|th)[ ._]season)(?:[^0-9a-z]|$)")
});
static DIGITS: LazyLock<Regex> = LazyLock::new(|| re(r"\d{1,4}"));
static CODEC: LazyLock<Regex> = LazyLock::new(|| re(r"[xh][ .]?26[456]")); // also stuck to a number: "5.1x264"
static VER: LazyLock<Regex> = LazyLock::new(|| re(r"(\d)v\d\b"));

fn n(s: &str) -> i64 {
    s.parse().unwrap_or(-1)
}

/// Read one name (no folders).
pub fn parse(name: &str) -> Named {
    let low = name.to_lowercase().replace('_', " ");
    let low = VER.replace_all(&low, "$1"); // "052v2" is 052
    let low = CODEC.replace_all(&low, " ");
    let t = NOISE.replace_all(&low, " ").into_owned();
    let mut out = Named::default();
    for c in SE.captures_iter(&t) {
        let (s, first) = (n(&c[1]), n(&c[2]));
        // "S01E01E02", "S01E01-E03", "S01E01-03"
        let last = DIGITS.find_iter(&c[3]).map(|m| n(m.as_str())).max().filter(|l| *l > first && *l < first + 100).unwrap_or(first);
        out.eps.push((s, first, last));
    }
    for c in X.captures_iter(&t) {
        let (s, first) = (n(&c[1]), n(&c[2]));
        let last = c.get(3).map(|m| n(m.as_str())).filter(|l| *l > first && *l < first + 100).unwrap_or(first);
        out.eps.push((s, first, last));
    }
    for r in [&*WORDS, &*S_DASH, &*NTH_DASH] {
        if out.eps.is_empty() {
            out.eps.extend(r.captures(&t).map(|c| (n(&c[1]), n(&c[2]), n(&c[2]))));
        }
    }
    if !out.eps.is_empty() {
        return out;
    }
    out.season = SEASON.captures(&t).and_then(|c| (1..=3).find_map(|i| c.get(i)).map(|m| n(m.as_str())));
    if let Some(c) = MARKED.captures(&t).or_else(|| DASH.captures_iter(&t).last()) {
        let first = n(&c[1]);
        let last = c.get(2).map(|m| n(m.as_str())).filter(|l| *l > first && *l < first + 200).unwrap_or(first);
        out.number = Some((first, last));
        return out;
    }
    let t = SEASON.replace_all(&t, "  ");
    for m in LOOSE.find_iter(&t) {
        let before = t[..m.start()].chars().next_back();
        let after = t[m.end()..].chars().next();
        let stuck = |c: Option<char>| c.map(|c| c.is_alphanumeric()).unwrap_or(false);
        if m.len() <= 4 && !stuck(before) && !stuck(after) {
            out.loose.push(n(m.as_str()));
        }
    }
    out
}

/// The episode being looked for. `places`: every season/episode it is known by (all meaning the same episode);
/// `abs`: its number counted straight through the show, when known.
#[derive(Clone, Debug, Default)]
pub struct Wanted {
    pub places: Vec<(i64, i64)>,
    pub abs: Option<i64>,
    /// one long season in the library: a site that filed something under this very episode may still have named it
    /// by real seasons ("S02E27" for the 78th episode). How well it fits the video decides.
    pub long: bool,
}

impl Wanted {
    pub fn is_episode(&self) -> bool {
        !self.places.is_empty()
    }
    fn label(&self) -> String {
        self.places.iter().map(|(s, e)| format!("S{s:02}E{e:02}")).collect::<Vec<_>>().join(" / ")
    }
    fn has(&self, nm: &Named) -> bool {
        nm.eps.iter().any(|(s, a, b)| self.places.iter().any(|(ws, we)| ws == s && a <= we && we <= b))
    }
    /// A later season with a lower number than the library's: the same episode counted by seasons, by the look of it.
    fn renumbered(&self, nm: &Named) -> bool {
        self.long && self.abs.map(|n| nm.eps.iter().any(|(s, a, _)| *s > 1 && *a < n)).unwrap_or(false)
    }
    /// A number without a season can be the number in any of the places, or the straight-through number.
    fn could_be(&self, (a, b): (i64, i64)) -> bool {
        self.places.iter().map(|p| p.1).chain(self.abs).any(|e| a <= e && e <= b)
    }
}

/// True when the name of a single subtitle clearly says it is for a different episode.
pub fn other_episode(name: &str, w: &Wanted) -> bool {
    if !w.is_episode() || name.trim().is_empty() {
        return false;
    }
    let nm = parse(name.rsplit(['/', '\\']).next().unwrap_or(name));
    if !nm.eps.is_empty() {
        return !w.has(&nm) && !w.renumbered(&nm);
    }
    if let Some(num) = nm.number {
        // a season named next to it has to agree too, unless the number is the straight-through one
        return !w.could_be(num);
    }
    // "Show.S03.720p": a season pack of another season
    nm.season.map(|s| s > 0 && !w.places.iter().any(|p| p.0 == s)).unwrap_or(false) && w.abs.is_none()
}

/// Names in many languages, so a file for another language is recognised in a multi-language archive.
const LANGS: &[&[&str]] = &[
    &["en", "eng", "english"], &["es", "spa", "spanish", "esp", "español", "castellano", "latino"], &["fr", "fre", "fra", "french", "français"],
    &["de", "ger", "deu", "german", "deutsch"], &["it", "ita", "italian", "italiano"], &["pt", "por", "portuguese", "pob", "brazilian", "português"],
    &["nl", "dut", "nld", "dutch"], &["sv", "swe", "swedish"], &["no", "nor", "nob", "norwegian"], &["da", "dan", "danish"],
    &["fi", "fin", "finnish"], &["pl", "pol", "polish"], &["ru", "rus", "russian"], &["ja", "jpn", "japanese"], &["ko", "kor", "korean"],
    &["zh", "chi", "zho", "chinese", "chs", "cht"], &["ar", "ara", "arabic"], &["tr", "tur", "turkish"], &["cs", "cze", "ces", "czech"],
    &["hu", "hun", "hungarian"], &["el", "gre", "ell", "greek"], &["he", "heb", "hebrew"], &["ro", "rum", "ron", "romanian"],
    &["hin", "hindi"], &["vi", "vie", "vietnamese"], &["th", "tha", "thai"], &["id", "ind", "indonesian"], &["ms", "may", "msa", "malay"],
    &["uk", "ukr", "ukrainian"], &["hr", "hrv", "croatian"], &["sr", "srp", "serbian"], &["bg", "bul", "bulgarian"], &["sk", "slo", "slk", "slovak"],
    &["sl", "slv", "slovenian"], &["et", "est", "estonian"], &["lv", "lav", "latvian"], &["lt", "lit", "lithuanian"], &["is", "ice", "isl", "icelandic"],
    &["fa", "per", "fas", "persian", "farsi"], &["tam", "tamil"], &["tel", "telugu"], &["ca", "cat", "catalan"], &["fil", "tagalog"],
];
const MARKERS: &[&str] = &["sdh", "hi", "cc", "forced", "default", "full", "signs", "songs", "srt", "ass", "ssa", "vtt", "sub", "subs"];

fn lang_row(t: &str) -> Option<&'static str> {
    LANGS.iter().find(|r| r.contains(&t)).map(|r| r[0])
}

/// Language a file in an archive says it is in: a full name anywhere in its path, or a code at the end of its name.
pub fn language_of(path: &str) -> Option<&'static str> {
    let low = path.to_lowercase();
    let stem = crate::library::stem_of(&low);
    let words: Vec<&str> = stem.split(|c: char| !c.is_alphanumeric()).filter(|t| !t.is_empty()).collect();
    // codes only count at the very end (before markers like "sdh"): "it", "no" and "is" are also words of a title
    for t in words.iter().rev() {
        if t.len() <= 3 {
            if let Some(l) = lang_row(t) {
                return Some(l);
            }
        }
        if !MARKERS.contains(t) && t.parse::<u32>().is_err() {
            break;
        }
    }
    let dirs = low.rsplit_once(['/', '\\']).map(|x| x.0.to_string()).unwrap_or_default();
    let last_dir = dirs.rsplit(['/', '\\']).next().unwrap_or("").to_string();
    words.iter().rev().take(3).copied().find_map(|t| (t.len() > 3).then(|| lang_row(t)).flatten())
        .or_else(|| last_dir.split(|c: char| !c.is_alphanumeric()).filter(|t| t.len() > 3 || last_dir.len() <= 3).find_map(lang_row))
}

/// The path spells a language out ("Spanish"), rather than ending in a short code.
fn names_language(path: &str) -> bool {
    path.to_lowercase().split(|c: char| !c.is_alphanumeric()).any(|t| t.chars().count() > 3 && lang_row(t).is_some())
}

fn has_word(name: &str, list: &[&str]) -> bool {
    name.to_lowercase().split(|c: char| !c.is_alphanumeric()).any(|t| list.contains(&t))
}

pub fn is_partial(name: &str) -> bool {
    has_word(name, &["forced", "signs", "songs", "foreign", "karaoke"]) && !has_word(name, &["full", "dialogue", "dialog"])
}

pub fn is_sdh(name: &str) -> bool {
    has_word(name, &["sdh", "hi", "cc", "hearing"])
}

static CD: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)(?:^|[^a-z0-9])(?:cd|dis[ck]|part)[ ._-]?([1-9])(?:[^0-9]|$)"));

/// "CD1"/"CD2": one half of a film split over two files. Its times never fit the whole film.
pub fn is_half(name: &str) -> bool {
    CD.is_match(name)
}

pub struct ArchiveFile {
    pub name: String,
    pub size: u64,
}

/// Which file of an archive to use, or why none. `pack_season`: the season the whole archive is for, if known.
pub fn choose(files: &[ArchiveFile], w: &Wanted, pack_season: Option<i64>, language: &str, skip_sdh: bool) -> Result<usize, String> {
    let mut pool: Vec<usize> = (0..files.len()).collect();
    if w.is_episode() {
        pool = episode_files(files, w, pack_season)?;
    }
    // the right language, then a full subtitle rather than signs/forced, then .srt, then SDH or not, then the longest
    let lone = files.len() == 1; // "Say.It.srt" on its own isn't Italian
    let right: Vec<usize> = pool.iter().copied()
        .filter(|&i| language_of(&files[i].name).map(|l| l == language || (lone && !names_language(&files[i].name))).unwrap_or(true)).collect();
    if right.is_empty() {
        return Err("the archive only has other languages".into());
    }
    let named: Vec<usize> = right.iter().copied().filter(|&i| language_of(&files[i].name).is_some()).collect();
    let pool = if named.is_empty() { right } else { named };
    let pool: Vec<usize> = pool.into_iter().filter(|&i| !is_partial(&files[i].name)).collect();
    if pool.is_empty() {
        return Err("the archive only has a signs/forced subtitle".into());
    }
    if !w.is_episode() {
        let whole: Vec<usize> = pool.iter().copied().filter(|&i| !is_half(&files[i].name)).collect();
        if whole.is_empty() && pool.len() > 1 {
            return Err("the subtitle is split into several parts (CD1/CD2)".into());
        }
    }
    let srt = |i: usize| files[i].name.to_lowercase().ends_with(".srt");
    pool.into_iter()
        .max_by_key(|&i| {
            let f = &files[i];
            (!(!w.is_episode() && is_half(&f.name)), srt(i), !(skip_sdh && is_sdh(&f.name)), f.size)
        })
        .ok_or_else(|| "the archive has no subtitle file".into())
}

/// The files of an archive that belong to the wanted episode.
fn episode_files(files: &[ArchiveFile], w: &Wanted, pack_season: Option<i64>) -> Result<Vec<usize>, String> {
    // each file: what its own name says, or else what the folder it sits in says ("Show.S01E05.1080p/2_English.srt")
    let mut named: Vec<Named> = files.iter().map(|f| {
        let mut parts = f.name.rsplit(['/', '\\']);
        let own = parts.next().unwrap_or("");
        let mut nm = parse(&crate::library::stem_of(own));
        let bare_lang = {
            let words: Vec<String> = own.to_lowercase().split(|c: char| !c.is_alphanumeric()).filter(|t| !t.is_empty()).map(String::from).collect();
            words.iter().all(|t| lang_row(t).is_some() || MARKERS.contains(&t.as_str()) || t.parse::<u32>().is_ok()) && words.iter().any(|t| lang_row(t).is_some())
        };
        if bare_lang {
            nm = Named::default(); // "2_English.srt": the number is a track number
        }
        if nm.eps.is_empty() {
            for dir in parts {
                let d = parse(dir);
                if !d.eps.is_empty() && nm.number.is_none() && nm.loose.is_empty() {
                    return d;
                }
                nm.season = nm.season.or(d.season);
                if nm.number.is_none() && nm.loose.is_empty() && d.number.is_some() {
                    nm.number = d.number;
                }
            }
        }
        nm
    }).collect();
    // loose numbers: the ones every file has belong to the show's name ("Zom 100", "86"); of the rest take the last
    if files.len() >= 2 {
        let all: Vec<Vec<i64>> = named.iter().filter(|x| x.eps.is_empty() && x.number.is_none()).map(|x| x.loose.clone()).collect();
        for x in named.iter_mut().filter(|x| x.eps.is_empty() && x.number.is_none()) {
            x.number = x.loose.iter().copied().filter(|v| !all.iter().all(|l| l.contains(v))).next_back().map(|v| (v, v));
        }
    }
    let hits: Vec<usize> = (0..files.len()).filter(|&i| w.has(&named[i])).collect();
    if !hits.is_empty() {
        return Ok(hits);
    }
    // files numbered without a season
    let numbered: Vec<(usize, (i64, i64))> = (0..files.len()).filter(|&i| named[i].eps.is_empty()).filter_map(|i| Some((i, named[i].number?))).collect();
    if !numbered.is_empty() {
        let lowest = numbered.iter().map(|x| x.1 .0).min().unwrap_or(0);
        let fits = |i: usize, (a, b): (i64, i64)| -> bool {
            let season = named[i].season.or(pack_season);
            let inside = |e: i64| a <= e && e <= b;
            if let Some(abs) = w.abs {
                // straight through the show; a pack of one season that starts at 1 counts within that season instead
                let own_count = season.map(|s| s > 1).unwrap_or(false) && lowest <= 1;
                if !own_count && inside(abs) {
                    return true;
                }
            }
            // the number within a season: the season has to be known, and a pack of a later season that doesn't
            // start at 1 is numbered straight through (52, 53, …), so its numbers mean something else
            w.places.iter().any(|(ws, we)| season == Some(*ws) && inside(*we) && (*ws <= 1 || lowest <= 1 || numbered.len() < 3))
        };
        let hits: Vec<usize> = numbered.iter().filter(|(i, r)| fits(*i, *r)).map(|x| x.0).collect();
        if !hits.is_empty() {
            return Ok(hits);
        }
    }
    let other: Vec<usize> = (0..files.len()).filter(|&i| !named[i].eps.is_empty() || named[i].number.is_some()).collect();
    if files.len() == 1 {
        let nm = &named[0];
        if !nm.eps.is_empty() {
            let (s, a, _) = nm.eps[0];
            return Err(format!("the file inside is for S{s:02}E{a:02}, not {}", w.label()));
        }
        if let Some(num) = nm.number.filter(|x| !w.could_be(*x)) {
            return Err(format!("the file inside is for episode {}, not {}", num.0, w.label()));
        }
        return Ok(vec![0]);
    }
    let plain: Vec<usize> = (0..files.len()).filter(|i| !other.contains(i)).collect();
    if other.len() >= 2 || plain.is_empty() {
        return Err(format!("this pack doesn't have {} ({} other files)", w.label(), files.len()));
    }
    Ok(plain)
}

// ------------------------------------------------------------------------------------------------ titles
/// Words of a title for comparing: lower case, no accents-only differences, number words as digits, no "the/a".
fn title_words(s: &str) -> Vec<String> {
    let nums = ["zero", "one", "two", "three", "four", "five", "six", "seven", "eight", "nine", "ten"];
    let s = s.to_lowercase().replace(['’', '‘', '\'', '`'], "").replace('&', " and ");
    s.split(|c: char| !c.is_alphanumeric())
        .filter(|t| !t.is_empty() && !["the", "a", "an"].contains(t))
        .map(|t| match (nums.iter().position(|x| *x == t), t) {
            (Some(i), _) => i.to_string(),
            (_, "ii") => "2".into(),
            (_, "iii") => "3".into(),
            (_, "iv") => "4".into(),
            _ => t.to_string(),
        })
        .collect()
}

/// A title that says something ("Episode 5" or "TBA" doesn't).
pub fn real_title(t: &str) -> bool {
    let w = title_words(t);
    !w.is_empty() && !(w.iter().all(|x| ["episode", "ep", "chapter", "part", "tba", "tbd"].contains(&x.as_str()) || x.parse::<u32>().is_ok()))
}

/// Two episode titles name the same episode: most words are shared, both ways, and their numbers agree
/// ("The Siege, Part 1" is not "The Siege, Part 2").
pub fn titles_match(ours: &str, theirs: &str) -> bool {
    let (a, b) = (title_words(ours), title_words(theirs));
    if a.is_empty() || b.is_empty() {
        return false;
    }
    let digits = |v: &[String]| { let mut d: Vec<String> = v.iter().filter(|t| t.chars().all(|c| c.is_ascii_digit())).cloned().collect(); d.sort(); d };
    if digits(&a) != digits(&b) {
        return false;
    }
    if a.concat() == b.concat() {
        return true;
    }
    let share = |x: &[String], y: &[String]| x.iter().filter(|w| y.contains(w)).count() * 10 >= x.len() * 7;
    share(&a, &b) && share(&b, &a)
}

/// One episode of a show as the subtitle sites list it.
#[derive(Clone, Debug, PartialEq)]
pub struct Listed {
    pub season: i64,
    pub episode: i64,
    pub title: String,
}

/// Where an episode of the library sits in the sites' numbering.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Place {
    /// season/episode the sites use, when it differs from the library's
    pub alt: Option<(i64, i64)>,
    /// how that was worked out
    pub by_title: bool,
    /// the library's own number doesn't exist on the sites, so both numbers can only mean this episode
    pub same: bool,
    /// number counted straight through the show
    pub abs: Option<i64>,
}

pub fn place(season: i64, episode: i64, title: &str, list: &[Listed]) -> Place {
    let mut out = Place::default();
    if season <= 0 || episode <= 0 || list.is_empty() {
        if season == 1 {
            out.abs = Some(episode);
        }
        return out;
    }
    // season lengths, trusted only while each season is listed without gaps
    let mut lengths: Vec<i64> = vec![];
    for s in 1.. {
        let mut eps: Vec<i64> = list.iter().filter(|l| l.season == s && l.episode > 0).map(|l| l.episode).collect();
        eps.sort();
        eps.dedup();
        if eps.is_empty() || *eps.last().unwrap() != eps.len() as i64 {
            break;
        }
        lengths.push(eps.len() as i64);
    }
    let own = list.iter().find(|l| l.season == season && l.episode == episode);
    if season == 1 {
        out.abs = Some(episode);
    } else if own.is_some() && lengths.len() as i64 >= season - 1 {
        out.abs = Some(lengths[..(season - 1) as usize].iter().sum::<i64>() + episode);
    }
    let real = real_title(title);
    let own_title_ok = own.map(|l| !real || !real_title(&l.title) || titles_match(title, &l.title));
    if own_title_ok == Some(true) {
        return out;
    }
    if real {
        let mut hits: Vec<&Listed> = list.iter().filter(|l| l.season > 0 && titles_match(title, &l.title)).collect();
        if hits.len() > 1 {
            let exact: Vec<&Listed> = hits.iter().copied().filter(|l| title_words(&l.title) == title_words(title)).collect();
            if !exact.is_empty() {
                hits = exact;
            }
        }
        if hits.len() == 1 {
            out.alt = Some((hits[0].season, hits[0].episode));
            out.by_title = true;
            out.same = own.is_none();
            return out;
        }
    }
    if own.is_none() && season == 1 && lengths.first().map(|n| episode > *n).unwrap_or(false) {
        // one long season in the library, real seasons on the sites: count through them
        let mut left = episode;
        for (i, len) in lengths.iter().enumerate() {
            if left <= *len {
                out.alt = Some((i as i64 + 1, left));
                out.same = true;
                break;
            }
            left -= len;
        }
    }
    out
}

// ------------------------------------------------------------------------------------------------ language
/// Is this subtitle text really English? Sites mislabel some. Short texts get the benefit of the doubt.
pub fn looks_english(text: &str) -> bool {
    let (words, common, foreign) = english_words(text);
    words + foreign < 60 || (common * 100 >= words * 12 && foreign * 4 < words)
}

/// English beyond doubt (when another language was asked for).
pub fn surely_english(text: &str) -> bool {
    let (words, common, foreign) = english_words(text);
    words >= 60 && common * 100 >= words * 22 && foreign * 20 < words
}

/// (words, common English ones among them, words in other alphabets)
fn english_words(text: &str) -> (usize, usize, usize) {
    // common English words that aren't also common in Spanish, French, German, Italian…
    const COMMON: &[&str] = &["the", "you", "to", "and", "it", "is", "that", "of", "what", "this", "we", "my", "your", "for", "was", "have", "be",
                              "not", "are", "don", "with", "she", "they", "but", "know", "there", "here", "just", "all", "right"];
    let (mut words, mut common, mut foreign) = (0usize, 0usize, 0usize);
    for line in text.lines() {
        let l = line.trim();
        if l.contains("-->") || l.is_empty() || l.chars().all(|c| c.is_ascii_digit()) {
            continue;
        }
        let l = l.strip_prefix("Dialogue:").map(|r| r.splitn(10, ',').last().unwrap_or("")).unwrap_or(l);
        for w in l.to_lowercase().split(|c: char| !c.is_alphabetic()).filter(|w| !w.is_empty()) {
            words += 1;
            if COMMON.contains(&w) {
                common += 1;
            } else if w.chars().any(|c| c as u32 > 0x24F) {
                foreign += 1;
            }
        }
    }
    (words, common, foreign)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn files(names: &[&str]) -> Vec<ArchiveFile> {
        names.iter().enumerate().map(|(i, n)| ArchiveFile { name: n.to_string(), size: 1000 + i as u64 }).collect()
    }
    fn w(s: i64, e: i64) -> Wanted {
        Wanted { places: vec![(s, e)], abs: (s == 1).then_some(e), long: false }
    }
    fn pick(names: &[&str], w: &Wanted, season: Option<i64>) -> Result<String, String> {
        choose(&files(names), w, season, "en", true).map(|i| names[i].to_string())
    }

    #[test]
    fn reads_names() {
        let eps = |s: &str| parse(s).eps;
        assert_eq!(eps("Black.Clover.S02E01.1080p.x264"), [(2, 1, 1)]);
        assert_eq!(eps("show s1.e02 720p"), [(1, 2, 2)]);
        assert_eq!(eps("Show - 2x01 - Title"), [(2, 1, 1)]);
        assert_eq!(eps("Show.S01E01-E03.WEB"), [(1, 1, 3)]);
        assert_eq!(eps("Show.S01E01E02.WEB"), [(1, 1, 2)]);
        assert_eq!(eps("Show Season 2 Episode 11"), [(2, 11, 11)]);
        assert_eq!(eps("[SubsPlease] Show S2 - 05 (1080p) [A1B2C3D4]"), [(2, 5, 5)]);
        assert_eq!(eps("[X] Show 2nd Season - 05 [1080p]"), [(2, 5, 5)]);
        assert!(eps("Movie.2019.1920x1080.DD5.1x264").is_empty());
        let num = |s: &str| parse(s).number;
        assert_eq!(num("[HorribleSubs] Black Clover - 052v2 [1080p]"), Some((52, 52)));
        assert_eq!(num("Black Clover E52"), Some((52, 52)));
        assert_eq!(num("Zom 100 - 05 [720p]"), Some((5, 5)));
        assert_eq!(num("Black Clover Episode 152 English"), Some((152, 152)));
        assert_eq!(parse("Black_Clover_052_[1080p]").loose, [52]);
        assert_eq!(parse("Show.S02.1080p.BluRay").season, Some(2));
        assert_eq!(parse("Show Season 3").season, Some(3));
        assert_eq!(num("Show.S02.1080p.BluRay"), None);
    }

    #[test]
    fn single_names_of_another_episode() {
        assert!(other_episode("Black.Clover.S01E03.1080p", &w(1, 52)));
        assert!(!other_episode("Black.Clover.S01E52.1080p", &w(1, 52)));
        assert!(other_episode("[HS] Black Clover - 05 [1080p]", &w(1, 52)));
        // filed under the 78th episode, named by real seasons
        let long = Wanted { places: vec![(1, 78)], abs: Some(78), long: true };
        assert!(!other_episode("Black Clover (TV) - S02E27 [l080p][Eng]", &long));
        assert!(other_episode("Black Clover - S01E77 [1080p]", &long) && other_episode("Black Clover - S02E79", &long));
        assert!(!other_episode("[HS] Black Clover - 52 [1080p]", &Wanted { places: vec![(2, 1)], abs: Some(52), long: false }));
        assert!(!other_episode("WEB-DL 1080p NF", &w(1, 52)));
        assert!(!other_episode("", &w(1, 52)));
        assert!(other_episode("Show.S03.COMPLETE.720p", &w(2, 5)));
        assert!(!other_episode("Show.S02E04-E06.720p", &w(2, 5)));
        assert!(!other_episode("Some.Movie.S01E01", &Wanted::default()));
    }

    #[test]
    fn packs() {
        // seasons, folders and odd names
        assert_eq!(pick(&["Show.S01E01.srt", "Show.S01E02.srt"], &w(1, 2), None).unwrap(), "Show.S01E02.srt");
        assert!(pick(&["Show.S01E01.srt", "Show.S01E02.srt"], &w(1, 3), None).is_err());
        assert!(pick(&["Show.S01E01.srt", "Show.S01E02.srt"], &w(2, 1), None).is_err());
        assert_eq!(pick(&["Show 2x01.srt", "Show 2x02.srt", "Show 1x02.srt"], &w(2, 2), None).unwrap(), "Show 2x02.srt");
        assert_eq!(pick(&["a/E51.srt", "a/E52.srt", "a/E53.srt"], &w(1, 52), None).unwrap(), "a/E52.srt");
        assert_eq!(pick(&["[G] Black Clover - 052 [1080p].srt", "[G] Black Clover - 053 [1080p].srt"], &w(1, 52), None).unwrap(), "[G] Black Clover - 052 [1080p].srt");
        assert_eq!(pick(&["Season 1/01 - Pilot.srt", "Season 1/02 - Two.srt", "Season 2/01 - Back.srt", "Season 2/02 - More.srt"], &w(2, 1), None).unwrap(), "Season 2/01 - Back.srt");
        assert_eq!(pick(&["Season 1/01.srt", "Season 1/02.srt", "Season 2/01.srt", "Season 2/02.srt"], &w(2, 2), None).unwrap(), "Season 2/02.srt");
        // tracks in a folder per episode
        let subs = ["Subs/Show.S01E01.1080p/2_English.srt", "Subs/Show.S01E01.1080p/3_Spanish.srt",
                    "Subs/Show.S01E02.1080p/2_English.srt", "Subs/Show.S01E02.1080p/3_Spanish.srt"];
        assert_eq!(pick(&subs, &w(1, 2), None).unwrap(), subs[2]);
        // titles with numbers in them
        assert_eq!(pick(&["86 01.srt", "86 02.srt", "86 03.srt"], &w(1, 2), None).unwrap(), "86 02.srt");
        assert!(pick(&["86 01.srt", "86 02.srt", "86 03.srt"], &w(1, 86), None).is_err());
    }

    #[test]
    fn packs_numbered_straight_through() {
        let second = ["Show - 52.srt", "Show - 53.srt", "Show - 54.srt", "Show - 60.srt"];
        // season 2 pack numbered 52…: its "60" is not S02E60
        assert!(pick(&second, &w(2, 60), Some(2)).is_err());
        assert_eq!(pick(&second, &Wanted { places: vec![(2, 1)], abs: Some(52), long: false }, Some(2)).unwrap(), "Show - 52.srt");
        // season 2 pack numbered from 1
        let own = ["Show - 01.srt", "Show - 02.srt", "Show - 03.srt"];
        assert_eq!(pick(&own, &Wanted { places: vec![(2, 1)], abs: Some(52), long: false }, Some(2)).unwrap(), "Show - 01.srt");
        // no idea which season: don't guess
        assert!(pick(&own, &w(2, 1), None).is_err());
        // a whole-show pack
        assert_eq!(pick(&own, &w(1, 3), None).unwrap(), "Show - 03.srt");
    }

    #[test]
    fn single_file_archives() {
        assert!(pick(&["Show.S01E03.srt"], &w(1, 4), None).is_err());
        assert!(pick(&["Show - 03.srt"], &w(1, 4), None).is_err());
        assert_eq!(pick(&["Show.S01E04.srt"], &w(1, 4), None).unwrap(), "Show.S01E04.srt");
        assert_eq!(pick(&["whatever.srt"], &w(1, 4), None).unwrap(), "whatever.srt");
        assert_eq!(pick(&["Some.Movie.2019.srt"], &Wanted::default(), None).unwrap(), "Some.Movie.2019.srt");
    }

    #[test]
    fn languages_and_variants() {
        assert_eq!(pick(&["Movie.fr.srt", "Movie.en.srt", "Movie.es.srt"], &Wanted::default(), None).unwrap(), "Movie.en.srt");
        assert!(pick(&["Movie.fr.srt", "Movie.es.srt"], &Wanted::default(), None).is_err());
        assert_eq!(pick(&["French/Movie.srt", "English/Movie.srt"], &Wanted::default(), None).unwrap(), "English/Movie.srt");
        assert_eq!(pick(&["Movie.en.srt", "Movie.en.sdh.srt"], &Wanted::default(), None).unwrap(), "Movie.en.srt");
        assert_eq!(pick(&["Movie.en.srt", "Movie.en.forced.srt"], &Wanted::default(), None).unwrap(), "Movie.en.srt");
        assert!(pick(&["Movie.en.forced.srt"], &Wanted::default(), None).is_err());
        assert!(pick(&["Movie.cd1.srt", "Movie.cd2.srt"], &Wanted::default(), None).is_err());
        assert_eq!(pick(&["S01E01.en.srt", "S01E01.es.srt", "S01E02.es.srt", "S01E02.en.srt"], &w(1, 2), None).unwrap(), "S01E02.en.srt");
        assert_eq!(pick(&["Say.It.srt"], &Wanted::default(), None).unwrap(), "Say.It.srt");
        assert_eq!(language_of("Let It Go.srt"), None);
        assert_eq!(language_of("Movie.eng.sdh.srt"), Some("en"));
        assert_eq!(language_of("3_Spanish.srt"), Some("es"));
    }

    #[test]
    fn episode_titles() {
        assert!(titles_match("Whoever’s Strongest Wins", "Whoever's Strongest Wins"));
        assert!(titles_match("The Man Named Fanzell, Continued", "The Man Named Fanzell Continued"));
        assert!(titles_match("The 5 Spirit Guardians", "The Five Spirit Guardians"));
        assert!(!titles_match("The Man Named Fanzell, Continued", "The Battlefield Decision"));
        assert!(!titles_match("Behind the Mask", "Never Again"));
        assert!(!titles_match("The Siege (1)", "The Siege (2)"));
        assert!(!titles_match("The Siege, Part One", "The Siege, Part Two"));
        assert!(!titles_match("", "Anything"));
        assert!(!real_title("Episode 12"));
    }

    fn show(lengths: &[i64]) -> Vec<Listed> {
        let mut out = vec![];
        for (s, n) in lengths.iter().enumerate() {
            for e in 1..=*n {
                out.push(Listed { season: s as i64 + 1, episode: e, title: format!("Tale {} {e}", ["alpha", "beta", "gamma", "delta"][s]) });
            }
        }
        out
    }

    #[test]
    fn one_long_season_is_mapped_to_real_ones() {
        let list = show(&[51, 51, 52, 16]);
        let p = place(1, 52, "", &list);
        assert_eq!((p.alt, p.same, p.abs), (Some((2, 1)), true, Some(52)));
        assert_eq!(place(1, 170, "", &list).alt, Some((4, 16)));
        assert_eq!(place(1, 171, "", &list).alt, None);
        assert_eq!(place(1, 7, "Tale alpha 7", &list).alt, None);
        assert_eq!(place(2, 3, "", &list).abs, Some(54));
        // the title decides when it is known
        let p = place(1, 60, "Tale gamma 4", &list);
        assert_eq!((p.alt, p.by_title), (Some((3, 4)), true));
        // seasons with holes in them aren't counted through
        let holes: Vec<Listed> = list.iter().filter(|l| !(l.season == 1 && l.episode == 9)).cloned().collect();
        assert_eq!(place(1, 52, "", &holes).alt, None);
    }

    #[test]
    fn different_order_is_found_by_title() {
        let list = vec![Listed { season: 5, episode: 3, title: "Alpha Dog".into() }, Listed { season: 5, episode: 4, title: "Second Wind".into() }];
        let p = place(5, 3, "Second Wind", &list);
        assert_eq!((p.alt, p.by_title, p.same), (Some((5, 4)), true, false));
        assert_eq!(place(5, 3, "Alpha Dog", &list).alt, None);
        assert_eq!(place(5, 3, "Episode 3", &list).alt, None);
    }

    #[test]
    fn english_check() {
        let en = "What are you doing in this house? I told you to leave it to me and the boys.\n".repeat(20);
        let es = "¿Qué estás haciendo en esta casa? Te dije que me lo dejaras a mí y a los chicos.\n".repeat(20);
        let ja = "何をしているんだ お前は この家で 言っただろう 俺に 任せろと 仲間に も\n".repeat(20);
        assert!(looks_english(&en));
        assert!(!looks_english(&es));
        assert!(!looks_english(&ja));
        assert!(looks_english("Short"));
    }
}
