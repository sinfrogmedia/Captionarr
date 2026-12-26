//! Library: movies and episodes from Jellyfin, with the subtitle files next to each video.
use parking_lot::Mutex;
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::LazyLock;
use std::time::Instant;

use crate::history::{self, HISTORY};
use crate::jellyfin::Jellyfin;
use crate::probe::{AudioStream, SubStream, PROBES};
use crate::{config, paths};

pub const SUB_EXT: &[&str] = &["srt", "ass", "ssa", "vtt", "sub", "sup"];
pub const TEXT_SUB_EXT: &[&str] = &["srt", "ass", "ssa"];
const VIDEO_EXT: &[&str] = &["mkv", "mk3d", "mp4", "m4v", "avi", "mov", "ts", "m2ts", "webm", "wmv", "mpg", "mpeg", "flv", "ogm", "iso"];
const MARKER_TAGS: &[&str] = &["forced", "sdh", "hi", "cc", "default", "foreign", "synced"];

const LANGUAGES: &[&[&str]] = &[
        &["en", "eng", "english"], &["es", "spa", "spanish", "esp"], &["fr", "fre", "fra", "french"],
        &["de", "ger", "deu", "german"], &["it", "ita", "italian"], &["pt", "por", "portuguese"],
        &["nl", "dut", "nld", "dutch"], &["sv", "swe", "swedish"], &["no", "nor", "norwegian"],
        &["da", "dan", "danish"], &["fi", "fin", "finnish"], &["pl", "pol", "polish"], &["ru", "rus", "russian"],
        &["ja", "jpn", "japanese"], &["ko", "kor", "korean"], &["zh", "chi", "zho", "chinese"],
        &["ar", "ara", "arabic"], &["tr", "tur", "turkish"],
];

/// More languages that turn up inside video files. Kept apart from the list above, which also reads file names:
/// "is", "my" or "am" in a title is a word there, not a language.
const MORE_LANGUAGES: &[(&[&str], &str)] = &[
    (&["cs", "cze", "ces"], "Czech"), (&["el", "gre", "ell"], "Greek"), (&["ro", "rum", "ron"], "Romanian"),
    (&["hu", "hun"], "Hungarian"), (&["he", "heb", "iw"], "Hebrew"), (&["hi", "hin"], "Hindi"),
    (&["id", "ind"], "Indonesian"), (&["ms", "may", "msa"], "Malay"), (&["th", "tha"], "Thai"),
    (&["vi", "vie"], "Vietnamese"), (&["uk", "ukr"], "Ukrainian"), (&["hr", "hrv", "scr"], "Croatian"),
    (&["sr", "srp", "scc"], "Serbian"), (&["sk", "slo", "slk"], "Slovak"), (&["sl", "slv"], "Slovenian"),
    (&["bg", "bul"], "Bulgarian"), (&["lt", "lit"], "Lithuanian"), (&["lv", "lav"], "Latvian"),
    (&["et", "est"], "Estonian"), (&["ca", "cat"], "Catalan"), (&["gl", "glg"], "Galician"),
    (&["eu", "baq", "eus"], "Basque"), (&["fa", "per", "fas"], "Persian"), (&["mk", "mac", "mkd"], "Macedonian"),
    (&["is", "ice", "isl"], "Icelandic"), (&["ta", "tam"], "Tamil"), (&["te", "tel"], "Telugu"),
    (&["ml", "mal"], "Malayalam"), (&["kn", "kan"], "Kannada"), (&["mr", "mar"], "Marathi"),
    (&["bn", "ben"], "Bengali"), (&["pa", "pan"], "Punjabi"), (&["gu", "guj"], "Gujarati"),
    (&["ur", "urd"], "Urdu"), (&["fil"], "Filipino"), (&["tl", "tgl"], "Tagalog"),
    (&["nb", "nob"], "Norwegian Bokmål"), (&["nn", "nno"], "Norwegian Nynorsk"), (&["sq", "alb", "sqi"], "Albanian"),
    (&["hy", "arm", "hye"], "Armenian"), (&["ka", "geo", "kat"], "Georgian"), (&["my", "bur", "mya"], "Burmese"),
    (&["cy", "wel", "cym"], "Welsh"), (&["ga", "gle"], "Irish"), (&["bs", "bos"], "Bosnian"),
    (&["az", "aze"], "Azerbaijani"), (&["kk", "kaz"], "Kazakh"), (&["mn", "mon"], "Mongolian"),
    (&["km", "khm"], "Khmer"), (&["lo", "lao"], "Lao"), (&["am", "amh"], "Amharic"),
    (&["af", "afr"], "Afrikaans"), (&["sw", "swa"], "Swahili"), (&["la", "lat"], "Latin"),
    (&["yue"], "Cantonese"), (&["cmn"], "Mandarin"), (&["co", "cos"], "Corsican"),
    (&["si", "sin"], "Sinhala"), (&["ne", "nep"], "Nepali"), (&["be", "bel"], "Belarusian"),
    (&["eo", "epo"], "Esperanto"),
];

fn aliases(lang: &str) -> Vec<&'static str> {
    LANGUAGES.iter().find(|row| row[0] == lang).map(|r| r.to_vec()).unwrap_or_default()
}

fn is_language(tag: &str) -> bool {
    let base = tag.split('-').next().unwrap_or(tag);
    LANGUAGES.iter().any(|row| row.contains(&base))
}

pub fn lang_matches(tag: &str, language: &str) -> bool {
    if tag.is_empty() {
        return true; // untagged subtitles are taken as the main language
    }
    // both written forms of Norwegian, and the kinds of Chinese, are what someone who picked that language reads
    let same = |t: &str| match lang_key(t).as_str() {
        "nb" | "nn" => "no".to_string(),
        "cmn" | "yue" => "zh".to_string(),
        k => k.to_string(),
    };
    same(tag) == same(language)
}

/// One short name per language, however it is tagged: "spa", "es-419" and "Spanish" -> "es". "" when it isn't tagged.
pub fn lang_key(tag: &str) -> String {
    let base = tag.trim_matches(|c: char| c == '"' || c.is_whitespace()).split(['-', '_']).next().unwrap_or(tag).to_lowercase();
    if matches!(base.as_str(), "und" | "unk" | "mis" | "zxx") {
        return String::new();
    }
    LANGUAGES.iter().find(|row| row.contains(&base.as_str())).map(|r| r[0])
        .or_else(|| MORE_LANGUAGES.iter().find(|(codes, _)| codes.contains(&base.as_str())).map(|(codes, _)| codes[0]))
        .map(String::from).unwrap_or(base)
}

/// "es" -> "Spanish", for messages.
pub fn lang_name(key: &str) -> String {
    if let Some((_, name)) = MORE_LANGUAGES.iter().find(|(codes, _)| codes.contains(&key)) {
        return name.to_string();
    }
    let name = aliases(key).into_iter().find(|a| a.len() > 3).unwrap_or(key);
    if name == key {
        return key.to_uppercase();
    }
    name[..1].to_uppercase() + &name[1..]
}

/// The languages a video can be heard in, the one it starts with first (commentary doesn't count).
pub fn sound_languages(audio: &[AudioStream]) -> Vec<String> {
    let mut v: Vec<&AudioStream> = audio.iter().filter(|a| !a.extra).collect();
    v.sort_by_key(|a| !a.default);
    let mut out: Vec<String> = vec![];
    for a in v {
        let k = lang_key(&a.lang);
        if !out.contains(&k) {
            out.push(k);
        }
    }
    out
}

/// The languages of a show, each with the number of episodes that have it, only when some have more than one.
fn show_languages(eps: &[&Item]) -> Vec<(String, usize)> {
    let mut n: Vec<(String, usize)> = vec![];
    let mut several = false;
    for l in eps.iter().filter_map(|e| e.audio.as_ref()).map(|a| sound_languages(a)) {
        several |= l.iter().filter(|k| !k.is_empty()).count() > 1;
        for k in l {
            match n.iter_mut().find(|x| x.0 == k) {
                Some(x) => x.1 += 1,
                None => n.push((k, 1)),
            }
        }
    }
    n.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    if several { n } else { vec![] }
}

/// ISO 639-2 code of a language (for matching built-in tracks): en -> eng
pub fn lang3(language: &str) -> &'static str {
    aliases(language).get(1).copied()
        .or_else(|| MORE_LANGUAGES.iter().find(|(c, _)| c.contains(&language)).and_then(|(c, _)| c.get(1).or(c.first()).copied()))
        .unwrap_or("und")
}

pub fn ext_of(name: &str) -> String {
    Path::new(name).extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default()
}

pub fn stem_of(name: &str) -> String {
    Path::new(name).file_stem().map(|e| e.to_string_lossy().to_string()).unwrap_or_default()
}

/// Language tag of a subtitle next to a video ("movie.en.srt" -> "en", "movie.srt" -> ""),
/// None if the file doesn't belong to the video.
pub fn lang_of(sub_name: &str, video_stem: &str) -> Option<String> {
    if !SUB_EXT.contains(&ext_of(sub_name).as_str()) {
        return None;
    }
    let base = stem_of(sub_name);
    let (bl, vl) = (base.to_lowercase(), video_stem.to_lowercase());
    if bl == vl {
        return Some(String::new());
    }
    if !bl.starts_with(&format!("{vl}.")) {
        return None;
    }
    let tags: Vec<&str> = bl[vl.len() + 1..].split('.').filter(|t| !t.is_empty() && !MARKER_TAGS.contains(t)).collect();
    // "movie.Some Title.en.srt": the language is the tag that is one, wherever it stands
    let lang = tags.iter().rev().find(|t| is_language(t)).or(tags.first());
    Some(lang.map(|t| t.to_string()).unwrap_or_default())
}

pub fn is_forced(name: &str) -> bool {
    name.to_lowercase().contains(".forced.")
}

fn list_dir(folder: &Path) -> Option<Vec<String>> {
    Some(std::fs::read_dir(folder).ok()?.filter_map(|e| e.ok()).map(|e| e.file_name().to_string_lossy().to_string()).collect())
}

/// External text subtitles for the video in the chosen language (not forced), sorted.
pub fn subtitle_files(video: &str, language: &str, listing: Option<&[String]>) -> Vec<PathBuf> {
    let vp = Path::new(video);
    let folder = vp.parent().unwrap_or(Path::new("."));
    let stem = stem_of(video);
    let owned;
    let names: &[String] = match listing {
        Some(l) => l,
        None => {
            owned = list_dir(folder).unwrap_or_default();
            &owned
        }
    };
    let mut out: Vec<PathBuf> = names
        .iter()
        .filter(|n| !is_forced(n) && TEXT_SUB_EXT.contains(&ext_of(n).as_str()))
        .filter(|n| lang_of(n, &stem).map(|t| lang_matches(&t, language)).unwrap_or(false))
        .map(|n| folder.join(n))
        .collect();
    drop_others(&mut out, names, &stem, |p| p.file_name().map(|f| f.to_string_lossy().to_string()).unwrap_or_default());
    out.sort();
    out
}

/// "Movie.Extended.en.srt" belongs to "Movie.Extended.mkv" when that is there, not to "Movie.mkv".
fn longer_names(names: &[String], stem: &str) -> Vec<String> {
    let start = format!("{}.", stem.to_lowercase());
    names.iter().filter(|n| VIDEO_EXT.contains(&ext_of(n).as_str())).map(|n| format!("{}.", stem_of(n).to_lowercase()))
        .filter(|o| o.starts_with(&start) && o.len() > start.len()).collect()
}

fn drop_others<T>(files: &mut Vec<T>, names: &[String], stem: &str, name: impl Fn(&T) -> String) {
    let others = longer_names(names, stem);
    if !others.is_empty() {
        files.retain(|f| { let n = name(f).to_lowercase(); !others.iter().any(|o| n.starts_with(o.as_str())) });
    }
}

/// Picture subtitles (.sup) for the video in the chosen language (not forced), sorted.
pub fn picture_files(video: &str, language: &str, listing: Option<&[String]>) -> Vec<String> {
    let stem = stem_of(video);
    let owned;
    let names: &[String] = match listing {
        Some(l) => l,
        None => {
            owned = list_dir(Path::new(video).parent().unwrap_or(Path::new("."))).unwrap_or_default();
            &owned
        }
    };
    let mut out: Vec<String> = names
        .iter()
        .filter(|n| !is_forced(n) && ext_of(n) == "sup")
        .filter(|n| lang_of(n, &stem).map(|t| lang_matches(&t, language)).unwrap_or(false))
        .cloned()
        .collect();
    drop_others(&mut out, names, &stem, |n| n.clone());
    out.sort();
    out
}

/// Every subtitle-related file next to a video: any language, forced ones and .bak backups.
pub fn item_files(video: &str, language: &str) -> Vec<Value> {
    let vp = Path::new(video);
    let folder = vp.parent().unwrap_or(Path::new("."));
    let stem = stem_of(video);
    let mut names = list_dir(folder).unwrap_or_default();
    names.sort();
    let others = longer_names(&names, &stem);
    let mut out = vec![];
    for n in names {
        let is_bak = n.to_lowercase().ends_with(".bak");
        let base = if is_bak { n[..n.len() - 4].to_string() } else { n.clone() };
        let Some(tag) = lang_of(&base, &stem) else { continue };
        if others.iter().any(|o| base.to_lowercase().starts_with(o.as_str())) {
            continue;
        }
        let size = std::fs::metadata(folder.join(&n)).map(|m| m.len()).unwrap_or(0);
        let kind = if is_bak {
            "backup"
        } else if is_forced(&n) {
            "forced"
        } else if lang_matches(&tag, language) {
            "subtitle"
        } else {
            "other"
        };
        out.push(json!({"name": n, "kind": kind, "lang": tag, "size": size,
                        "syncable": TEXT_SUB_EXT.contains(&ext_of(&base).as_str())}));
    }
    out
}

/// Jellyfin's path for a file -> the path on this computer. Without a path map the same path is used
/// (Jellyfin on this computer); with one, only mapped folders are reachable.
pub fn map_path(jf_path: &str) -> Option<String> {
    if jf_path.is_empty() {
        return None;
    }
    let map = config::path_map();
    if map.is_empty() {
        // "/data/movies/…" on Windows: Jellyfin runs in Docker or on another computer, and these aren't paths here
        let elsewhere = cfg!(windows) && jf_path.starts_with('/') && !jf_path.starts_with("//");
        return (!elsewhere).then(|| jf_path.to_string());
    }
    let norm = jf_path.replace('\\', "/");
    let low = norm.to_lowercase();
    for (src, dst) in map {
        let sl = src.to_lowercase();
        if low == sl || low.starts_with(&format!("{sl}/")) {
            let rel = norm.get(src.len()..)?.trim_start_matches('/');
            if rel.split('/').any(|p| p == "..") {
                return None;
            }
            let sep = if dst.contains('\\') { "\\" } else { "/" };
            return Some(if rel.is_empty() { dst } else { format!("{dst}{sep}{}", rel.replace('/', sep)) });
        }
    }
    None
}

/// The folders of Jellyfin's libraries, longest first.
static LIBRARY_FOLDERS: Mutex<Vec<String>> = Mutex::new(Vec::new());

fn is_collection(it: &Value) -> bool {
    if let Some(t) = it["Type"].as_str() {
        if !["Movie", "Episode", "Video"].contains(&t) {
            return true;
        }
    }
    let p = it["Path"].as_str().unwrap_or("").replace('\\', "/").to_lowercase();
    p.contains("[boxset]") || p.contains("/data/collections/") || p.contains("/server/data/collections")
}

/// The folder to name for a video that can't be reached: the library folder it's in, as Jellyfin has it.
fn unmapped_root(jf_path: &str) -> String {
    let low = jf_path.replace('\\', "/").to_lowercase();
    if let Some(f) = LIBRARY_FOLDERS.lock().iter().find(|f| low.starts_with(&format!("{}/", f.replace('\\', "/").trim_end_matches('/').to_lowercase()))) {
        return f.clone();
    }
    let parts: Vec<&str> = jf_path.split(['/', '\\']).collect();
    if parts.len() > 2 { parts[..parts.len() - 2].join("/") } else { jf_path.to_string() }
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct Item {
    pub id: String,
    pub kind: String, // movie | episode
    pub title: String,
    pub year: i64,
    pub imdb: String,
    pub tvdb: String,
    pub jf_path: String,
    pub path: Option<String>,
    pub subs: Vec<String>,
    /// picture subtitles next to the video (.sup, e.g. exported from a Blu-ray): can be played, not synced
    pub pics: Vec<String>,
    pub last: Option<Value>,
    pub embedded: Option<Vec<SubStream>>,
    pub audio: Option<Vec<AudioStream>>,
    pub missing_on_disk: bool,
    pub season: i64,
    pub episode: i64,
    /// the last episode in a file that holds several, else 0
    pub episode_end: i64,
    pub series_id: String,
    pub series_title: String,
    pub synced: Option<Value>,
}

impl Item {
    pub fn public(&self) -> Value {
        let file = match &self.path {
            Some(p) => Path::new(p).file_name().map(|f| f.to_string_lossy().to_string()).unwrap_or_default(),
            None => self.jf_path.rsplit(['/', '\\']).next().unwrap_or("").to_string(),
        };
        let mut v = json!({
            "id": self.id, "title": self.title, "year": self.year, "subs": self.subs, "pics": self.pics, "mapped": self.path.is_some(),
            "last": self.last, "file": file, "missing_on_disk": self.missing_on_disk, "has_file": !self.jf_path.is_empty(),
            "synced": self.synced,
            "sound": self.audio.as_ref().map(|a| sound_languages(a)),
            "builtin": self.embedded.as_ref().map(|e| e.iter().map(|s| json!({"lang": s.lang, "forced": s.forced, "kind": s.kind})).collect::<Vec<_>>()),
        });
        if self.kind == "episode" {
            v["season"] = json!(self.season);
            v["episode"] = json!(self.episode);
            if self.episode_end > 0 {
                v["episode_end"] = json!(self.episode_end);
            }
        } else {
            v["season"] = Value::Null;
            v["episode"] = Value::Null;
        }
        v
    }
}

#[derive(Clone, Debug, Default)]
pub struct Series {
    pub id: String,
    pub title: String,
    pub year: i64,
    pub imdb: String,
    pub tvdb: String,
    pub episodes: Vec<String>,
}

#[derive(Default)]
pub struct Data {
    pub movies: HashMap<String, Item>,
    pub series: HashMap<String, Series>,
    pub episodes: HashMap<String, Item>,
    pub unmapped: HashMap<String, u64>,
    pub per_library: Vec<Value>,
    pub library_user: String,
}

pub struct Library {
    pub data: Mutex<Data>,
    pub state: Mutex<Value>,
    scanning: AtomicBool,
    /// asked for while a read was going on
    again: AtomicBool,
    /// videos whose files changed since the last read started
    touched: Mutex<HashSet<String>>,
    loaded: AtomicBool,
}

pub static LIBRARY: LazyLock<Library> = LazyLock::new(|| Library {
    data: Mutex::new(Data::default()),
    state: Mutex::new(json!({"status": "empty", "message": "Library not loaded yet", "updated": null})),
    scanning: AtomicBool::new(false),
    again: AtomicBool::new(false),
    touched: Default::default(),
    loaded: AtomicBool::new(false),
});

fn s(v: &Value) -> String {
    v.as_str().unwrap_or("").to_string()
}

fn make_item(it: &Value, kind: &str, unmapped: &mut HashMap<String, u64>) -> Item {
    let jf_path = s(&it["Path"]);
    let local = map_path(&jf_path);
    if !jf_path.is_empty() && local.is_none() {
        *unmapped.entry(unmapped_root(&jf_path)).or_default() += 1;
    }
    Item {
        id: s(&it["Id"]),
        kind: kind.into(),
        title: s(&it["Name"]),
        year: it["ProductionYear"].as_i64().unwrap_or(0),
        imdb: s(&it["ProviderIds"]["Imdb"]),
        tvdb: s(&it["ProviderIds"]["Tvdb"]),
        embedded: local.as_deref().and_then(|p| PROBES.cached(p)),
        audio: local.as_deref().and_then(|p| PROBES.cached_audio(p)),
        path: local,
        jf_path,
        ..Default::default()
    }
}

fn set_state(status: &str, message: String) {
    let mut st = LIBRARY.state.lock();
    st["status"] = json!(status);
    st["message"] = json!(message);
}

impl Library {
    /// Reload from Jellyfin in the background. False if a reload is already running.
    pub fn refresh_async(&'static self) -> bool {
        if self.scanning.swap(true, Ordering::SeqCst) {
            self.again.store(true, Ordering::SeqCst); // settings may have changed: once more when this one is done
            return false;
        }
        std::thread::spawn(move || {
            // right after the computer starts Jellyfin may not be up yet: keep trying until the first load worked
            let mut wait = 15;
            loop {
                self.again.store(false, Ordering::SeqCst);
                let Err(e) = self.refresh() else {
                    if self.again.load(Ordering::SeqCst) {
                        continue;
                    }
                    break;
                };
                tracing::error!("library refresh failed: {e:#}");
                set_state("error", format!("Library refresh failed: {e}"));
                if Jellyfin::new().key.is_empty() && !self.again.load(Ordering::SeqCst) {
                    break;
                }
                let t = Instant::now();
                while t.elapsed().as_secs() < wait && !self.again.load(Ordering::SeqCst) {
                    std::thread::sleep(std::time::Duration::from_secs(1));
                }
                wait = if self.again.load(Ordering::SeqCst) { 15 } else { (wait * 2).min(300) };
            }
            self.scanning.store(false, Ordering::SeqCst);
        });
        true
    }

    /// The library has been read at least once since the start.
    pub fn loaded(&self) -> bool {
        self.loaded.load(Ordering::SeqCst)
    }

    fn refresh(&self) -> anyhow::Result<()> {
        let t0 = Instant::now();
        self.touched.lock().clear();
        set_state("loading", "Loading movies from Jellyfin…".into());
        let jf = Jellyfin::new();
        if jf.key.is_empty() {
            anyhow::bail!("Add your Jellyfin API key in Settings");
        }
        let language = config::language();
        let mut unmapped = HashMap::new();
        let user = jf.library_user();
        let ask: Vec<(&str, String)> = user.iter().map(|(id, _)| ("UserId", id.clone())).collect();
        if let Some((_, name)) = &user {
            tracing::info!("reading the library as Jellyfin user {name}");
        }
        let with = |extra: &[(&'static str, &str)]| -> Vec<(&str, String)> {
            let mut p = ask.clone();
            p.extend(extra.iter().map(|(k, v)| (*k, v.to_string())));
            p
        };

        // movies, one library at a time
        let mut movies = HashMap::new();
        let mut per_lib = vec![];
        let mut skipped = vec![];
        let libs = movie_libraries(&jf);
        for (name, lib_id) in &libs {
            set_state("loading", format!("Loading movies from Jellyfin ({name})…"));
            let (items, total) = jf.all_items(&with(&[
                ("ParentId", lib_id), ("IncludeItemTypes", "Movie,Video"), ("Recursive", "true"),
                ("Fields", "Path,ProviderIds,ProductionYear"), ("SortBy", "SortName"),
            ]))?;
            let mut got = 0;
            for it in &items {
                if is_collection(it) || !it["ExtraType"].is_null() {
                    if skipped.len() < 15 {
                        skipped.push(json!({"name": it["Name"], "type": it["Type"], "path": it["Path"]}));
                    }
                    continue;
                }
                let m = make_item(it, "movie", &mut unmapped);
                movies.insert(m.id.clone(), m);
                got += 1;
            }
            per_lib.push(json!({"library": name, "movies": got, "jellyfin_total": total}));
        }
        if libs.is_empty() {
            let (items, total) = jf.all_items(&with(&[
                ("IncludeItemTypes", "Movie"), ("Recursive", "true"),
                ("Fields", "Path,ProviderIds,ProductionYear"), ("SortBy", "SortName"),
            ]))?;
            for it in items.iter().filter(|i| !is_collection(i)) {
                let m = make_item(it, "movie", &mut unmapped);
                movies.insert(m.id.clone(), m);
            }
            per_lib.push(json!({"library": "all", "movies": movies.len(), "jellyfin_total": total}));
        }

        set_state("loading", "Loading TV shows from Jellyfin…".into());
        let (sitems, _) = jf.all_items(&with(&[
            ("IncludeItemTypes", "Series"), ("Recursive", "true"), ("Fields", "ProviderIds,ProductionYear"),
            ("SortBy", "SortName"),
        ]))?;
        let mut series: HashMap<String, Series> = sitems
            .iter()
            .map(|it| {
                (s(&it["Id"]), Series {
                    id: s(&it["Id"]), title: s(&it["Name"]), year: it["ProductionYear"].as_i64().unwrap_or(0),
                    imdb: s(&it["ProviderIds"]["Imdb"]), tvdb: s(&it["ProviderIds"]["Tvdb"]), episodes: vec![],
                })
            })
            .collect();

        set_state("loading", "Loading episodes from Jellyfin…".into());
        let (eitems, _) = jf.all_items(&with(&[
            ("IncludeItemTypes", "Episode"), ("Recursive", "true"), ("Fields", "Path,ProviderIds"),
            ("SortBy", "SeriesSortName,ParentIndexNumber,IndexNumber"),
        ]))?;
        let mut episodes = HashMap::new();
        for it in eitems.iter().filter(|i| !is_collection(i)) {
            let mut e = make_item(it, "episode", &mut unmapped);
            e.season = it["ParentIndexNumber"].as_i64().unwrap_or(0);
            e.episode = it["IndexNumber"].as_i64().unwrap_or(0);
            // Jellyfin says so, or else the file's name does ("S01E05-E06")
            let named = || crate::providers::episodes_in_name(e.jf_path.rsplit(['/', '\\']).next().unwrap_or("")).filter(|(s, a, _)| *s == e.season && *a == e.episode).map(|x| x.2);
            e.episode_end = it["IndexNumberEnd"].as_i64().or_else(named).filter(|n| *n > e.episode && *n < e.episode + 12 && e.episode > 0).unwrap_or(0);
            e.series_id = s(&it["SeriesId"]);
            e.series_title = s(&it["SeriesName"]);
            if let Some(sr) = series.get_mut(&e.series_id) {
                sr.episodes.push(e.id.clone());
                e.year = sr.year;
            }
            episodes.insert(e.id.clone(), e);
        }

        if movies.is_empty() && episodes.is_empty() {
            let d = self.data.lock();
            if !d.movies.is_empty() || !d.episodes.is_empty() {
                anyhow::bail!("Jellyfin answered with an empty library — keeping the one from before");
            }
        }

        set_state("loading", "Checking subtitle files on disk…".into());
        scan_status(movies.values_mut().chain(episodes.values_mut()), &language);
        let id_to_path: HashMap<String, String> =
            movies.values().chain(episodes.values()).filter_map(|i| i.path.clone().map(|p| (i.id.clone(), p))).collect();
        HISTORY.attach_paths(&id_to_path);
        let (by_path, by_id) = HISTORY.index();
        for it in movies.values_mut().chain(episodes.values_mut()) {
            attach_history(it, &by_path, &by_id);
        }

        let probe_list: Vec<(String, String)> = movies
            .values()
            .chain(episodes.values())
            .filter_map(|i| i.path.clone().map(|p| (i.id.clone(), p)))
            .collect();
        write_report(&jf, &movies, &episodes, &per_lib, &unmapped, &skipped, user.as_ref().map(|u| u.1.as_str()));
        let (nm, ns, ne) = (movies.len(), series.len(), episodes.len());
        {
            let mut d = self.data.lock();
            for (new, old) in [(&mut movies, &d.movies), (&mut episodes, &d.episodes)] {
                for (k, v) in new.iter_mut() {
                    if let Some(o) = old.get(k) {
                        if o.last.is_some() {
                            v.last = o.last.clone(); // keep last job results across reloads
                        }
                    }
                }
            }
            d.movies = movies;
            d.series = series;
            d.episodes = episodes;
            d.unmapped = unmapped;
            d.per_library = per_lib;
            d.library_user = user.map(|u| u.1).unwrap_or_default();
        }
        self.loaded.store(true, Ordering::SeqCst);
        // what a job changed while the files were being read
        let touched: Vec<String> = self.touched.lock().drain().collect();
        touched.iter().for_each(|id| self.rescan(id, false));
        PROBES.scan_async(probe_list, |id, subs, audio| LIBRARY.update(id, |it| {
            it.embedded = Some(subs);
            it.audio = Some(audio);
        }));
        *self.state.lock() = json!({
            "status": "ready", "updated": chrono::Local::now().format("%Y-%m-%d %H:%M").to_string(), "read": chrono::Local::now().timestamp_millis(),
            "message": format!("{nm} movies, {ns} shows, {ne} episodes ({}s)", t0.elapsed().as_secs()),
        });
        Ok(())
    }

    pub fn get(&self, id: &str) -> Option<Item> {
        let d = self.data.lock();
        d.movies.get(id).or_else(|| d.episodes.get(id)).cloned()
    }

    pub fn path_of(&self, id: &str) -> Option<String> {
        let d = self.data.lock();
        d.movies.get(id).or_else(|| d.episodes.get(id))?.path.clone()
    }

    pub fn update(&self, id: &str, f: impl FnOnce(&mut Item)) {
        let mut d = self.data.lock();
        if let Some(it) = d.movies.get_mut(id) {
            f(it);
        } else if let Some(it) = d.episodes.get_mut(id) {
            f(it);
        }
    }

    pub fn series_of(&self, ep: &Item) -> Option<Series> {
        self.data.lock().series.get(&ep.series_id).cloned()
    }

    /// The ids of every movie and episode.
    pub fn all_ids(&self) -> Vec<String> {
        let d = self.data.lock();
        d.movies.keys().chain(d.episodes.keys()).cloned().collect()
    }

    /// Series ids expand to their episodes; duplicates removed, order kept.
    pub fn expand(&self, ids: &[String]) -> Vec<String> {
        let d = self.data.lock();
        let mut out = vec![];
        let mut seen = HashSet::new();
        for i in ids {
            let list: Vec<String> = if let Some(sr) = d.series.get(i) {
                sr.episodes.clone()
            } else if d.movies.contains_key(i) || d.episodes.contains_key(i) {
                vec![i.clone()]
            } else {
                vec![]
            };
            for x in list {
                if seen.insert(x.clone()) {
                    out.push(x);
                }
            }
        }
        out
    }

    /// Re-read one item's subtitle files (and built-in tracks with probe=true).
    pub fn rescan(&self, id: &str, probe: bool) {
        let Some(it) = self.get(id) else { return };
        let Some(path) = it.path.clone() else { return };
        let embedded = if probe { PROBES.get(&path, true) } else { None };
        let audio = PROBES.cached_audio(&path);
        let folder = Path::new(&path).parent().unwrap_or(Path::new("."));
        // a folder that can't be read right now (a drive that went away) isn't one without subtitles
        let Some(names) = list_dir(folder) else {
            self.update(id, |i| i.missing_on_disk = true);
            return;
        };
        let there = names.iter().any(|n| Path::new(&path).file_name().map(|f| f.to_string_lossy() == n.as_str()).unwrap_or(false)) || Path::new(&path).exists();
        let subs: Vec<String> = subtitle_files(&path, &config::language(), Some(&names))
            .iter()
            .filter_map(|p| p.file_name().map(|f| f.to_string_lossy().to_string()))
            .collect();
        let pics = picture_files(&path, &config::language(), Some(&names));
        self.touched.lock().insert(id.to_string());
        self.update(id, |i| {
            i.missing_on_disk = !there;
            i.subs = subs;
            i.pics = pics;
            if embedded.is_some() {
                i.embedded = embedded;
            }
            if audio.is_some() {
                i.audio = audio;
            }
        });
        let e = HISTORY.find(&path, id);
        let synced = e.and_then(|e| history_of(&path, &e));
        self.update(id, |i| i.synced = synced);
    }

    /// Mark (or unmark) an item as synced by hand.
    pub fn mark_synced(&self, id: &str, on: bool) -> anyhow::Result<()> {
        let it = self.get(id).ok_or_else(|| anyhow::anyhow!("not found"))?;
        let path = it.path.clone().ok_or_else(|| anyhow::anyhow!("folder not reachable"))?;
        if on {
            let sub = subtitle_files(&path, &config::language(), None).into_iter().next();
            HISTORY.record(&path, id, &it.title, sub.as_deref(), "marked", "marked as synced by hand");
        } else {
            HISTORY.forget(&path, id);
        }
        self.rescan(id, false);
        Ok(())
    }

    pub fn delete_file(&self, id: &str, name: &str) -> anyhow::Result<()> {
        let it = self.get(id).ok_or_else(|| anyhow::anyhow!("not found"))?;
        let path = it.path.ok_or_else(|| anyhow::anyhow!("folder not reachable"))?;
        let allowed: HashSet<String> =
            item_files(&path, &config::language()).iter().map(|f| s(&f["name"])).collect();
        if !allowed.contains(name) || name.contains('/') || name.contains('\\') {
            anyhow::bail!("not a subtitle file of this video");
        }
        std::fs::remove_file(Path::new(&path).parent().unwrap_or(Path::new(".")).join(name))?;
        self.rescan(id, false);
        Ok(())
    }

    /// Delete every subtitle file next to these videos (and shows' episodes): any language, forced ones and
    /// backups. Subtitles stored inside the video files are not touched. Items `skip` says are busy are left alone.
    /// Returns (files deleted, videos cleared, videos skipped, Jellyfin items to refresh).
    pub fn delete_subtitles(&self, ids: &[String], skip: &dyn Fn(&str) -> bool) -> (usize, usize, usize, Vec<String>) {
        let lang = config::language();
        let (mut files, mut videos, mut skipped) = (0, 0, 0);
        let mut refresh: Vec<String> = vec![];
        let mut gone: Vec<(String, String)> = vec![];
        for id in self.expand(ids) {
            let Some(it) = self.get(&id) else { continue };
            let Some(path) = it.path.clone() else { continue };
            if skip(&id) {
                skipped += 1;
                continue;
            }
            let folder = Path::new(&path).parent().unwrap_or(Path::new(".")).to_path_buf();
            let mut n = 0;
            for f in item_files(&path, &lang) {
                let name = s(&f["name"]);
                if name.contains('/') || name.contains('\\') {
                    continue;
                }
                match std::fs::remove_file(folder.join(&name)) {
                    Ok(()) => n += 1,
                    Err(e) => tracing::warn!("couldn't delete {name}: {e}"),
                }
            }
            if n > 0 {
                files += n;
                videos += 1;
                gone.push((path.clone(), id.clone()));
                let target = if it.kind == "episode" && !it.series_id.is_empty() { it.series_id.clone() } else { id.clone() };
                if !refresh.contains(&target) {
                    refresh.push(target);
                }
            }
        }
        HISTORY.forget_all(&gone);
        for (_, id) in &gone {
            self.rescan(id, false);
        }
        tracing::info!("deleted {files} subtitle files next to {videos} videos ({skipped} busy, skipped)");
        (files, videos, skipped, refresh)
    }

    /// Videos whose only subtitle in your language is a picture one: (id, path, mode). "strip" = it's inside the
    /// video (Export looks for a text one and takes the picture track out); "find" = a .sup file sits next to it.
    pub fn picture_only(&self, language: &str) -> Vec<(String, String, &'static str)> {
        let d = self.data.lock();
        let mut out = vec![];
        // in library order, so they are queued (and later done) show by show
        let mut items: Vec<&Item> = d.movies.values().chain(d.episodes.values()).collect();
        items.sort_by_cached_key(|i| (if i.series_title.is_empty() { &i.title } else { &i.series_title }.to_lowercase(), i.season, i.episode));
        for it in items {
            let Some(path) = it.path.clone() else { continue };
            if !it.subs.is_empty() {
                continue;
            }
            if !it.pics.is_empty() {
                out.push((it.id.clone(), path, "find"));
                continue;
            }
            let Some(emb) = &it.embedded else { continue };
            let text_mine = emb.iter().any(|s| s.kind == "text" && !s.forced && !s.commentary && lang_matches(&s.lang, language));
            let pic_mine = emb.iter().any(|s| s.kind == "image" && !s.forced && !s.commentary && s.lang != "und" && lang_matches(&s.lang, language));
            if pic_mine && !text_mine {
                out.push((it.id.clone(), path, "strip"));
            }
        }
        out
    }

    pub fn backup_files(&self) -> Vec<PathBuf> {
        let paths: Vec<String> = {
            let d = self.data.lock();
            d.movies.values().chain(d.episodes.values()).filter_map(|i| i.path.clone()).collect()
        };
        let lang = config::language();
        let mut seen = HashSet::new();
        let mut out = vec![];
        for p in paths {
            for f in item_files(&p, &lang) {
                if f["kind"] == "backup" {
                    let full = Path::new(&p).parent().unwrap_or(Path::new(".")).join(s(&f["name"]));
                    if seen.insert(full.clone()) {
                        out.push(full);
                    }
                }
            }
        }
        out
    }

    pub fn movie_list(&self) -> Vec<Value> {
        let d = self.data.lock();
        let mut v: Vec<&Item> = d.movies.values().collect();
        v.sort_by_key(|m| m.title.to_lowercase());
        v.iter().map(|m| m.public()).collect()
    }

    pub fn series_list(&self) -> Vec<Value> {
        let d = self.data.lock();
        let mut v: Vec<&Series> = d.series.values().collect();
        v.sort_by_key(|s| s.title.to_lowercase());
        v.iter()
            .map(|s| {
                let eps: Vec<&Item> = s.episodes.iter().filter_map(|e| d.episodes.get(e)).collect();
                json!({
                    "builtin": eps.iter().filter(|e| e.embedded.as_ref().map(|x| !x.is_empty()).unwrap_or(false)).count(),
                    "id": s.id, "title": s.title, "year": s.year, "episodes": eps.len(), "sound": show_languages(&eps),
                    "with_subs": eps.iter().filter(|e| !e.subs.is_empty() || !e.pics.is_empty()).count(),
                    "synced": eps.iter().filter(|e| e.synced.is_some()).count(),
                    "mapped": eps.iter().filter(|e| e.path.is_some()).count(),
                })
            })
            .collect()
    }

    pub fn episode_list(&self, series_id: &str) -> Vec<Value> {
        let d = self.data.lock();
        d.series
            .get(series_id)
            .map(|s| s.episodes.iter().filter_map(|e| d.episodes.get(e)).map(|e| e.public()).collect())
            .unwrap_or_default()
    }
}

fn attach_history(it: &mut Item, by_path: &HashMap<String, history::Entry>, by_id: &HashMap<String, history::Entry>) {
    let e = it.path.as_deref().and_then(|p| by_path.get(&history::path_key(p))).or_else(|| by_id.get(&it.id));
    it.synced = e.and_then(|e| history_of(it.path.as_deref().unwrap_or(""), e));
}

/// What the page shows of a history record.
fn history_of(path: &str, e: &history::Entry) -> Option<Value> {
    if e.how == "removed" {
        return None; // a wrong subtitle was taken away: not a sync
    }
    let cur = Path::new(path).parent().map(|d| d.join(&e.subtitle)).filter(|p| !e.subtitle.is_empty() && p.exists());
    Some(history::public(e, cur.as_deref()))
}

fn scan_status<'a>(items: impl Iterator<Item = &'a mut Item>, language: &str) {
    let mut listings: HashMap<PathBuf, Option<Vec<String>>> = HashMap::new();
    for it in items {
        let Some(path) = it.path.clone() else { continue };
        let folder = Path::new(&path).parent().unwrap_or(Path::new(".")).to_path_buf();
        let names = listings.entry(folder.clone()).or_insert_with(|| list_dir(&folder));
        match names {
            None => it.missing_on_disk = true,
            Some(n) => {
                let file = Path::new(&path).file_name().map(|f| f.to_string_lossy().to_string()).unwrap_or_default();
                it.missing_on_disk = !n.iter().any(|x| *x == file || cfg!(windows) && x.eq_ignore_ascii_case(&file)) && !Path::new(&path).exists();
                it.subs = subtitle_files(&path, language, Some(n))
                    .iter()
                    .filter_map(|p| p.file_name().map(|f| f.to_string_lossy().to_string()))
                    .collect();
                it.pics = picture_files(&path, language, Some(n));
            }
        }
    }
}

/// (name, id) of every Jellyfin library that can hold movies.
fn movie_libraries(jf: &Jellyfin) -> Vec<(String, String)> {
    let Ok(folders) = jf.get("/Library/VirtualFolders", &[]) else { return vec![] };
    let mut places: Vec<String> = folders.as_array().into_iter().flatten().flat_map(|f| f["Locations"].as_array().into_iter().flatten()).filter_map(|l| l.as_str().map(String::from)).collect();
    places.sort_by_key(|p| std::cmp::Reverse(p.len()));
    *LIBRARY_FOLDERS.lock() = places;
    let skip = ["tvshows", "music", "books", "photos", "musicvideos", "playlists", "livetv", "boxsets"];
    folders
        .as_array()
        .into_iter()
        .flatten()
        .filter(|f| f["ItemId"].is_string())
        .filter(|f| !skip.contains(&f["CollectionType"].as_str().unwrap_or("").to_lowercase().as_str()))
        .map(|f| (f["Name"].as_str().unwrap_or("?").to_string(), s(&f["ItemId"])))
        .collect()
}

/// library-report.json: what Jellyfin has vs what Captionarr loaded (counts and folder paths only).
fn write_report(jf: &Jellyfin, movies: &HashMap<String, Item>, episodes: &HashMap<String, Item>, per_lib: &[Value],
                unmapped: &HashMap<String, u64>, skipped: &[Value], user: Option<&str>) {
    let count = |t: &str| jf.count(&[("IncludeItemTypes", t.into()), ("Recursive", "true".into())]);
    let mut roots: HashMap<String, Value> = HashMap::new();
    for m in movies.values() {
        let root = unmapped_root(&m.jf_path);
        let r = roots.entry(root).or_insert_with(|| json!({"loaded": 0, "reachable": 0, "folder_missing": 0}));
        r["loaded"] = json!(r["loaded"].as_u64().unwrap_or(0) + 1);
        if m.path.is_some() {
            r["reachable"] = json!(r["reachable"].as_u64().unwrap_or(0) + 1);
        }
        if m.missing_on_disk {
            r["folder_missing"] = json!(r["folder_missing"].as_u64().unwrap_or(0) + 1);
        }
    }
    let report = json!({
        "time": chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string(),
        "read_as_user": user,
        "jellyfin_totals_api_key": {"Movie": count("Movie"), "Episode": count("Episode"), "BoxSet": count("BoxSet")},
        "captionarr_loaded": {"movies": movies.len(), "episodes": episodes.len()},
        "movie_libraries_loaded": per_lib,
        "movies_by_folder": roots,
        "unmapped_roots": unmapped,
        "skipped_examples": skipped,
        "path_map": config::get("path_map"),
    });
    let _ = paths::write_atomic(&paths::file("library-report.json"),
                                serde_json::to_string_pretty(&report).unwrap_or_default().as_bytes());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn languages_of_files() {
        let l = |n: &str| lang_of(n, "Movie (2001)");
        assert_eq!(l("Movie (2001).en.srt").as_deref(), Some("en"));
        assert_eq!(l("movie (2001).EN.sdh.srt").as_deref(), Some("en"));
        assert_eq!(l("Movie (2001).srt").as_deref(), Some(""));
        assert_eq!(l("Movie (2001).Some Title.en.srt").as_deref(), Some("en"));
        assert_eq!(l("Movie (2001).pt-br.srt").as_deref(), Some("pt-br"));
        assert_eq!(l("Movie (2001) Extended.en.srt"), None);
        // names whose lower case has another length must not trip it up
        assert_eq!(lang_of("İİİ.en.srt", "İİİ").as_deref(), Some("en"));
        assert_eq!(lang_of("S.W.A.T..en.srt", &stem_of("S.W.A.T..mkv")).as_deref(), Some("en"));
    }

    #[test]
    fn files_of_another_version_are_not_listed() {
        let dir = std::env::temp_dir().join(format!("captionarr-lib-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for n in ["Movie.mkv", "Movie.en.srt", "Movie.fr.srt", "Movie.Extended.mkv", "Movie.Extended.en.srt"] {
            std::fs::write(dir.join(n), "x").unwrap();
        }
        let names = |v: &str| item_files(&dir.join(v).to_string_lossy(), "en").iter().map(|f| s(&f["name"])).collect::<Vec<_>>();
        assert_eq!(names("Movie.mkv"), ["Movie.en.srt", "Movie.fr.srt"]);
        assert_eq!(names("Movie.Extended.mkv"), ["Movie.Extended.en.srt"]);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
