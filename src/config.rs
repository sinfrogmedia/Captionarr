//! Settings: defaults, overridable by environment variables / `.env`, and by the Settings page
//! (saved to `settings.json` in the data folder; a value saved there wins).
use parking_lot::Mutex;
use serde_json::{Map, Value};
use std::time::{Duration, Instant};

use crate::paths;

/// key, environment variable, default
pub const FIELDS: &[(&str, &str, &str)] = &[
    ("jellyfin_url", "JELLYFIN_URL", "http://localhost:8096"),
    ("jellyfin_api_key", "JELLYFIN_API_KEY", ""),
    ("language", "SUB_LANGUAGE", "en"),
    ("opensubtitles_api_key", "OPENSUBTITLES_API_KEY", ""),
    ("opensubtitles_username", "OPENSUBTITLES_USERNAME", ""),
    ("opensubtitles_password", "OPENSUBTITLES_PASSWORD", ""),
    ("subdl_api_key", "SUBDL_API_KEY", ""),
    ("use_opensubtitles", "USE_OPENSUBTITLES", "1"),
    ("use_subdl", "USE_SUBDL", "1"),
    ("use_podnapisi", "USE_PODNAPISI", "1"),
    ("use_gestdown", "USE_GESTDOWN", "1"),
    ("use_wyzie", "USE_WYZIE", "1"),
    ("wyzie_api_key", "WYZIE_API_KEY", ""),
    ("use_yify", "USE_YIFY", "1"),
    ("use_subsource", "USE_SUBSOURCE", "1"),
    ("subsource_api_key", "SUBSOURCE_API_KEY", ""),
    ("skip_hearing_impaired", "SKIP_HEARING_IMPAIRED", "1"),
    ("max_offset_seconds", "MAX_OFFSET_SECONDS", "180"),
    ("refresh_jellyfin", "REFRESH_JELLYFIN", "1"),
    ("keep_backups", "KEEP_BACKUPS", "0"),
    ("extract_builtin", "EXTRACT_BUILTIN", "1"),
    ("deep_sync", "DEEP_SYNC", "1"),
    ("whisper_model", "WHISPER_MODEL", "base.en"),
    ("whisper_threads", "WHISPER_THREADS", "2"),
    ("whisper_gpu", "WHISPER_GPU", "1"),
    ("pause_while_playing", "PAUSE_WHILE_PLAYING", "0"),
    ("auto_queue_pictures", "AUTO_QUEUE_PICTURES", "1"),
    // Convert picture subtitles (Blu-ray) to text; a few unclear words are named, with more the picture one is kept
    ("ocr_pictures", "OCR_PICTURES", "1"),
    // new episodes and movies get a subtitle by themselves
    ("new_videos", "NEW_VIDEOS", "0"),
    // .ass subtitles become plain .srt after a sync, download or export (many TVs can't show .ass)
    ("ass_to_srt", "ASS_TO_SRT", "1"),
    // Only needed when Jellyfin sees the files under different paths than this computer does
    // (one mapping per line or ';'-separated: <path as Jellyfin sees it>=<path on this computer>).
    ("path_map", "PATH_MAP", ""),
    // ask GitHub twice a day whether there is a new version (it is only installed when you say so)
    ("check_updates", "CHECK_UPDATES", "1"),
    ("port", "CAPTIONARR_PORT", "5895"),
];
pub const SECRET_FIELDS: &[&str] =
    &["jellyfin_api_key", "opensubtitles_api_key", "opensubtitles_password", "subdl_api_key", "wyzie_api_key", "subsource_api_key"];

static CACHE: Mutex<Option<(Instant, Map<String, Value>)>> = Mutex::new(None);
static SAVE_LOCK: Mutex<()> = Mutex::new(());

/// Load `.env` files: next to the program first, then in the data folder (already-set variables win).
pub fn load_env() {
    for dir in [paths::exe_dir(), paths::data_dir().to_path_buf()] {
        // (Notepad likes to call it .env.txt)
        if let Some(p) = [".env", ".env.txt"].iter().map(|n| dir.join(n)).find(|p| p.is_file()) {
            load_env_file(&p);
        }
    }
}

/// Line by line, so a slip in one line doesn't cost the ones after it: a password with spaces and no quotes would
/// otherwise be left out without a word, and with it the sign-in.
fn load_env_file(p: &std::path::Path) {
    let text = std::fs::read(p).map(|b| crate::providers::to_utf8(&b)).unwrap_or_default();
    for line in text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')) {
        let read = dotenvy::from_read_iter(line.as_bytes()).next().and_then(|r| r.ok());
        let plain = || line.split_once('=').map(|(k, v)| (k.trim().trim_start_matches("export ").trim().to_string(), v.trim().trim_matches(['"', '\'']).to_string()));
        if let Some((k, v)) = read.or_else(plain).filter(|(k, _)| !k.is_empty()) {
            if std::env::var_os(&k).is_none() {
                std::env::set_var(k, v);
            }
        }
    }
}

fn settings_file() -> std::path::PathBuf {
    paths::file("settings.json")
}

fn load_file() -> Map<String, Value> {
    let Ok(b) = std::fs::read(settings_file()) else { return Map::new() };
    match serde_json::from_slice::<Value>(&b) {
        Ok(Value::Object(o)) => o,
        _ => {
            // damaged: keep a copy, or the next save would silently wipe every saved key
            let copy = paths::file("settings.damaged.json");
            if !copy.exists() {
                tracing::error!("settings.json is damaged — using the defaults; a copy is in {}", copy.display());
                let _ = std::fs::write(copy, &b);
            }
            Map::new()
        }
    }
}

fn env_or_default(env: &str, default: &str) -> String {
    std::env::var(env).unwrap_or_else(|_| default.to_string())
}

fn as_text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Bool(b) => if *b { "1".into() } else { "0".into() },
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

pub fn all() -> Map<String, Value> {
    if let Some((at, v)) = &*CACHE.lock() {
        if at.elapsed() < Duration::from_secs(2) {
            return v.clone();
        }
    }
    let saved = load_file();
    let mut out = Map::new();
    for (key, env, default) in FIELDS {
        let v = match saved.get(*key) {
            Some(v) if !as_text(v).is_empty() => as_text(v),
            _ => env_or_default(env, default),
        };
        out.insert(key.to_string(), Value::String(v));
    }
    #[cfg(test)]
    out.extend(FOR_TEST.lock().iter().map(|(k, v)| (k.clone(), Value::String(v.clone()))));
    *CACHE.lock() = Some((Instant::now(), out.clone()));
    out
}

#[cfg(test)]
static FOR_TEST: Mutex<Vec<(String, String)>> = Mutex::new(Vec::new());

#[cfg(test)]
pub fn set_for_test(values: Vec<(String, String)>) {
    *FOR_TEST.lock() = values;
    *CACHE.lock() = None;
}

pub fn get(key: &str) -> String {
    all().get(key).map(as_text).unwrap_or_default()
}

pub fn flag(key: &str) -> bool {
    matches!(get(key).trim().to_lowercase().as_str(), "1" | "true" | "yes" | "on")
}

pub fn language() -> String {
    let k = crate::library::lang_key(get("language").trim()); // "pt-BR" is Portuguese everywhere but on the subtitle sites
    if k.is_empty() { "en".into() } else { k }
}

/// The name a subtitle site has for the language that is looked for.
pub fn site_language(site: &str, language: &str) -> String {
    let set = get("language").trim().to_lowercase().replace('_', "-");
    match (site, language) {
        ("OpenSubtitles", "pt") => if set == "pt-br" { "pt-br" } else { "pt-pt" }.into(),
        ("OpenSubtitles", "zh") => if set == "zh-tw" { "zh-tw" } else { "zh-cn" }.into(),
        ("SubDL", "pt") if set == "pt-br" => "BR_PT".into(),
        ("SubDL", l) => l.to_uppercase(),
        ("YIFY", "pt") if set == "pt-br" => "brazilian portuguese".into(),
        ("SubSource", "pt") if set == "pt-br" => "brazilian_portuguese".into(),
        ("SubSource", l) => subsource_language(l).into(),
        (_, l) => l.into(),
    }
}

/// SubSource goes by the English name of a language, a few with a spelling of its own.
fn subsource_language(l: &str) -> &str {
    match l {
        "en" => "english", "es" => "spanish", "fr" => "french", "de" => "german", "it" => "italian", "pt" => "portuguese", "nl" => "dutch",
        "sv" => "swedish", "no" => "norwegian", "da" => "danish", "fi" => "finnish", "pl" => "polish", "ru" => "russian", "ja" => "japanese",
        "ko" => "korean", "zh" => "chinese_bg_code", "ar" => "arabic", "tr" => "turkish", "bg" => "bulgarian", "ca" => "catalan", "cs" => "czech",
        "el" => "greek", "et" => "estonian", "fa" => "farsi_persian", "he" => "hebrew", "hi" => "hindi", "hr" => "croatian", "hu" => "hungarian",
        "id" => "indonesian", "is" => "icelandic", "lt" => "lithuanian", "lv" => "latvian", "ms" => "malay", "ro" => "romanian", "sk" => "slovak",
        "sl" => "slovenian", "sr" => "serbian", "th" => "thai", "uk" => "ukrainian", "vi" => "vietnamese",
        other => other,
    }
}

/// A secret from the page that doesn't change the saved one: empty, or still the mask.
pub fn unchanged_secret(key: &str, val: &Value) -> bool {
    let text = as_text(val);
    SECRET_FIELDS.contains(&key) && (text.trim().is_empty() || text.starts_with("••"))
}

/// What's wrong with a value typed in Settings, in plain words.
fn problem(key: &str, text: &str) -> Option<String> {
    let t = text.trim();
    let number = |lo: u32, hi: u32| t.parse::<u32>().ok().filter(|n| (lo..=hi).contains(n)).is_some();
    match key {
        "max_offset_seconds" if !number(5, 3600) => Some("Max sync shift must be a whole number from 5 to 3600 seconds".into()),
        "whisper_threads" if !number(1, 64) => Some("CPU threads must be a whole number, 1 or more".into()),
        "port" if !number(1, 65535) => Some("The port must be a number from 1 to 65535".into()),
        "jellyfin_url" if t.contains(char::is_whitespace) || (t.contains("://") && !t.starts_with("http://") && !t.starts_with("https://")) =>
            Some("The Jellyfin address should look like http://192.168.1.10:8096".into()),
        "path_map" => t.split([';', '\n']).map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#'))
            .find(|l| l.rsplit_once('=').map(|(a, b)| a.trim().is_empty() || b.trim().is_empty()).unwrap_or(true))
            .map(|l| format!("This folder line needs a path on both sides of \"=\": {l}")),
        _ => None,
    }
}

/// Save settings from the page. A secret left blank stays as it was; keys listed in "_clear" are removed.
pub fn save(values: &Map<String, Value>) -> anyhow::Result<()> {
    if let Some(p) = values.iter().find_map(|(k, v)| problem(k, &as_text(v))) {
        anyhow::bail!("{p}");
    }
    let _g = SAVE_LOCK.lock();
    let mut saved = load_file();
    for key in values.get("_clear").and_then(|v| v.as_array()).into_iter().flatten().filter_map(|v| v.as_str()) {
        if let (true, Some((_, env, default))) = (SECRET_FIELDS.contains(&key), FIELDS.iter().find(|f| f.0 == key)) {
            // one from .env has to be overruled, one saved here just goes
            if env_or_default(env, default).is_empty() { saved.remove(key); } else { saved.insert(key.to_string(), Value::String(String::new())); }
        }
    }
    for (key, val) in values {
        let Some((_, env, default)) = FIELDS.iter().find(|f| f.0 == key) else { continue };
        if unchanged_secret(key, val) {
            continue;
        }
        let text = as_text(val).trim().to_string();
        if text == env_or_default(env, default) {
            saved.remove(key); // same as the default/.env: don't pin it
        } else {
            saved.insert(key.clone(), Value::String(text));
        }
    }
    paths::write_atomic(&settings_file(), serde_json::to_string_pretty(&Value::Object(saved))?.as_bytes())?;
    *CACHE.lock() = None;
    Ok(())
}

/// Settings for the page, secrets masked.
pub fn public() -> Map<String, Value> {
    let mut out = all();
    for key in SECRET_FIELDS {
        if let Some(Value::String(s)) = out.get(*key) {
            if !s.is_empty() {
                // the end of a long key helps to tell keys apart; nothing of a password is shown
                let n = s.chars().count();
                let tail: String = if *key == "opensubtitles_password" || n < 12 { String::new() } else { s.chars().skip(n - 2).collect() };
                out.insert(key.to_string(), Value::String(format!("••••{tail}")));
            }
        }
    }
    out
}

/// Parsed path map, longest source first; sources use forward slashes.
pub fn path_map() -> Vec<(String, String)> {
    let raw = get("path_map").replace('\r', "").replace(';', "\n");
    let mut pairs: Vec<(String, String)> = raw
        .lines()
        .filter_map(|l| {
            let l = l.trim();
            if l.is_empty() || l.starts_with('#') {
                return None;
            }
            let (src, dst) = l.rsplit_once('=')?;
            let src = src.trim().replace('\\', "/").trim_end_matches('/').to_string();
            let dst = dst.trim().trim_end_matches(['/', '\\']).to_string();
            (!src.is_empty() && !dst.is_empty()).then_some((src, dst))
        })
        .collect();
    pairs.sort_by_key(|p| std::cmp::Reverse(p.0.len()));
    pairs
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn blank_and_masked_secrets_stay() {
        for v in [json!(""), json!("  "), json!(null), json!("••••ab")] {
            assert!(unchanged_secret("subdl_api_key", &v), "{v}");
        }
        assert!(!unchanged_secret("subdl_api_key", &json!("newkey")));
        assert!(!unchanged_secret("language", &json!("")));
    }

    #[test]
    fn every_key_is_a_secret_and_has_a_card() {
        let page = include_str!("../ui/js/settings.js");
        for (k, _, _) in FIELDS.iter().filter(|f| f.0.ends_with("_api_key") || f.0.ends_with("_password")) {
            assert!(SECRET_FIELDS.contains(k), "{k}");
            assert!(page.matches(&format!("\"{k}\"")).count() >= 2, "{k} is missing on the settings page");
        }
        assert_eq!(site_language("SubSource", "en"), "english");
    }

    #[test]
    fn typing_mistakes_are_caught() {
        assert!(problem("max_offset_seconds", "3 min").is_some());
        assert!(problem("max_offset_seconds", "180").is_none());
        assert!(problem("whisper_threads", "0").is_some());
        assert!(problem("jellyfin_url", "htp://x").is_some());
        assert!(problem("jellyfin_url", "192.168.1.20:8096").is_none());
        assert!(problem("path_map", "J:/a=/media/a;K:/b").is_some());
        assert!(problem("path_map", "J:/a=/media/a;K:/b=/media/b;").is_none());
    }
}
