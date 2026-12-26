//! Holds heavy work while someone is watching something in Jellyfin, so playback never stutters.
//! Jellyfin's active sessions are checked every 20 seconds (setting: "pause_while_playing").
use parking_lot::Mutex;
use serde_json::{json, Value};
use std::time::{Duration, Instant};

use crate::config;
use crate::jellyfin::Jellyfin;

struct State {
    checked: Option<Instant>,
    playing: Vec<String>, // "Name on Living Room TV: Film"
}

static STATE: Mutex<State> = Mutex::new(State { checked: None, playing: Vec::new() });

/// "Run anyway": carry on even though someone is watching. Lasts until playback stops, so the next time
/// someone sits down to watch, the queue holds again.
static BYPASS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn set_bypass(on: bool) {
    BYPASS.store(on, std::sync::atomic::Ordering::Relaxed);
    tracing::info!("{}", if on { "running anyway while someone watches Jellyfin" } else { "holding again while someone watches Jellyfin" });
}

fn bypassed() -> bool {
    BYPASS.load(std::sync::atomic::Ordering::Relaxed)
}

fn enabled() -> bool {
    config::flag("pause_while_playing")
}

/// Who is watching what right now (asks Jellyfin at most every 20 s).
fn playing() -> Vec<String> {
    {
        let s = STATE.lock();
        if s.checked.map(|c| c.elapsed() < Duration::from_secs(20)).unwrap_or(false) {
            return s.playing.clone();
        }
    }
    let list = Jellyfin::new()
        .get("/Sessions", &[("ActiveWithinSeconds", "120".into())])
        .ok()
        .and_then(|v| v.as_array().cloned())
        .unwrap_or_default()
        .iter()
        .filter(|s| s["NowPlayingItem"].is_object() && s["PlayState"]["IsPaused"] != true)
        .map(|s| {
            let item = &s["NowPlayingItem"];
            let what = match item["SeriesName"].as_str() {
                Some(series) => format!("{series} – {}", item["Name"].as_str().unwrap_or("")),
                None => item["Name"].as_str().unwrap_or("something").to_string(),
            };
            format!("{} on {}: {what}", s["UserName"].as_str().unwrap_or("Someone"), s["DeviceName"].as_str().unwrap_or("a device"))
        })
        .collect::<Vec<_>>();
    let mut s = STATE.lock();
    // "Run anyway" lasts only through one stretch of watching: it ends when playback is seen to stop, or when
    // nobody checked for a while (then we can't tell whether it's still the same viewing)
    let gap = s.checked.map(|c| c.elapsed() > Duration::from_secs(60)).unwrap_or(true);
    if list.is_empty() || gap {
        BYPASS.store(false, std::sync::atomic::Ordering::Relaxed);
    }
    s.checked = Some(Instant::now());
    s.playing = list.clone();
    list
}

/// Called by the queue worker while idle: keeps watching Jellyfin while "Run anyway" is on, so it ends as
/// soon as playback stops even when the queue is empty.
pub fn tick() {
    if enabled() && bypassed() {
        playing();
    }
}

/// True when new heavy work should wait.
pub fn holding() -> bool {
    if !enabled() {
        return false;
    }
    !playing().is_empty() && !bypassed()
}

pub fn status() -> Value {
    if !enabled() {
        return Value::Null;
    }
    let s = STATE.lock();
    if s.playing.is_empty() { Value::Null } else { json!({"watching": s.playing, "bypass": bypassed()}) }
}

/// Wait (checking every 20 s) while someone is watching; says so once. False if the job was cancelled meanwhile.
pub fn wait_while_playing(say: &dyn Fn(String), cancelled: &dyn Fn() -> bool) -> bool {
    let mut told = false;
    while holding() {
        if !told {
            say(format!("Waiting — {} is playing in Jellyfin", playing().first().cloned().unwrap_or_default()));
            told = true;
        }
        for _ in 0..20 {
            if cancelled() {
                return false;
            }
            if bypassed() {
                break;
            }
            std::thread::sleep(Duration::from_secs(1));
        }
    }
    if told {
        say(if bypassed() { "Running anyway while someone watches".into() } else { "Playback stopped — carrying on".into() });
    }
    true
}
