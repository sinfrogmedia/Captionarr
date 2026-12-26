//! Subtitle sources: OpenSubtitles.com, SubDL, Wyzie, Podnapisi, Gestdown (Addic7ed, TV), YIFY (movies).
use anyhow::{anyhow, bail, Result};
use parking_lot::Mutex;
use regex::Regex;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::io::{Read, Seek, SeekFrom};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use crate::config;
use crate::library::lang3;
use crate::stats::STATS;

pub(crate) mod names;
use names::{ArchiveFile, Listed, Wanted};

const UA: &str = concat!("Captionarr v", env!("CARGO_PKG_VERSION"));

static HTTP: LazyLock<reqwest::blocking::Client> = LazyLock::new(|| {
    reqwest::blocking::Client::builder()
        .connect_timeout(Duration::from_secs(12))
        .timeout(Duration::from_secs(45))
        .user_agent(UA)
        .build()
        .expect("http")
});

/// (season, first, last) episode a file name says it holds, when it names more than one.
pub fn episodes_in_name(name: &str) -> Option<(i64, i64, i64)> {
    names::parse(&crate::library::stem_of(name)).eps.first().copied().filter(|(_, a, b)| b > a)
}

/// Nothing a subtitle site sends should be bigger than this (a whole-show pack is a few MB).
const MAX_BYTES: u64 = 60 * 1024 * 1024;

/// What a search needs to know about the video.
#[derive(Clone, Debug, Default)]
pub struct Query {
    pub kind: String, // movie | episode
    pub title: String,
    pub year: i64,
    pub imdb: String,
    pub series_title: String,
    pub series_imdb: String,
    pub series_tvdb: String,
    pub season: i64,
    pub episode: i64,
    /// the last episode in the file when it holds several, else 0
    pub episode_end: i64,
}

#[derive(Clone, Debug, Default)]
pub struct Candidate {
    pub provider: &'static str,
    pub reference: String,
    pub release: String,
    /// name of the subtitle file itself, when the site tells
    pub file: String,
    pub hi: bool,
    pub score: i64,
    /// the season a season pack is for
    pub pack: Option<i64>,
    /// what the site was asked for (filled in after the search)
    wanted: Wanted,
}

/// A source won't serve us for a while: its daily limit is used up, or it said "too many requests".
#[derive(Debug)]
pub struct Unavailable {
    pub why: String,
    pub wait: Duration,
}
impl std::fmt::Display for Unavailable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.why)
    }
}
impl std::error::Error for Unavailable {}

fn unavailable(why: &str, wait: Duration) -> anyhow::Error {
    anyhow::Error::new(Unavailable { why: why.into(), wait })
}

const HOUR: Duration = Duration::from_secs(3600);

fn imdb_num(s: &str) -> Option<i64> {
    s.trim_start_matches('t').parse().ok().filter(|n| *n > 0)
}

/// Test builds only: CAPTIONARR_TEST_NET=http://127.0.0.1:PORT sends every request to a local stand-in
/// (https://host/path becomes http://127.0.0.1:PORT/host/path).
fn url(u: &str) -> String {
    #[cfg(debug_assertions)]
    if let Ok(base) = std::env::var("CAPTIONARR_TEST_NET") {
        return u.replacen("https://", &format!("{base}/"), 1);
    }
    u.to_string()
}

/// What went wrong with a request, in plain words (never the address: some carry an API key).
fn network_error(e: reqwest::Error) -> anyhow::Error {
    anyhow!("{}", if e.is_timeout() {
        "the site took too long to answer"
    } else if e.is_connect() {
        "can't connect to the site"
    } else if e.is_redirect() {
        "the site kept redirecting"
    } else if e.is_decode() {
        "the site sent something unreadable"
    } else {
        "the connection broke off"
    })
}

/// "Retry-After": seconds, or a date.
fn retry_after(r: &reqwest::blocking::Response) -> Option<Duration> {
    let v = r.headers().get("retry-after")?.to_str().ok()?.trim().to_string();
    parse_retry_after(&v, chrono::Utc::now().timestamp())
}

fn parse_retry_after(v: &str, now: i64) -> Option<Duration> {
    let secs = match v.parse::<i64>() {
        Ok(s) => s,
        Err(_) => chrono::DateTime::parse_from_rfc2822(v).ok()?.timestamp() - now,
    };
    Some(Duration::from_secs(secs.clamp(1, 24 * 3600) as u64))
}

/// Send a request. "Too many requests" with a short wait is waited out once; a longer one becomes `Unavailable`.
/// A site that is briefly down (502–504) is asked once more. Other answers are returned as they are.
fn send(req: reqwest::blocking::RequestBuilder) -> Result<reqwest::blocking::Response> {
    send_with(req, true)
}

/// Answers of any kind that came back from the internet, to tell a dead site from a dead connection.
static ANSWERS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// `patient`: ask once more when the site is briefly down.
fn send_with(req: reqwest::blocking::RequestBuilder, patient: bool) -> Result<reqwest::blocking::Response> {
    let again = req.try_clone();
    let r = req.send().map_err(network_error)?;
    ANSWERS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let status = r.status().as_u16();
    let wait = match status {
        429 => retry_after(&r).unwrap_or(Duration::from_secs(2)),
        502..=504 if patient => Duration::from_secs(2),
        _ => return Ok(r),
    };
    let r = match again {
        Some(req) if wait <= Duration::from_secs(10) => {
            std::thread::sleep(wait);
            req.send().map_err(network_error)?
        }
        _ => r,
    };
    if r.status().as_u16() == 429 {
        return Err(unavailable("too many requests", retry_after(&r).unwrap_or(Duration::from_secs(15 * 60)).max(Duration::from_secs(60))));
    }
    Ok(r)
}

/// An unsuccessful answer as an error that says what it means.
fn check(r: reqwest::blocking::Response) -> Result<reqwest::blocking::Response> {
    let s = r.status();
    if s.is_success() {
        return Ok(r);
    }
    let c = s.as_u16();
    Err(match c {
        401 | 403 => anyhow!("the site refused the request — check its API key in Settings (HTTP {c})"),
        402 => unavailable("daily limit reached", HOUR),
        404 | 410 => anyhow!("the site no longer has it (HTTP {c})"),
        500.. => anyhow!("the site is having trouble (HTTP {c})"),
        _ => anyhow!("the site answered HTTP {c}"),
    })
}

fn json_of(r: reqwest::blocking::Response) -> Result<Value> {
    r.json().map_err(|_| anyhow!("the site sent something unreadable"))
}

fn get_json(u: &str, params: &[(&str, String)]) -> Result<Value> {
    json_of(check(send(HTTP.get(url(u)).query(params).header("Accept", "application/json"))?)?)
}

fn get_bytes(u: &str, headers: &[(&str, String)]) -> Result<(Vec<u8>, String)> {
    let mut req = HTTP.get(url(u));
    for (k, v) in headers {
        req = req.header(*k, v);
    }
    let r = check(send(req)?)?;
    let ct = r.headers().get("content-type").and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
    let mut b = vec![];
    r.take(MAX_BYTES + 1).read_to_end(&mut b).map_err(|_| anyhow!("the download broke off"))?;
    if b.len() as u64 > MAX_BYTES {
        bail!("the download is far too big to be a subtitle");
    }
    Ok((b, ct))
}

// ------------------------------------------------------------------------------------------------ helpers
fn tokens(s: &str) -> HashSet<String> {
    s.to_lowercase().split(|c: char| !c.is_ascii_alphanumeric()).filter(|t| t.len() > 1).map(String::from).collect()
}

/// How well a subtitle's release name matches the video's file name (up to 60; lower when it's for another cut).
pub fn release_score(release: &str, video_file: &str) -> i64 {
    let v = tokens(&crate::library::stem_of(video_file));
    let r = tokens(release);
    if v.is_empty() || r.is_empty() {
        return 0;
    }
    let groups: &[&[&str]] = &[
        &["bluray", "bdrip", "brrip", "remux", "bdremux"], &["webdl", "web", "webrip", "amzn", "nf", "dsnp", "hmax"],
        &["hdtv"], &["dvdrip", "dvd"], &["2160p"], &["1080p"], &["720p"], &["480p"],
    ];
    let has = |set: &HashSet<String>, g: &[&str]| g.iter().any(|t| set.contains(*t));
    let mut score = 0;
    for g in groups {
        if has(&v, g) && has(&r, g) {
            score += 10;
        }
    }
    score += (2 * v.intersection(&r).count() as i64).min(20);
    for g in [&["extended"][..], &["directors", "director"], &["unrated", "uncut"], &["theatrical"]] {
        if has(&v, g) != has(&r, g) {
            score -= 8;
        }
    }
    score.min(60)
}

/// The release name has a year and it's not this film's (a remake, or a film with the same name).
fn other_year(release: &str, title: &str, year: i64) -> bool {
    let years = |s: &str| -> Vec<i64> {
        tokens(s).iter().filter(|t| t.len() == 4).filter_map(|t| t.parse().ok()).filter(|y| (1900..=2100).contains(y)).collect()
    };
    let in_title = years(title);
    let ys: Vec<i64> = years(release).into_iter().filter(|y| !in_title.contains(y)).collect();
    year > 0 && !ys.is_empty() && ys.iter().all(|y| (y - year).abs() > 1)
}

/// OpenSubtitles "moviehash": file size + 64-bit sums of the first and last 64 KiB.
pub fn moviehash(path: &str) -> Option<String> {
    let mut f = std::fs::File::open(path).ok()?;
    let size = f.metadata().ok()?.len();
    if size < 131072 {
        return None;
    }
    let mut h = size;
    for off in [0, size - 65536] {
        f.seek(SeekFrom::Start(off)).ok()?;
        let mut buf = vec![0u8; 65536];
        f.read_exact(&mut buf).ok()?;
        for c in buf.chunks_exact(8) {
            h = h.wrapping_add(u64::from_le_bytes(c.try_into().unwrap()));
        }
    }
    Some(format!("{h:016x}"))
}

/// Subtitle files inside a zip.
fn zip_files(zip: &mut zip::ZipArchive<std::io::Cursor<&[u8]>>) -> Vec<(usize, ArchiveFile)> {
    (0..zip.len())
        .filter_map(|i| zip.by_index(i).ok().map(|f| (i, ArchiveFile { name: f.name().to_string(), size: f.size() })))
        .filter(|(_, f)| ["srt", "ass", "ssa", "vtt"].contains(&crate::library::ext_of(&f.name).as_str()))
        .filter(|(_, f)| f.size > 0 && f.size < 20 * 1024 * 1024 && !f.name.contains("__MACOSX") && !crate::library::stem_of(&f.name).starts_with('.'))
        .collect()
}

/// A download may be a zip (one subtitle, several languages, or a season pack), a gzipped subtitle or a plain one:
/// return the right subtitle's bytes, or why there is none. `pack`: the season a season pack is for.
pub fn extract_subtitle(content: &[u8], w: &Wanted, pack: Option<i64>, language: &str) -> Result<Vec<u8>> {
    if content.starts_with(&[0x1f, 0x8b]) {
        let mut out = vec![];
        flate2::read::GzDecoder::new(content).take(MAX_BYTES).read_to_end(&mut out).map_err(|_| anyhow!("the download is damaged"))?;
        return Ok(out);
    }
    if content.starts_with(b"Rar!") || content.starts_with(b"7z\xbc\xaf") {
        bail!("it's a RAR/7z archive, which Captionarr can't open");
    }
    if !content.starts_with(b"PK") {
        return Ok(content.to_vec());
    }
    let mut zip = zip::ZipArchive::new(std::io::Cursor::new(content)).map_err(|_| anyhow!("the download is a damaged zip"))?;
    let (idx, files): (Vec<usize>, Vec<ArchiveFile>) = zip_files(&mut zip).into_iter().unzip();
    if files.is_empty() {
        bail!("the zip has no subtitle file in it");
    }
    let i = names::choose(&files, w, pack, language, config::flag("skip_hearing_impaired")).map_err(|e| anyhow!("{e}"))?;
    let mut out = vec![];
    zip.by_index(idx[i])?.take(MAX_BYTES).read_to_end(&mut out).map_err(|_| anyhow!("the download is a damaged zip"))?;
    Ok(out)
}

/// Season packs already downloaded (newest last), so one download serves every episode of the season.
struct Pack {
    key: String,
    data: Arc<Vec<u8>>,
    at: Instant,
}
static PACKS: Mutex<Vec<Pack>> = Mutex::new(Vec::new());
const PACKS_BYTES: usize = 64 * 1024 * 1024;
const PACKS_KEEP: Duration = Duration::from_secs(24 * 3600);

fn cached_pack(key: &str) -> Option<Arc<Vec<u8>>> {
    let mut p = PACKS.lock();
    p.retain(|x| x.at.elapsed() < PACKS_KEEP);
    p.iter().find(|x| x.key == key).map(|x| x.data.clone())
}

/// Keep a download if it is an archive with several subtitles in it.
fn keep_pack(key: &str, data: &[u8]) {
    let several = data.starts_with(b"PK")
        && zip::ZipArchive::new(std::io::Cursor::new(data)).map(|mut z| zip_files(&mut z).len() > 1).unwrap_or(false);
    if !several || data.len() > PACKS_BYTES / 4 {
        return;
    }
    let mut p = PACKS.lock();
    p.retain(|x| x.key != key);
    p.push(Pack { key: key.to_string(), data: Arc::new(data.to_vec()), at: Instant::now() });
    while p.iter().map(|x| x.data.len()).sum::<usize>() > PACKS_BYTES {
        p.remove(0);
    }
}

pub fn to_utf8(data: &[u8]) -> String {
    if let Some(rest) = data.strip_prefix(b"\xef\xbb\xbf") {
        return String::from_utf8_lossy(rest).into_owned();
    }
    if data.starts_with(b"\xff\xfe") || data.starts_with(b"\xfe\xff") {
        let enc = if data[0] == 0xff { encoding_rs::UTF_16LE } else { encoding_rs::UTF_16BE };
        return enc.decode(&data[2..]).0.into_owned();
    }
    match std::str::from_utf8(data) {
        Ok(s) => s.to_string(),
        Err(_) => {
            // a bad byte or two in a UTF-8 file, or a file in the old Windows encoding? Real UTF-8 has far more letters
            // written as several bytes than broken ones.
            let lossy = String::from_utf8_lossy(data);
            let broken = lossy.matches('\u{fffd}').count();
            if lossy.chars().filter(|c| !c.is_ascii() && *c != '\u{fffd}').count() > broken * 3 {
                return lossy.replace('\u{fffd}', "");
            }
            // files from before UTF-8 are in the encoding their language used on Windows
            let old = match config::language().as_str() {
                "pl" | "cs" | "sk" | "hu" | "ro" | "hr" | "sl" => encoding_rs::WINDOWS_1250,
                "ru" | "uk" | "bg" | "sr" | "mk" | "be" => encoding_rs::WINDOWS_1251,
                "el" => encoding_rs::WINDOWS_1253,
                "tr" => encoding_rs::WINDOWS_1254,
                "he" => encoding_rs::WINDOWS_1255,
                "ar" | "fa" => encoding_rs::WINDOWS_1256,
                "vi" => encoding_rs::WINDOWS_1258,
                "th" => encoding_rs::WINDOWS_874,
                "zh" => encoding_rs::GB18030,
                "ja" => encoding_rs::SHIFT_JIS,
                "ko" => encoding_rs::EUC_KR,
                _ => encoding_rs::WINDOWS_1252,
            };
            old.decode(data).0.into_owned()
        }
    }
}

static TIME_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\d\d:\d\d:\d\d[,.]\d{2,3}\s*-->").unwrap());

pub fn looks_like_subtitle(text: &str) -> bool {
    TIME_RE.is_match(text) || text.contains("[Events]") || text.contains("Dialogue:")
}

/// The text of a download, checked: it has to be a subtitle, in the right language.
fn subtitle_text(raw: &[u8], w: &Wanted, pack: Option<i64>, language: &str) -> Result<String> {
    let text = to_utf8(&extract_subtitle(raw, w, pack, language)?);
    if !looks_like_subtitle(&text) {
        let t = text.trim_start().to_lowercase();
        if t.starts_with("<!doctype") || t.starts_with("<html") {
            bail!("the site sent a web page instead of a subtitle");
        }
        bail!("the download isn't a subtitle");
    }
    if language == "en" && !names::looks_english(&text) {
        bail!("it isn't in English, whatever the site says");
    }
    if language != "en" && names::surely_english(&text) {
        bail!("it's in English, whatever the site says");
    }
    Ok(text)
}

fn short_err(e: &anyhow::Error) -> String {
    e.to_string().chars().take(140).collect()
}

// ------------------------------------------------------------------------------------------------ sources
pub trait Provider: Sync {
    fn name(&self) -> &'static str;
    fn enabled(&self) -> bool;
    fn search(&self, q: &Query, language: &str, video: &str) -> Result<Vec<Candidate>>;
    fn download(&self, c: &Candidate, q: &Query) -> Result<Vec<u8>>;
}

// OpenSubtitles.com
struct OpenSubtitles;
static OS_TOKEN: Mutex<Option<(String, Instant)>> = Mutex::new(None);
/// After a refused sign-in: don't keep hammering it with the same wrong password.
static OS_LOGIN_REFUSED: Mutex<Option<(Vec<u8>, Instant)>> = Mutex::new(None);
const OS_BASE: &str = "https://api.opensubtitles.com/api/v1";

/// How the sites list each show (seasons, episodes, titles), asked once a day.
type ShowList = Arc<Vec<Listed>>;
static OS_SHOWS: LazyLock<Mutex<HashMap<String, (Instant, ShowList)>>> = LazyLock::new(Default::default);

impl OpenSubtitles {
    fn get(&self, path: &str, mut p: Vec<(&str, String)>) -> Result<Value> {
        p.sort_by_key(|x| x.0); // the API redirects unless parameters are sorted
        json_of(check(send(HTTP
            .get(url(&format!("{OS_BASE}/{path}")))
            .query(&p)
            .header("Api-Key", config::get("opensubtitles_api_key"))
            .header("Accept", "application/json"))?)?)
    }

    /// Seasons, episodes and titles of a show, as OpenSubtitles lists them. Empty when it can't tell.
    fn show_list(&self, q: &Query) -> ShowList {
        let Some(id) = imdb_num(&q.series_imdb) else { return Default::default() };
        if !self.enabled() {
            return Default::default();
        }
        let key = id.to_string();
        if let Some((at, l)) = OS_SHOWS.lock().get(&key) {
            if at.elapsed() < if l.is_empty() { HOUR } else { 24 * HOUR } {
                return l.clone();
            }
        }
        if resting(self.name()).is_some() {
            return Default::default();
        }
        let list = Arc::new(match self.get("features", vec![("imdb_id", key.clone())]) {
            Ok(v) => {
                let l = listed(&v);
                tracing::info!("OpenSubtitles lists {} as {} episode(s) in seasons {:?}", q.series_title, l.len(),
                    l.iter().map(|x| x.season).collect::<std::collections::BTreeSet<_>>());
                l
            }
            Err(e) => {
                rest_if_unavailable(self.name(), &e);
                return Default::default(); // asked again next time
            }
        });
        OS_SHOWS.lock().insert(key, (Instant::now(), list.clone()));
        list
    }

    fn candidates(&self, v: &Value, keep: &dyn Fn(&Value) -> bool) -> Vec<Candidate> {
        let mut out = vec![];
        for d in v["data"].as_array().into_iter().flatten() {
            let a = &d["attributes"];
            if a["ai_translated"] == true || a["machine_translated"] == true || a["foreign_parts_only"] == true || !keep(a) {
                continue;
            }
            // two files = CD1 + CD2 of a split film: neither fits the whole film
            let files = a["files"].as_array().cloned().unwrap_or_default();
            if files.len() != 1 {
                continue;
            }
            let Some(fid) = files[0]["file_id"].as_i64() else { continue };
            let score = 15 + if a["moviehash_match"] == true { 60 } else { 0 } + if a["from_trusted"] == true { 3 } else { 0 }
                + (a["download_count"].as_i64().unwrap_or(0) / 2000).min(10);
            out.push(Candidate {
                provider: self.name(), reference: fid.to_string(), release: a["release"].as_str().unwrap_or("").into(),
                file: files[0]["file_name"].as_str().unwrap_or("").into(), hi: a["hearing_impaired"] == true, score, ..Default::default()
            });
        }
        out
    }

    /// Every subtitle of a show (its first pages), asked once in six hours.
    fn whole_show(&self, q: &Query, language: &str) -> Arc<Vec<Value>> {
        static SHOWS: LazyLock<Mutex<HashMap<String, (Instant, Arc<Vec<Value>>)>>> = LazyLock::new(Default::default);
        let Some(id) = imdb_num(&q.series_imdb) else { return Default::default() };
        let key = format!("{id}/{language}");
        if let Some((at, l)) = SHOWS.lock().get(&key) {
            if at.elapsed() < 6 * HOUR {
                return l.clone();
            }
        }
        let mut all = vec![];
        for page in 1..=8 {
            match self.get("subtitles", vec![("parent_imdb_id", id.to_string()), ("languages", config::site_language("OpenSubtitles", language)),
                                              ("type", "episode".into()), ("page", page.to_string())]) {
                Ok(v) => {
                    let Some(d) = v["data"].as_array().filter(|d| !d.is_empty()) else { break };
                    all.extend(d.iter().cloned());
                    if v["total_pages"].as_i64().map(|n| page >= n).unwrap_or(false) {
                        break;
                    }
                }
                Err(e) => {
                    rest_if_unavailable(self.name(), &e);
                    return Arc::new(all); // not the whole list: ask again next time
                }
            }
        }
        let all = Arc::new(all);
        SHOWS.lock().insert(key, (Instant::now(), all.clone()));
        all
    }

    /// Second try for an episode the season/episode search couldn't find: the episode's own IMDb id, then the show
    /// plus the episode's title (keeping only results whose episode title is ours).
    fn episode_fallback(&self, q: &Query, language: &str, say: &dyn Fn(String)) -> Vec<Candidate> {
        if !self.enabled() || q.kind != "episode" || resting(self.name()).is_some() {
            return vec![];
        }
        let title_ok = |a: &Value| names::titles_match(&q.title, a["feature_details"]["title"].as_str().unwrap_or(""));
        // everything the site has for the show, whatever season it is filed under: ours goes by its title
        if names::real_title(&q.title) {
            let out = self.candidates(&json!({"data": self.whole_show(q, language).as_ref()}), &title_ok);
            if !out.is_empty() {
                say(format!("OpenSubtitles by the episode's title in the show's list: {} result(s)", out.len()));
                return out;
            }
        }
        let mut tries: Vec<(String, Vec<(&str, String)>, bool)> = vec![];
        if let Some(id) = imdb_num(&q.imdb) {
            tries.push(("the episode's IMDb id".into(), vec![("imdb_id", id.to_string())], false));
        }
        if !q.series_title.is_empty() && names::real_title(&q.title) {
            let mut p: Vec<(&str, String)> = imdb_num(&q.series_imdb).map(|id| vec![("parent_imdb_id", id.to_string())]).unwrap_or_default();
            p.push(("query", format!("{} {}", q.series_title, q.title)));
            tries.push((format!("\"{} {}\"", q.series_title, q.title), p.clone(), true));
            p.pop();
            p.push(("query", format!("{} {}", q.series_title, q.episode)));
            tries.push((format!("\"{} {}\"", q.series_title, q.episode), p, true));
        }
        for (what, mut p, check_title) in tries {
            p.push(("languages", config::site_language("OpenSubtitles", language)));
            p.push(("type", "episode".into()));
            match self.get("subtitles", p) {
                Ok(v) => {
                    let out = self.candidates(&v, &|a| !check_title || title_ok(a));
                    say(format!("OpenSubtitles by {what}: {} result(s)", out.len()));
                    if !out.is_empty() {
                        return out;
                    }
                }
                Err(e) => {
                    say(format!("OpenSubtitles by {what}: search failed ({})", short_err(&e)));
                    if rest_if_unavailable(self.name(), &e) {
                        break;
                    }
                }
            }
        }
        vec![]
    }

    fn login(&self) -> Result<()> {
        if let Some((_, at)) = &*OS_TOKEN.lock() {
            if at.elapsed() < Duration::from_secs(6 * 3600) {
                return Ok(());
            }
        }
        let (user, pw) = (config::get("opensubtitles_username"), config::get("opensubtitles_password"));
        if user.is_empty() || pw.is_empty() {
            return Ok(());
        }
        let who = crate::web::sha1_bytes(format!("{user}\n{pw}").as_bytes());
        if OS_LOGIN_REFUSED.lock().as_ref().map(|(w, at)| *w == who && at.elapsed() < HOUR).unwrap_or(false) {
            bail!("sign-in refused — check the OpenSubtitles username and password in Settings");
        }
        let r = send(HTTP
            .post(url(&format!("{OS_BASE}/login")))
            .header("Api-Key", config::get("opensubtitles_api_key"))
            .header("Accept", "application/json")
            .json(&json!({"username": user, "password": pw})))?;
        if matches!(r.status().as_u16(), 400 | 401 | 403) {
            *OS_LOGIN_REFUSED.lock() = Some((who, Instant::now()));
            bail!("sign-in refused — check the OpenSubtitles username and password in Settings");
        }
        let v = json_of(check(r)?)?;
        *OS_TOKEN.lock() = v["token"].as_str().map(|t| (t.to_string(), Instant::now()));
        Ok(())
    }

    fn post_download(&self, file_id: &str) -> Result<reqwest::blocking::Response> {
        let mut req = HTTP
            .post(url(&format!("{OS_BASE}/download")))
            .header("Api-Key", config::get("opensubtitles_api_key"))
            .header("Accept", "application/json")
            .json(&json!({"file_id": file_id.parse::<i64>().unwrap_or(0)}));
        if let Some((t, _)) = &*OS_TOKEN.lock() {
            req = req.header("Authorization", format!("Bearer {t}"));
        }
        send(req)
    }
}

/// Seasons and episodes in a "features" answer.
fn listed(v: &Value) -> Vec<Listed> {
    let mut out = vec![];
    for f in v["data"].as_array().into_iter().flatten() {
        for s in f["attributes"]["seasons"].as_array().into_iter().flatten() {
            let Some(season) = s["season_number"].as_i64() else { continue };
            for e in s["episodes"].as_array().into_iter().flatten() {
                if let Some(episode) = e["episode_number"].as_i64() {
                    out.push(Listed { season, episode, title: e["title"].as_str().unwrap_or("").to_string() });
                }
            }
        }
        if !out.is_empty() {
            break;
        }
    }
    out
}

/// How long until OpenSubtitles' daily limit starts again (its own answer when it gives one, else an hour).
fn quota_wait(reset: Option<&str>, now: i64) -> Duration {
    reset
        .and_then(|r| chrono::DateTime::parse_from_rfc3339(r).ok())
        .map(|t| t.timestamp() - now)
        .filter(|s| *s > 0)
        .map(|s| Duration::from_secs(s.clamp(60, 24 * 3600) as u64))
        .unwrap_or(HOUR)
}

impl Provider for OpenSubtitles {
    fn name(&self) -> &'static str {
        "OpenSubtitles"
    }
    fn enabled(&self) -> bool {
        config::flag("use_opensubtitles") && !config::get("opensubtitles_api_key").is_empty()
    }
    fn search(&self, q: &Query, language: &str, video: &str) -> Result<Vec<Candidate>> {
        let mut p: Vec<(&str, String)> = vec![("languages", config::site_language("OpenSubtitles", language))];
        if q.kind == "episode" {
            let Some(id) = imdb_num(&q.series_imdb) else { return Ok(vec![]) };
            p.push(("parent_imdb_id", id.to_string()));
            p.push(("season_number", q.season.to_string()));
            p.push(("episode_number", q.episode.to_string()));
        } else {
            let Some(id) = imdb_num(&q.imdb) else { return Ok(vec![]) };
            p.push(("imdb_id", id.to_string()));
        }
        if let Some(h) = moviehash(video) {
            p.push(("moviehash", h));
        }
        let v = self.get("subtitles", p)?;
        Ok(self.candidates(&v, &|a| {
            let f = &a["feature_details"];
            let same = |k: &str, n: i64| f[k].as_i64().map(|x| x == n).unwrap_or(true);
            q.kind != "episode" || (same("season_number", q.season) && same("episode_number", q.episode))
        }))
    }
    fn download(&self, c: &Candidate, _q: &Query) -> Result<Vec<u8>> {
        self.login()?;
        let mut r = self.post_download(&c.reference)?;
        if r.status().as_u16() == 401 && OS_TOKEN.lock().is_some() {
            *OS_TOKEN.lock() = None; // sign-in expired: sign in again once
            self.login()?;
            r = self.post_download(&c.reference)?;
        }
        let status = r.status().as_u16();
        if status != 406 {
            r = check(r)?;
        }
        let js: Value = r.json().unwrap_or(json!({}));
        let remaining = js["remaining"].as_i64();
        let reset = js["reset_time_utc"].as_str().or(js["reset_time"].as_str()).map(String::from);
        if status == 406 || remaining.map(|r| r < 0).unwrap_or(false) {
            STATS.quota(self.name(), Some(0), reset, true);
            return Err(unavailable("daily download limit reached", quota_wait(js["reset_time_utc"].as_str(), chrono::Utc::now().timestamp())));
        }
        if remaining.is_some() {
            STATS.quota(self.name(), remaining, reset, false);
        }
        let link = js["link"].as_str().ok_or_else(|| anyhow!("the site gave no download link"))?;
        Ok(get_bytes(link, &[])?.0)
    }
}

// SubDL
struct SubDL;
impl Provider for SubDL {
    fn name(&self) -> &'static str {
        "SubDL"
    }
    fn enabled(&self) -> bool {
        config::flag("use_subdl") && !config::get("subdl_api_key").is_empty()
    }
    fn search(&self, q: &Query, language: &str, _video: &str) -> Result<Vec<Candidate>> {
        let mut p: Vec<(&str, String)> = vec![
            ("api_key", config::get("subdl_api_key")), ("languages", config::site_language("SubDL", language)),
            ("subs_per_page", "30".into()), ("client", "custom_integration".into()),
        ];
        if q.kind == "episode" {
            if q.series_imdb.is_empty() {
                return Ok(vec![]);
            }
            p.extend([("imdb_id", q.series_imdb.clone()), ("type", "tv".into()), ("season_number", q.season.to_string()),
                      ("episode_number", q.episode.to_string())]);
        } else {
            if q.imdb.is_empty() {
                return Ok(vec![]);
            }
            p.extend([("imdb_id", q.imdb.clone()), ("type", "movie".into())]);
        }
        let v = get_json("https://api.subdl.com/api/v1/subtitles", &p)?;
        if v["status"] != true {
            return Ok(vec![]);
        }
        let mut out = vec![];
        for s in v["subtitles"].as_array().into_iter().flatten() {
            let num = |k: &str| s[k].as_i64().or_else(|| s[k].as_str().and_then(|x| x.parse().ok())).filter(|n| *n > 0);
            let full = s["full_season"] == true;
            if q.kind == "episode" {
                // another season or episode, or a range of episodes without ours
                let range = num("episode_from").zip(num("episode_end")).filter(|(a, b)| b > a);
                let ep_ok = match (range, num("episode")) {
                    (Some((a, b)), _) => a <= q.episode && q.episode <= b,
                    (None, Some(e)) => full || e == q.episode,
                    _ => true,
                };
                if !ep_ok || num("season").map(|n| n != q.season).unwrap_or(false) {
                    continue;
                }
            }
            let Some(url) = s["url"].as_str() else { continue };
            out.push(Candidate {
                provider: self.name(), reference: url.into(),
                release: s["release_name"].as_str().or(s["name"].as_str()).unwrap_or("").into(),
                hi: s["hi"] == true, score: if full { 5 } else { 10 },
                pack: (q.kind == "episode" && full).then_some(q.season), ..Default::default()
            });
        }
        Ok(out)
    }
    fn download(&self, c: &Candidate, _q: &Query) -> Result<Vec<u8>> {
        Ok(get_bytes(&format!("https://dl.subdl.com{}", c.reference), &[])?.0)
    }
}

/// The same title apart from case, punctuation and a "(2010)" / "(US)" at the end.
fn same_title(a: &str, b: &str) -> bool {
    let norm = |s: &str| {
        let s = s.trim();
        let s = if s.ends_with(')') { s.rfind(" (").map(|i| &s[..i]).unwrap_or(s) } else { s };
        s.to_lowercase().replace('&', "and").chars().filter(|c| c.is_alphanumeric()).collect::<String>()
    };
    norm(a) == norm(b)
}

// Podnapisi
struct Podnapisi;
impl Provider for Podnapisi {
    fn name(&self) -> &'static str {
        "Podnapisi"
    }
    fn enabled(&self) -> bool {
        config::flag("use_podnapisi")
    }
    fn search(&self, q: &Query, language: &str, _video: &str) -> Result<Vec<Candidate>> {
        let title = if q.kind == "episode" { &q.series_title } else { &q.title };
        let mut p: Vec<(&str, String)> = vec![("keywords", title.clone()), ("language", language.into())];
        if q.kind == "episode" {
            p.extend([("seasons", q.season.to_string()), ("episodes", q.episode.to_string()),
                      ("movie_type", "tv-series".into()), ("movie_type", "mini-series".into())]);
        } else {
            p.push(("movie_type", "movie".into()));
            if q.year > 0 {
                p.push(("year", q.year.to_string()));
            }
        }
        let v = get_json("https://www.podnapisi.net/subtitles/search/advanced", &p)?;
        let mut out = vec![];
        for d in v["data"].as_array().into_iter().flatten().take(30) {
            let m = &d["movie"];
            if q.kind == "movie" && !(m["type"].is_null() || m["type"] == "movie") {
                continue;
            }
            // it searches by words, so "Alien" also brings "Aliens": only keep the same title
            let mut titles: Vec<&str> = vec![];
            titles.extend(m["title"].as_str());
            titles.extend(m["aliases"].as_array().into_iter().flatten().filter_map(|x| x.as_str()));
            if !titles.is_empty() && !titles.iter().any(|t| same_title(t, title)) {
                continue;
            }
            if q.kind == "episode" {
                let e = &m["episode_info"];
                let same = |k: &str, n: i64| e[k].as_i64().map(|x| x == n).unwrap_or(true);
                if !same("season", q.season) || !same("episode", q.episode) {
                    continue;
                }
            }
            if q.kind == "movie" && q.year > 0 {
                if let Some(y) = m["year"].as_i64() {
                    if (y - q.year).abs() > 1 {
                        continue;
                    }
                }
            }
            let mut rel: Vec<String> = vec![];
            for k in ["releases", "custom_releases"] {
                rel.extend(d[k].as_array().into_iter().flatten().filter_map(|x| x.as_str().map(String::from)));
            }
            let Some(id) = d["id"].as_str() else { continue };
            let hi = d["flags"].as_array().map(|f| f.iter().any(|x| x == "hearing_impaired")).unwrap_or(false);
            out.push(Candidate { provider: self.name(), reference: id.into(), release: rel.first().cloned().unwrap_or_default(), hi, score: 5, ..Default::default() });
        }
        Ok(out)
    }
    fn download(&self, c: &Candidate, _q: &Query) -> Result<Vec<u8>> {
        Ok(get_bytes(&format!("https://www.podnapisi.net/subtitles/{}/download?container=zip", c.reference), &[])?.0)
    }
}

// Gestdown (Addic7ed mirror), TV only
struct Gestdown;
static GD_SHOWS: Mutex<Option<HashMap<String, Option<String>>>> = Mutex::new(None);
const GD_BASE: &str = "https://api.gestdown.info";
impl Gestdown {
    fn show_id(&self, q: &Query) -> Result<Option<String>> {
        let key = if q.series_tvdb.is_empty() { q.series_title.clone() } else { q.series_tvdb.clone() };
        if let Some(hit) = GD_SHOWS.lock().get_or_insert_with(HashMap::new).get(&key) {
            return Ok(hit.clone());
        }
        let u = if q.series_tvdb.is_empty() {
            format!("{GD_BASE}/shows/search/{}", urlencoding::encode(&q.series_title))
        } else {
            format!("{GD_BASE}/shows/external/tvdb/{}", q.series_tvdb)
        };
        let squash = |s: &str| s.to_lowercase().chars().filter(|c| c.is_ascii_alphanumeric()).collect::<String>();
        let want = squash(&q.series_title);
        let shows = match get_json_or_none(&u)? {
            Some(v) => v["shows"].as_array().cloned().unwrap_or_default(),
            None => vec![],
        };
        let exact = shows.iter().find(|x| squash(x["name"].as_str().unwrap_or("")) == want);
        let pick = exact.or(if q.series_tvdb.is_empty() { None } else { shows.first() });
        let sid = pick.map(|p| match &p["id"] { Value::String(s) => s.clone(), other => other.to_string() });
        GD_SHOWS.lock().get_or_insert_with(HashMap::new).insert(key, sid.clone());
        Ok(sid)
    }
}

/// None when the site answers "not found".
fn get_json_or_none(u: &str) -> Result<Option<Value>> {
    let r = send(HTTP.get(url(u)).header("Accept", "application/json"))?;
    if r.status().as_u16() == 404 {
        return Ok(None);
    }
    json_of(check(r)?).map(Some)
}

impl Provider for Gestdown {
    fn name(&self) -> &'static str {
        "Gestdown"
    }
    fn enabled(&self) -> bool {
        config::flag("use_gestdown")
    }
    fn search(&self, q: &Query, language: &str, _video: &str) -> Result<Vec<Candidate>> {
        if q.kind != "episode" {
            return Ok(vec![]);
        }
        let Some(sid) = self.show_id(q)? else { return Ok(vec![]) };
        let l = if lang3(language) == "und" { language.to_string() } else { lang3(language).to_string() };
        let Some(v) = get_json_or_none(&format!("{GD_BASE}/subtitles/get/{sid}/{}/{}/{l}", q.season, q.episode))? else { return Ok(vec![]) };
        Ok(v["matchingSubtitles"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|s| s["downloadUri"].is_string() && s["completed"] != false)
            .map(|s| Candidate {
                provider: self.name(), reference: s["downloadUri"].as_str().unwrap().into(),
                release: s["version"].as_str().unwrap_or("").into(), hi: s["hearingImpaired"] == true, score: 8, ..Default::default()
            })
            .collect())
    }
    fn download(&self, c: &Candidate, _q: &Query) -> Result<Vec<u8>> {
        let (b, ct) = get_bytes(&format!("{GD_BASE}{}", c.reference), &[])?;
        if ct.starts_with("text/html") {
            return Err(unavailable("download limit reached", HOUR));
        }
        Ok(b)
    }
}

// Wyzie Subs (free key from sub.wyzie.io/redeem)
struct Wyzie;
impl Provider for Wyzie {
    fn name(&self) -> &'static str {
        "Wyzie"
    }
    fn enabled(&self) -> bool {
        config::flag("use_wyzie") && !config::get("wyzie_api_key").is_empty()
    }
    fn search(&self, q: &Query, language: &str, _video: &str) -> Result<Vec<Candidate>> {
        let imdb = if q.kind == "episode" { &q.series_imdb } else { &q.imdb };
        if imdb.is_empty() {
            return Ok(vec![]);
        }
        let mut p: Vec<(&str, String)> = vec![
            ("id", imdb.clone()), ("language", language.into()), ("format", "srt,ass".into()),
            ("source", "charlie,xray".into()), ("key", config::get("wyzie_api_key")),
        ];
        if q.kind == "episode" {
            p.extend([("season", q.season.to_string()), ("episode", q.episode.to_string())]);
        }
        let r = send(HTTP.get(url("https://sub.wyzie.io/search")).query(&p).header("Accept", "application/json"))?;
        if matches!(r.status().as_u16(), 400 | 404 | 503) {
            return Ok(vec![]); // its way of saying "nothing found"
        }
        let v = json_of(check(r)?)?;
        let rows = if v.is_array() { v } else if v["data"].is_array() { v["data"].clone() } else { v["results"].clone() };
        let mut out = vec![];
        for d in rows.as_array().into_iter().flatten() {
            if d["ai"] == true || !d["url"].is_string() {
                continue;
            }
            let l = d["language"].as_str().unwrap_or("").to_lowercase();
            if !l.is_empty() && l.split('-').next() != Some(language) {
                continue;
            }
            let rel = ["release", "releaseName", "fileName", "media"].iter().find_map(|k| match &d[*k] {
                Value::String(s) if !s.is_empty() => Some(s.clone()),
                Value::Array(a) => a.first().and_then(|x| x.as_str()).map(String::from),
                _ => None,
            });
            out.push(Candidate {
                provider: self.name(), reference: d["url"].as_str().unwrap().into(), release: rel.unwrap_or_default(),
                file: d["fileName"].as_str().unwrap_or("").into(),
                hi: d["isHearingImpaired"] == true || d["hi"] == true, score: 7, ..Default::default()
            });
        }
        Ok(out)
    }
    fn download(&self, c: &Candidate, _q: &Query) -> Result<Vec<u8>> {
        let mut u = c.reference.clone();
        // the key only ever goes to Wyzie itself
        let own = u.split("://").nth(1).and_then(|r| r.split(['/', '?']).next()).map(|h| h == "wyzie.io" || h.ends_with(".wyzie.io")).unwrap_or(false);
        if own && !u.contains("key=") && !u.contains("tok=") {
            u += &format!("{}key={}", if u.contains('?') { "&" } else { "?" }, config::get("wyzie_api_key"));
        }
        Ok(get_bytes(&u, &[])?.0)
    }
}

// YIFY Subtitles (movies only)
struct Yify;
const YIFY: &str = "https://yifysubtitles.ch";
static Y_ROW: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?is)<tr[^>]*>(.*?)</tr>").unwrap());
static Y_LANG: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"class="sub-lang"[^>]*>\s*([^<]+)"#).unwrap());
static Y_LINK: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"href="(/subtitles/[^"]+)""#).unwrap());
static Y_RATING: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"class="label[^"]*"[^>]*>\s*(-?\d+)"#).unwrap());
static Y_TAG: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"<[^>]+>").unwrap());
static Y_HI: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"(?i)hi-subtitle|title="hearing impaired""#).unwrap());
impl Provider for Yify {
    fn name(&self) -> &'static str {
        "YIFY"
    }
    fn enabled(&self) -> bool {
        config::flag("use_yify")
    }
    fn search(&self, q: &Query, language: &str, _video: &str) -> Result<Vec<Candidate>> {
        if q.kind != "movie" || q.imdb.is_empty() {
            return Ok(vec![]);
        }
        let ua = format!("Mozilla/5.0 {UA}");
        let r = send(HTTP.get(url(&format!("{YIFY}/movie-imdb/{}", q.imdb))).header("User-Agent", ua))?;
        if r.status().as_u16() == 404 {
            return Ok(vec![]);
        }
        let b = check(r)?.bytes().map_err(network_error)?;
        let names = [("en", "english"), ("es", "spanish"), ("fr", "french"), ("de", "german"), ("it", "italian"),
                     ("pt", "portuguese"), ("nl", "dutch"), ("sv", "swedish"), ("no", "norwegian"), ("da", "danish"),
                     ("fi", "finnish"), ("pl", "polish"), ("ru", "russian"), ("ja", "japanese"), ("ko", "korean"),
                     ("zh", "chinese"), ("ar", "arabic"), ("tr", "turkish")];
        let site = config::site_language("YIFY", language);
        let want = names.iter().find(|n| n.0 == site).map(|n| n.1).unwrap_or(&site);
        let html = String::from_utf8_lossy(&b);
        let mut out = vec![];
        for row in Y_ROW.captures_iter(&html) {
            let row = &row[1];
            let (Some(l), Some(link)) = (Y_LANG.captures(row), Y_LINK.captures(row)) else { continue };
            if l[1].trim().to_lowercase() != want {
                continue;
            }
            let rating = Y_RATING.captures(row).and_then(|c| c[1].parse::<i64>().ok()).unwrap_or(0);
            let text = Y_TAG.replace_all(row, " ").replace("subtitle", " ");
            let release: String = text.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(200).collect();
            out.push(Candidate { provider: self.name(), reference: link[1].into(), release, hi: Y_HI.is_match(row),
                                 score: 4 + rating.clamp(0, 6), ..Default::default() });
        }
        Ok(out)
    }
    fn download(&self, c: &Candidate, _q: &Query) -> Result<Vec<u8>> {
        let u = format!("{YIFY}{}.zip", c.reference.replacen("/subtitles/", "/subtitle/", 1));
        Ok(get_bytes(&u, &[("User-Agent", format!("Mozilla/5.0 {UA}")), ("Referer", format!("{YIFY}{}", c.reference))])?.0)
    }
}

/// Sources that won't serve us for a while ("too many requests", daily limit used up): until when, and why. They are
/// left alone until then instead of being asked on every video.
static RESTING: LazyLock<Mutex<HashMap<&'static str, (Instant, String)>>> = LazyLock::new(Default::default);

fn resting(name: &str) -> Option<String> {
    RESTING.lock().get(name).filter(|r| Instant::now() < r.0).map(|r| r.1.clone())
}

/// When a source that is over its limit (not one that is just down) can be asked again, as unix time.
fn back_at(name: &str) -> Option<i64> {
    let g = RESTING.lock();
    let (until, why) = g.get(name)?;
    let left = until.checked_duration_since(Instant::now())?;
    (why.contains("limit") || why.contains("too many")).then(|| chrono::Utc::now().timestamp() + left.as_secs() as i64)
}

/// Leave a source alone for as long as it asked, if this error says so.
fn rest_if_unavailable(name: &'static str, e: &anyhow::Error) -> bool {
    let Some(u) = e.downcast_ref::<Unavailable>() else { return false };
    rest(name, u.wait, &u.why);
    true
}

fn rest(name: &'static str, wait: Duration, why: &str) {
    let (now, until) = (chrono::Local::now(), chrono::Local::now() + chrono::Duration::from_std(wait).unwrap_or_default());
    let day = if now.date_naive() == until.date_naive() { "" } else { "tomorrow at " };
    RESTING.lock().insert(name, (Instant::now() + wait, format!("{why}, asking again after {day}{}", until.format("%H:%M"))));
}

/// Sites that didn't answer at all, how often in a row. After two times, while other sites do answer, one is left
/// alone for half an hour, then longer: waiting for it on every video only costs time.
static SILENT: LazyLock<Mutex<HashMap<&'static str, u32>>> = LazyLock::new(Default::default);

fn note_answers(answered: &[&'static str], silent: &[&'static str]) {
    let mut s = SILENT.lock();
    answered.iter().for_each(|n| { s.remove(n); });
    if answered.is_empty() {
        return; // nobody answers: it's this computer's connection
    }
    for n in silent {
        let times = s.entry(n).or_default();
        *times += 1;
        if *times >= 2 {
            rest(n, Duration::from_secs(1800 << (*times - 2).min(3)), "the site doesn't answer");
        }
    }
}

pub static PROVIDERS: &[&dyn Provider] = &[&OpenSubtitles, &SubDL, &Wyzie, &Podnapisi, &Gestdown, &Yify];

pub fn enabled_names() -> Vec<&'static str> {
    PROVIDERS.iter().filter(|p| p.enabled()).map(|p| p.name()).collect()
}

/// One downloaded subtitle.
pub struct Found {
    pub text: String,
    pub provider: &'static str,
    /// identifies this exact subtitle, to leave it out next time if it turned out wrong
    pub key: String,
}

/// How a search ended.
#[derive(Default)]
pub struct Outcome {
    /// subtitles handed to `use_sub`
    pub used: usize,
    /// sources that couldn't be asked, and why
    pub unavailable: Vec<String>,
    /// results left out because they were already found wrong for this video
    pub skipped: usize,
    /// when the first source that is over its limit can be asked again (unix time)
    pub back: Option<i64>,
}

impl Outcome {
    /// Which sources couldn't be asked. Every way out of the search says so, also when all tries were used up.
    fn with_resting(mut self) -> Outcome {
        let names = enabled_names();
        self.unavailable = names.iter().filter_map(|n| resting(n).map(|w| format!("{n}: {w}"))).collect();
        self.back = names.iter().filter_map(|n| back_at(n)).min();
        self
    }
}

/// Downloads per video at most (failed ones included), so one video can't use up a day's allowance.
const MAX_DOWNLOADS: usize = 6;

/// Ask every source for this season/episode (or film).
fn search_all(q: &Query, w: &Wanted, language: &str, video: &str, say: &dyn Fn(String)) -> Vec<Candidate> {
    let mut cands = vec![];
    let (mut answered, mut silent) = (vec![], vec![]);
    for p in PROVIDERS.iter().filter(|p| p.enabled()) {
        if let Some(why) = resting(p.name()) {
            say(format!("{}: skipped ({why})", p.name()));
            continue;
        }
        let before = ANSWERS.load(std::sync::atomic::Ordering::Relaxed);
        let found = p.search(q, language, video);
        if ANSWERS.load(std::sync::atomic::Ordering::Relaxed) > before {
            answered.push(p.name()); // (some have nothing to ask for this kind of video)
        }
        match found {
            Ok(found) => {
                say(format!("{}: {} result(s)", p.name(), found.len()));
                cands.extend(found.into_iter().map(|c| Candidate { wanted: w.clone(), ..c }));
            }
            Err(e) => {
                let t = e.to_string();
                if !rest_if_unavailable(p.name(), &e) && (t.contains("can't connect") || t.contains("took too long")) {
                    silent.push(p.name());
                }
                say(format!("{}: search failed ({})", p.name(), short_err(&e)))
            }
        }
    }
    note_answers(&answered, &silent);
    cands
}

/// Letters and digits only, for finding an episode's name inside a file name.
fn plain(t: &str) -> String {
    t.chars().filter(|c| c.is_alphanumeric()).flat_map(|c| c.to_lowercase()).collect()
}

/// Search the enabled sources, then download candidates best-first. `use_sub` gets each good download and returns
/// false to stop. At most `limit` are handed over; those in `skip` (keys found wrong earlier) are left out.
///
/// An episode the sites number differently (one long season in the library, real seasons on the sites; or another
/// order) is looked for under the sites' number: see names::place.
pub fn for_each_subtitle(q: &Query, language: &str, video: &str, say: &dyn Fn(String), limit: usize, skip: &HashSet<String>,
                         mut use_sub: impl FnMut(Found) -> bool) -> Outcome {
    let video_file = std::path::Path::new(video).file_name().map(|f| f.to_string_lossy().to_string()).unwrap_or_default();
    let mut out = Outcome::default();
    // test builds only: serve subtitles from a local folder instead of the internet
    #[cfg(debug_assertions)]
    if let Ok(dir) = std::env::var("CAPTIONARR_TEST_SUBS") {
        // (a folder "E02" in it holds what there is for episode 2)
        let dir = Some(format!("{dir}/E{:02}", q.episode)).filter(|d| std::path::Path::new(d).is_dir()).unwrap_or(dir);
        let mut files: Vec<_> = std::fs::read_dir(&dir).map(|r| r.filter_map(|e| e.ok()).map(|e| e.path()).collect()).unwrap_or_default();
        files.sort();
        say(format!("Test source: {} result(s)", files.len()));
        for f in files.iter().filter(|f| !skip.contains(&*f.to_string_lossy())).take(limit) {
            out.used += 1;
            if !use_sub(Found { text: std::fs::read_to_string(f).unwrap_or_default(), provider: "Test", key: f.to_string_lossy().to_string() }) {
                break;
            }
        }
        return out;
    }
    let skip_hi = config::flag("skip_hearing_impaired");
    let episode = q.kind == "episode" && q.episode > 0;

    // where to look: the library's own number, and the sites' number for it when that differs
    let own = (q.season, q.episode);
    let mut rounds: Vec<(Query, Wanted)> = vec![];
    // the episode's own name in a file's name says more than any number, and so does another episode's
    let (show_name, mut other_names) = (plain(&q.series_title), vec![]);
    // ("Episode 1" is no name, and one that is part of the show's name says nothing)
    let our_name = Some(plain(&q.title)).filter(|t| names::real_title(&q.title) && !show_name.contains(t.as_str())).unwrap_or_default();
    // under a number that may be wrong, not every try is used up before the library's own number had its turn
    let mut first_round = limit;
    if episode {
        let list = OpenSubtitles.show_list(q);
        let pl = names::place(q.season, q.episode, &q.title, &list);
        other_names = list.iter()
            .filter(|l| (l.season, l.episode) != own && Some((l.season, l.episode)) != pl.alt && names::real_title(&l.title) && !names::titles_match(&q.title, &l.title))
            .map(|l| plain(&l.title))
            .filter(|t| t.chars().count() >= 8 && !show_name.contains(t.as_str()) && !our_name.contains(t.as_str()) && (our_name.is_empty() || !t.contains(&our_name)))
            .collect();
        let long = q.season == 1 && q.episode > 13;
        let mine = Wanted { places: vec![own], abs: pl.abs, long };
        match pl.alt {
            Some(alt) => {
                say(format!("The subtitle sites list this episode as S{:02}E{:02} (going by its {})", alt.0, alt.1, if pl.by_title { "title" } else { "number in the whole show" }));
                let theirs = Wanted {
                    places: if pl.same { vec![alt, own] } else { vec![alt] },
                    abs: if long { Some(q.episode) } else { names::place(alt.0, alt.1, "", &list).abs },
                    long,
                };
                if !pl.same {
                    first_round = limit.saturating_sub(1).max(1);
                }
                rounds.push((Query { season: alt.0, episode: alt.1, ..q.clone() }, theirs.clone()));
                rounds.push((q.clone(), if pl.same { theirs } else { mine }));
            }
            None => rounds.push((q.clone(), mine)),
        }
    } else {
        rounds.push((q.clone(), Wanted::default()));
    }

    let mut tried: HashSet<String> = HashSet::new();
    let mut texts: HashSet<Vec<u8>> = HashSet::new();
    let mut downloads = 0;
    let mut round = 0;
    loop {
        let mut cands = match rounds.get(round) {
            Some((q, w)) => {
                if round > 0 {
                    say(format!("Looking under S{:02}E{:02} too", q.season, q.episode));
                }
                search_all(q, w, language, video, say)
            }
            None if round == rounds.len() && episode && out.used == 0 => {
                say("Nothing usable by season and episode number — trying the episode's own id and title".into());
                let w = Wanted { places: rounds.iter().flat_map(|r| r.1.places.clone()).collect(), abs: rounds[0].1.abs, long: rounds[0].1.long };
                OpenSubtitles.episode_fallback(q, language, say).into_iter().map(|c| Candidate { wanted: w.clone(), ..c }).collect()
            }
            None => break,
        };
        round += 1;
        let before = cands.len();
        cands.retain(|c| !names::other_episode(&c.release, &c.wanted) && !names::other_episode(&c.file, &c.wanted));
        if cands.len() < before {
            say(format!("Left out {} result(s) named for another episode", before - cands.len()));
        }
        cands.retain(|c| !names::is_partial(&c.file) && (episode || !names::is_half(&c.file)));
        for c in cands.iter_mut() {
            c.score += release_score(&c.release, &video_file).max(release_score(&c.file, &video_file)) - if c.hi && skip_hi { 8 } else { 0 };
            if episode {
                // a file with two episodes: a subtitle for both of them is the one to have
                if q.episode_end > 0 && [&c.release, &c.file].iter().any(|n| names::parse(n).eps.iter().any(|(s, a, b)| *s == q.season && *a <= q.episode && *b >= q.episode_end)) {
                    c.score += 30;
                }
                let names = [plain(&c.release), plain(&c.file)];
                let has = |t: &str| names.iter().any(|n| n.contains(t));
                if our_name.chars().count() >= 6 && has(&our_name) {
                    c.score += 20;
                } else if other_names.iter().any(|t| has(t)) {
                    c.score -= 20;
                }
            }
            if !episode && other_year(&c.release, &q.title, q.year) {
                c.score -= 25;
            }
        }
        cands.sort_by_key(|c| std::cmp::Reverse(c.score));
        let mut packs_without = 0;
        for c in &cands {
            if round == 1 && out.used >= first_round && rounds.len() > 1 {
                break;
            }
            let key = format!("{}:{}", c.provider, c.reference);
            if skip.contains(&key) {
                if tried.insert(key) {
                    out.skipped += 1;
                }
                continue;
            }
            if tried.contains(&key) {
                continue;
            }
            let name = if c.release.is_empty() { "(no release name)" } else { &c.release };
            let cached = cached_pack(&key);
            let from_cache = cached.is_some();
            let raw = match cached {
                Some(b) => Ok(b),
                None => {
                    if downloads >= MAX_DOWNLOADS || resting(c.provider).is_some() {
                        continue;
                    }
                    let Some(prov) = PROVIDERS.iter().find(|p| p.name() == c.provider) else { continue };
                    downloads += 1;
                    prov.download(c, q).map(|b| {
                        keep_pack(&key, &b);
                        Arc::new(b)
                    })
                }
            };
            tried.insert(key.clone());
            match raw.and_then(|b| subtitle_text(&b, &c.wanted, c.pack, language)) {
                Ok(text) => {
                    // the same subtitle is often on several sites: one try is enough
                    let same: String = text.chars().filter(|c| !c.is_whitespace()).collect();
                    if !texts.insert(crate::web::sha1_bytes(same.as_bytes())) {
                        say(format!("{}: the same subtitle again ({name}) — skipped", c.provider));
                        continue;
                    }
                    say(format!("{} {}: {name}", if from_cache { "From a season pack already downloaded from" } else { "Downloaded from" }, c.provider));
                    out.used += 1;
                    if !use_sub(Found { text, provider: c.provider, key }) || out.used >= limit {
                        return out.with_resting();
                    }
                }
                Err(_) if from_cache => packs_without += 1,
                Err(e) if rest_if_unavailable(c.provider, &e) => {
                    say(format!("{}: {} — left alone for now, trying the others", c.provider, resting(c.provider).unwrap_or_default()));
                }
                Err(e) => say(format!("{}: {name} not used — {}", c.provider, short_err(&e))),
            }
        }
        if packs_without > 0 {
            say(format!("{packs_without} season pack(s) downloaded earlier don't have this episode"));
        }
    }
    out.with_resting()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn zip_of(files: &[(&str, &str)]) -> Vec<u8> {
        let mut buf = std::io::Cursor::new(Vec::new());
        let mut z = zip::ZipWriter::new(&mut buf);
        for (n, t) in files {
            z.start_file(*n, zip::write::SimpleFileOptions::default()).unwrap();
            z.write_all(t.as_bytes()).unwrap();
        }
        z.finish().unwrap();
        buf.into_inner()
    }

    fn want(s: i64, e: i64) -> Wanted {
        Wanted { places: vec![(s, e)], abs: (s == 1).then_some(e), long: false }
    }

    #[test]
    fn season_pack_without_our_episode() {
        let files: Vec<(String, String)> = (1..=51).map(|e| (format!("Black.Clover.S01E{e:02}.srt"), format!("1\n00:00:01,000 --> 00:00:02,000\nep {e}\n"))).collect();
        let refs: Vec<(&str, &str)> = files.iter().map(|(a, b)| (a.as_str(), b.as_str())).collect();
        let data = zip_of(&refs);
        assert!(extract_subtitle(&data, &want(1, 52), Some(1), "en").is_err());
        let got = String::from_utf8(extract_subtitle(&data, &want(1, 7), Some(1), "en").unwrap()).unwrap();
        assert!(got.contains("ep 7\n"));
    }

    #[test]
    fn single_file_zip_of_another_episode() {
        let data = zip_of(&[("Black.Clover.S01E03.srt", "1\n00:00:01,000 --> 00:00:02,000\nx\n")]);
        let e = extract_subtitle(&data, &want(1, 52), None, "en").unwrap_err().to_string();
        assert!(e.contains("S01E03"), "{e}");
    }

    #[test]
    fn plain_and_gzipped_downloads() {
        let t = "1\n00:00:01,000 --> 00:00:02,000\nHello\n";
        let mut gz = flate2::write::GzEncoder::new(vec![], flate2::Compression::fast());
        gz.write_all(t.as_bytes()).unwrap();
        for raw in [t.as_bytes().to_vec(), gz.finish().unwrap(), zip_of(&[("a.srt", t)])] {
            assert_eq!(subtitle_text(&raw, &want(1, 1), None, "en").unwrap(), t);
        }
        for bad in [&b"<!DOCTYPE html><html>"[..], b"Rar!\x1a\x07", b"PK\x03\x04broken", b""] {
            assert!(subtitle_text(bad, &want(1, 1), None, "en").is_err());
        }
    }

    #[test]
    fn packs_are_kept_once() {
        let two = zip_of(&[("S01E01.srt", "a"), ("S01E02.srt", "b")]);
        keep_pack("t:two", &two);
        keep_pack("t:one", &zip_of(&[("S01E01.srt", "a")]));
        assert!(cached_pack("t:two").is_some());
        assert!(cached_pack("t:one").is_none());
    }

    #[test]
    fn waiting_times() {
        assert_eq!(parse_retry_after("120", 0), Some(Duration::from_secs(120)));
        assert_eq!(parse_retry_after("Thu, 01 Jan 1970 00:01:00 GMT", 0), Some(Duration::from_secs(60)));
        assert_eq!(parse_retry_after("soon", 0), None);
        assert_eq!(quota_wait(Some("1970-01-01T02:00:00.000Z"), 0), Duration::from_secs(7200));
        assert_eq!(quota_wait(None, 0), HOUR);
    }

    #[test]
    fn titles_and_years() {
        assert!(same_title("The Office (US)", "The Office"));
        assert!(!same_title("Aliens", "Alien"));
        assert!(other_year("Dune.1984.1080p", "Dune", 2021));
        assert!(!other_year("Dune.2021.1080p", "Dune", 2021));
        assert!(!other_year("Blade.Runner.2049.2017.BluRay", "Blade Runner 2049", 2017));
        assert!(!other_year("Dune.1080p", "Dune", 2021));
    }

    #[test]
    fn another_cut_scores_lower() {
        let v = "Movie (2001) Extended Bluray-1080p.mkv";
        assert!(release_score("Movie.2001.EXTENDED.1080p.BluRay", v) > release_score("Movie.2001.1080p.BluRay", v));
    }

    #[test]
    fn show_listing() {
        let v = json!({"data": [{"attributes": {"seasons": [{"season_number": 1, "episodes": [{"episode_number": 1, "title": "Pilot"}]}]}}]});
        assert_eq!(listed(&v), [Listed { season: 1, episode: 1, title: "Pilot".into() }]);
        assert!(listed(&json!({"errors": ["x"]})).is_empty());
    }
}
