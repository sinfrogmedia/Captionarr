//! The queue: one video at a time, in order, with live progress.
//!
//! * The order and the waiting jobs are saved (jobs.json), so a restart picks up where it left off.
//! * Pause holds the queue after the current job; the running job can be cancelled, which stops its programs.
//! * Finished jobs are kept; "Clear" keeps the failed ones and those needing a look, and can be taken back.
//! * "Do next" moves a waiting job to the front; failed jobs can be retried.
//! * While someone is watching something in Jellyfin, no new job starts (see playback.rs).
use parking_lot::Mutex;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::LazyLock;
use std::time::{Duration, Instant};

use crate::history::{Entry, HISTORY};
use crate::jellyfin::Jellyfin;
use crate::library::{self, Item, LIBRARY};
use crate::probe::PROBES;
use crate::providers::{self, Query};
use crate::stats::STATS;
use crate::{config, paths, playback, strip, sync, tools};

pub mod pictures;
pub mod tosrt;
pub mod undo;

const KEEP_FINISHED: usize = 3000;
pub const MODES: &[&str] = &["auto", "find", "sync", "strip", "deep", "undo", "convert", "another", "langs"];
const TRIES: usize = 3;

pub struct Jobs {
    inner: Mutex<Inner>,
    /// set to stop the running job
    cancel: AtomicBool,
}

struct Inner {
    jobs: Vec<Value>, // oldest first; waiting jobs run in order of their "seq"
    batch_total: u64,
    batch_done: u64,
    paused: bool,
    next_seq: i64,
    running: Option<String>,
    /// something changed that has to be saved (the saver thread does it, a moment later)
    dirty: bool,
    /// goes up with every change of the lists, so the page can skip what it already has
    rev: u64,
}

/// Write a file so that neither a crash nor a power cut can lose it: the data is on the disk before it takes the
/// file's place, and the version before stays as `<name>.bak`.
pub fn write_safely(path: &Path, data: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let with = |ext: &str| PathBuf::from(format!("{}.{ext}", path.to_string_lossy()));
    let new = with("new");
    let mut f = std::fs::File::create(&new)?;
    f.write_all(data)?;
    f.sync_all()?;
    drop(f);
    if path.exists() {
        std::fs::rename(path, with("bak"))?;
    }
    std::fs::rename(&new, path)
}

/// Read what write_safely wrote: the file, or the version before it if the file is missing or damaged.
pub fn read_safely<T: serde::de::DeserializeOwned>(path: &Path) -> Option<T> {
    let bak = PathBuf::from(format!("{}.bak", path.to_string_lossy()));
    for p in [path, &bak] {
        let Ok(b) = std::fs::read(p) else { continue };
        match serde_json::from_slice(&b) {
            Ok(v) => return Some(v),
            Err(e) => {
                tracing::error!("{} is damaged ({e}) — kept as .damaged, using the version before it", p.display());
                let _ = std::fs::copy(p, format!("{}.damaged", p.to_string_lossy()));
            }
        }
    }
    None
}

/// The drive the queue is waiting for ("J:"), "" when it isn't.
static AWAY: Mutex<String> = Mutex::new(String::new());

/// The name of the drive a file is on, when that drive isn't there right now. Asked at most every 10 seconds each.
fn drive_away(path: &str) -> Option<String> {
    if Path::new(path).exists() {
        return None; // (some shares can't be listed, though their folders can be opened)
    }
    static KNOWN: LazyLock<Mutex<std::collections::HashMap<PathBuf, (Instant, bool)>>> = LazyLock::new(Default::default);
    let root: PathBuf = if cfg!(windows) {
        let mut c = Path::new(path).components();
        let mut r = PathBuf::from(c.next()?.as_os_str());
        r.push(std::path::MAIN_SEPARATOR_STR);
        r
    } else {
        Path::new(path).ancestors().skip(1).take(3).last()?.to_path_buf() // no drives here: the show's folder will do
    };
    let there = {
        let mut k = KNOWN.lock();
        match k.get(&root) {
            Some((t, there)) if t.elapsed() < Duration::from_secs(10) => *there,
            _ => {
                let there = std::fs::read_dir(&root).map(|mut d| d.next().is_some()).unwrap_or(false); // empty: nothing is mounted
                k.insert(root.clone(), (Instant::now(), there));
                there
            }
        }
    };
    (!there).then(|| root.to_string_lossy().trim_end_matches(['\\', '/']).to_string())
}

static LEAVING: AtomicBool = AtomicBool::new(false);

/// Before the program closes: everything is saved, and nothing a job started keeps running (or writing) without it.
/// The running job stays "running" in the file, so it starts over next time.
pub fn wind_down() {
    JOBS.flush();
    LEAVING.store(true, Ordering::SeqCst);
    tools::STOPPING.store(true, Ordering::SeqCst);
    tools::kill_tracked();
}

/// Temp files next to videos, on record before they are made so a restart can remove them.
static TMPS: Mutex<Vec<String>> = Mutex::new(Vec::new());

fn save_tmps(list: &[String]) {
    let _ = paths::write_atomic(&paths::file("tmp-files.json"), &serde_json::to_vec(list).unwrap_or_default());
}

/// True when it's gone (or never was one of ours). A drive that isn't there keeps its file on record.
fn remove_tmp(t: &str) -> bool {
    let p = Path::new(t);
    if !p.file_name().map(|f| f.to_string_lossy().starts_with(".captionarr-tmp")).unwrap_or(false) {
        return true;
    }
    match std::fs::remove_file(p) {
        Ok(()) => true,
        // (the app's own work folder comes and goes: what isn't in there any more is gone)
        Err(e) => e.kind() == std::io::ErrorKind::NotFound && (p.starts_with(paths::file("work")) || p.parent().map(|d| d.is_dir()).unwrap_or(true)),
    }
}

pub static JOBS: LazyLock<Jobs> = LazyLock::new(|| {
    let saved: Value = read_safely(&paths::file("jobs.json")).unwrap_or(Value::Null);
    for t in std::fs::read(paths::file("tmp-files.json")).ok().and_then(|b| serde_json::from_slice::<Vec<String>>(&b).ok()).unwrap_or_default() {
        if !remove_tmp(&t) {
            TMPS.lock().push(t); // tried again after the next job
        }
    }
    let _ = std::fs::remove_dir_all(paths::file("work")); // half-done downloads of a job that was cut off
    // older versions saved a plain list
    let (mut jobs, paused, batch_total, batch_done) = match saved {
        Value::Array(a) => (a, false, 0, 0),
        Value::Object(o) => (
            o.get("jobs").and_then(|v| v.as_array()).cloned().unwrap_or_default(),
            o.get("paused").and_then(|v| v.as_bool()).unwrap_or(false),
            o.get("batch_total").and_then(|v| v.as_u64()).unwrap_or(0),
            o.get("batch_done").and_then(|v| v.as_u64()).unwrap_or(0),
        ),
        _ => (vec![], false, 0, 0),
    };
    let mut seq = 0i64;
    for j in jobs.iter_mut() {
        // a job that was running when the app stopped goes back to the front of the queue, its temp files removed
        if j["status"] == "running" {
            j["status"] = json!("queued");
            j["stage"] = json!("Waiting");
            j["progress"] = json!(0);
            j["message"] = json!("Waiting in queue (restarted)");
            j["seq"] = json!(-1_000_000);
        }
        for t in j["tmps"].as_array().cloned().unwrap_or_default() {
            if let Some(t) = t.as_str() {
                remove_tmp(t);
            }
        }
        if let Some(o) = j.as_object_mut() {
            o.remove("tmps");
            o.retain(|k, _| !k.starts_with('_'));
        }
        if j["seq"].is_null() {
            seq += 1;
            j["seq"] = json!(seq);
        }
        seq = seq.max(j["seq"].as_i64().unwrap_or(0));
    }
    let waiting = jobs.iter().filter(|j| j["status"] == "queued").count() as u64;
    let batch_total = if waiting == 0 { 0 } else { batch_total.max(batch_done + waiting) };
    Jobs {
        inner: Mutex::new(Inner { jobs, batch_total, batch_done, paused, next_seq: seq + 1, running: None, dirty: false, rev: 1 }),
        cancel: AtomicBool::new(false),
    }
});

fn active(j: &Value) -> bool {
    matches!(j["status"].as_str(), Some("queued" | "running"))
}

/// Finished jobs worth keeping when the list is cleared.
fn keep_on_clear(j: &Value) -> bool {
    j["status"] == "failed" || needs_look(j)
}

/// A finished job that should be checked by a person (outcome.rs decides, the same way as for the library).
fn needs_look(j: &Value) -> bool {
    j["status"] == "done" && crate::outcome::state_of_job(j) == crate::outcome::State::Look
}

/// The finished list's filters.
/// Found nothing while a site was over its limit: not a failure yet, it gets another turn by itself.
pub fn tries_again(j: &Value) -> bool {
    j["status"] == "failed" && j["again_at"].is_i64()
}

fn in_filter(j: &Value, filter: &str) -> bool {
    match filter {
        "done" => j["status"] == "done" && !needs_look(j),
        "warn" => needs_look(j),
        "failed" => j["status"] == "failed" && !tries_again(j),
        "later" => tries_again(j),
        "cancelled" => j["status"] == "cancelled",
        _ => true,
    }
}

/// Seconds a job of this kind takes: the average so far, or a guess before there is any.
fn guess(avg: &HashMap<String, f64>, mode: &str) -> f64 {
    avg.get(mode).copied().unwrap_or(match mode { "deep" => 240.0, "strip" | "langs" => 120.0, "auto" | "another" => 40.0, _ => 20.0 })
}

fn now_hms() -> String {
    chrono::Local::now().format("%m-%d %H:%M:%S").to_string()
}

/// The group a job belongs to in the queue: its show, or the item itself (movies).
fn group_key(j: &Value) -> String {
    j["series_id"].as_str().filter(|s| !s.is_empty()).map(String::from).unwrap_or_else(|| format!("item:{}", j["id"].as_str().unwrap_or("")))
}

static SEASON_RE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| regex::Regex::new(r"\bS(\d{1,3})E\d").unwrap());

/// Season number of an episode job (from "Show S02E05 – …"); None for movies.
fn season_of(j: &Value) -> Option<i64> {
    if j["series"].as_str().unwrap_or("").is_empty() {
        return None;
    }
    SEASON_RE.captures(j["title"].as_str().unwrap_or("")).and_then(|c| c[1].parse().ok()).or(Some(0))
}

/// Which waiting jobs a bulk action covers: every one, or picked jobs, whole shows and whole seasons.
pub struct Pick {
    pub all: bool,
    pub ids: std::collections::HashSet<String>,
    pub groups: std::collections::HashSet<String>,
    pub seasons: std::collections::HashSet<(String, i64)>,
}

impl Pick {
    fn covers(&self, j: &Value) -> bool {
        if self.all || self.ids.contains(j["id"].as_str().unwrap_or("")) {
            return true;
        }
        let g = group_key(j);
        self.groups.contains(&g) || season_of(j).map(|s| self.seasons.contains(&(g, s))).unwrap_or(false)
    }
}

/// A job as the page lists it (no log, no internal fields).
fn brief(j: &Value) -> Value {
    json!({"id": j["id"], "item_id": j["item_id"], "series_id": j["series_id"], "series": j["series"], "title": j["title"], "held": j["held"],
           "mode": j["mode"], "status": j["status"], "stage": j["stage"], "progress": j["progress"], "message": j["message"],
           "warn": j["warn"], "seconds": j["seconds"], "created": j["created"], "finished": j["finished"], "again_at": j["again_at"]})
}

fn full(j: &Value) -> Value {
    let mut j = j.clone();
    if let Some(o) = j.as_object_mut() {
        o.retain(|k, _| !k.starts_with('_') && k != "tmps");
    }
    j
}

impl Jobs {
    pub fn start_worker(&'static self) {
        std::thread::spawn(undo::prune);
        // the queue can be many MB: saved by its own thread, at most every second or so, off everyone's way
        std::thread::spawn(move || loop {
            let t = Instant::now();
            self.flush();
            std::thread::sleep((t.elapsed() * 10).clamp(Duration::from_secs(1), Duration::from_secs(15)));
        });
        std::thread::spawn(move || loop {
            std::thread::sleep(Duration::from_secs(60));
            if LIBRARY.loaded() {
                self.try_again();
            }
        });
        std::thread::spawn(move || loop {
            if let Some(id) = self.next_runnable() {
                self.work(&id);
                // a short breather between jobs
                std::thread::sleep(Duration::from_millis(500));
            } else {
                playback::tick();
                std::thread::sleep(Duration::from_millis(700));
            }
        });
    }

    /// The first waiting job, unless the queue is paused, the library isn't loaded yet or someone is watching Jellyfin.
    fn next_runnable(&self) -> Option<String> {
        if !LIBRARY.loaded() {
            return None; // just started: every job would fail with "no longer in the library"
        }
        let g = self.inner.lock();
        if g.paused || g.running.is_some() {
            return None;
        }
        let mut waiting: Vec<(i64, String, String)> = g.jobs.iter().filter(|j| j["status"] == "queued" && j["held"] != true)
            .map(|j| (j["seq"].as_i64().unwrap_or(0), j["id"].as_str().unwrap_or("").to_string(), j["item_id"].as_str().unwrap_or("").to_string())).collect();
        drop(g);
        waiting.sort();
        // a drive that was unplugged: its videos wait, instead of failing one after the other
        let mut away = String::new();
        let first = waiting.into_iter().find(|(_, _, item)| match LIBRARY.path_of(item).and_then(|p| drive_away(&p)) {
            Some(d) => { away = d; false }
            None => true,
        });
        *AWAY.lock() = if first.is_none() { away } else { String::new() };
        let (_, id, _) = first?;
        if playback::holding() {
            return None;
        }
        Some(id)
    }

    /// Note that the lists changed; the saver thread writes them out.
    fn save(inner: &mut Inner) {
        // keep every waiting job; trim the oldest finished ones, those that went well first
        let finished = inner.jobs.iter().filter(|j| !active(j)).count();
        if finished > KEEP_FINISHED {
            let mut extra = finished - KEEP_FINISHED;
            for good in [true, false] {
                inner.jobs.retain(|j| {
                    let drop = extra > 0 && !active(j) && keep_on_clear(j) != good;
                    extra -= drop as usize;
                    !drop
                });
            }
        }
        inner.dirty = true;
        inner.rev += 1;
    }

    /// Write the lists to disk now, if they changed.
    pub fn flush(&self) {
        if LEAVING.load(Ordering::SeqCst) {
            return; // what happens to the running job from here on isn't its result
        }
        static WRITING: Mutex<()> = Mutex::new(());
        let _one = WRITING.lock();
        HISTORY.flush();
        let data = {
            let mut g = self.inner.lock();
            if !g.dirty {
                return;
            }
            g.dirty = false;
            #[derive(serde::Serialize)]
            struct Saved<'a> {
                jobs: &'a [Value],
                paused: bool,
                batch_total: u64,
                batch_done: u64,
            }
            serde_json::to_vec(&Saved { jobs: &g.jobs, paused: g.paused, batch_total: g.batch_total, batch_done: g.batch_done }).unwrap_or_default()
        };
        if let Err(e) = write_safely(&paths::file("jobs.json"), &data) {
            tracing::error!("couldn't save the queue: {e}");
            self.inner.lock().dirty = true;
        }
    }

    pub fn title(it: &Item) -> String {
        if it.kind == "episode" {
            format!("{} S{:02}E{:02} – {}", it.series_title, it.season, it.episode, it.title)
        } else if it.year > 0 {
            format!("{} ({})", it.title, it.year)
        } else {
            it.title.clone()
        }
    }

    pub fn add(&self, ids: &[String], mode: &str) -> usize {
        self.add_with(ids, mode, &Value::Null)
    }

    /// `opts`: what else the job needs to know ("langs": which languages to take out).
    pub fn add_with(&self, ids: &[String], mode: &str, opts: &Value) -> usize {
        let items: Vec<Item> = LIBRARY.expand(ids).iter().filter_map(|id| LIBRARY.get(id)).collect();
        let mut g = self.inner.lock();
        if !g.jobs.iter().any(active) {
            g.batch_total = 0;
            g.batch_done = 0;
        }
        // one job per video, except that something can wait behind an undo (put it back, then do it again)
        let mut busy: std::collections::HashSet<String> = g.jobs.iter().filter(|j| active(j) && (mode == "undo" || j["mode"] != "undo"))
            .filter_map(|j| j["item_id"].as_str().map(String::from)).collect();
        let (mut added, mut joined) = (0, 0);
        for it in items {
            let id = it.id.clone();
            if busy.contains(&id) {
                // languages picked again for a video whose turn hasn't come yet. The box shows what was picked before, so
                // what it says now is the whole choice
                if mode == "langs" {
                    if let Some(j) = g.jobs.iter_mut().find(|j| j["item_id"] == id && j["status"] == "queued" && j["mode"] == "langs") {
                        j["opts"] = opts.clone();
                        added += 1;
                        joined += 1;
                    }
                }
                continue;
            }
            if it.path.is_none() {
                continue; // no reachable file (e.g. part of a selected show)
            }
            let mut b = [0u8; 5];
            rand::RngCore::fill_bytes(&mut rand::rng(), &mut b);
            let seq = g.next_seq;
            g.next_seq += 1;
            g.jobs.push(json!({
                "id": crate::auth::hex(&b), "item_id": id, "series_id": it.series_id,
                "series": if it.kind == "episode" { it.series_title.clone() } else { String::new() },
                "title": Self::title(&it), "mode": mode, "opts": opts, "status": "queued", "stage": "Waiting", "progress": 0,
                "message": "Waiting in queue", "log": [], "created": now_hms(), "finished": null, "seq": seq,
            }));
            busy.insert(id);
            added += 1;
        }
        g.batch_total += (added - joined) as u64;
        Self::save(&mut g);
        added
    }

    /// Add jobs that wait "on hold" until released (found automatically): (item id, mode). Items already in the
    /// queue are skipped. Returns how many were added.
    pub fn add_held(&self, items: &[(String, &str)]) -> usize {
        self.add_offers(items, "Found automatically: only a picture subtitle — on hold until you start it")
    }

    pub fn add_offers(&self, items: &[(String, &str)], why: &str) -> usize {
        let items: Vec<(Item, &str)> = items.iter().filter_map(|(id, mode)| Some((LIBRARY.get(id)?, *mode))).collect();
        let busy = self.busy_items();
        let mut g = self.inner.lock();
        let mut added = 0;
        for (it, mode) in items {
            let id = it.id.clone();
            if busy.contains(&id) {
                continue;
            }
            let mut b = [0u8; 5];
            rand::RngCore::fill_bytes(&mut rand::rng(), &mut b);
            let seq = g.next_seq;
            g.next_seq += 1;
            g.jobs.push(json!({
                "id": crate::auth::hex(&b), "item_id": id, "series_id": it.series_id,
                "series": if it.kind == "episode" { it.series_title.clone() } else { String::new() },
                "title": Self::title(&it), "mode": mode, "status": "queued", "held": true, "auto": true, "stage": "On hold", "progress": 0,
                "message": why, "log": [],
                "created": now_hms(), "finished": null, "seq": seq,
            }));
            added += 1;
        }
        if added > 0 {
            Self::save(&mut g);
        }
        added
    }

    /// Start the jobs on hold (all, or the picked ones).
    pub fn release(&self, pick: Option<&Pick>) -> usize {
        let mut g = self.inner.lock();
        if !g.jobs.iter().any(|j| active(j) && j["held"] != true) {
            g.batch_total = 0;
            g.batch_done = 0;
        }
        let mut n = 0;
        for j in g.jobs.iter_mut().filter(|j| j["status"] == "queued" && j["held"] == true) {
            if pick.map(|p| p.covers(j)).unwrap_or(true) {
                j["held"] = json!(false);
                j["stage"] = json!("Waiting");
                j["message"] = json!("Waiting in queue");
                n += 1;
            }
        }
        g.batch_total += n as u64;
        Self::save(&mut g);
        n
    }

    pub fn cancel_waiting(&self) -> usize {
        let mut g = self.inner.lock();
        let mut n = 0;
        for j in g.jobs.iter_mut().filter(|j| j["status"] == "queued") {
            j["status"] = json!("cancelled");
            j["message"] = json!("Cancelled");
            j["stage"] = json!("Cancelled");
            j["finished"] = json!(now_hms());
            n += 1;
        }
        g.batch_total = g.batch_done.max(g.batch_total.saturating_sub(n));
        Self::save(&mut g);
        n as usize
    }

    /// Clear the finished list, except the failed jobs and those needing a look.
    pub fn clear_finished(&self) -> usize {
        self.clear("ok")
    }

    /// Clear finished jobs: "ok" (all but failed ones and those needing a look), "all", or one of "done", "warn",
    /// "failed", "cancelled". What was cleared last is kept in jobs-cleared.json.
    pub fn clear(&self, which: &str) -> usize {
        let mut g = self.inner.lock();
        let (gone, kept): (Vec<Value>, Vec<Value>) = std::mem::take(&mut g.jobs).into_iter().partition(|j| {
            !active(j) && if which == "ok" { !keep_on_clear(j) } else { in_filter(j, which) }
        });
        g.jobs = kept;
        if !gone.is_empty() {
            let _ = paths::write_atomic(&paths::file("jobs-cleared.json"), &serde_json::to_vec(&gone).unwrap_or_default());
            Self::save(&mut g);
        }
        gone.len()
    }

    /// The Finished list: "retry" queues the picked jobs again (they leave the list once they're waiting), anything
    /// else takes them off the list. Only jobs under `filter` are touched, so "all" means all that are shown.
    pub fn finished(&self, action: &str, pick: &Pick, filter: &str) -> usize {
        let hit = |j: &Value| !active(j) && in_filter(j, filter) && pick.covers(j);
        if action != "retry" {
            let mut g = self.inner.lock();
            let before = g.jobs.len();
            g.jobs.retain(|j| !hit(j));
            let n = before - g.jobs.len();
            if n > 0 {
                Self::save(&mut g);
            }
            return n;
        }
        let todo: Vec<(String, String, (String, Value))> = {
            let g = self.inner.lock();
            g.jobs.iter().filter(|j| hit(j))
                .filter_map(|j| Some((j["id"].as_str()?.to_string(), j["item_id"].as_str()?.to_string(), (j["mode"].as_str()?.to_string(), j["opts"].clone()))))
                .collect()
        };
        let mut by_mode: Vec<((String, Value), Vec<String>)> = vec![]; // in the order of the list
        for (_, item, mode) in &todo {
            match by_mode.iter_mut().find(|m| m.0 == *mode) {
                Some(m) => m.1.push(item.clone()),
                None => by_mode.push((mode.clone(), vec![item.clone()])),
            }
        }
        let n = by_mode.iter().map(|((mode, opts), items)| self.add_with(items, mode, opts)).sum();
        let mut g = self.inner.lock();
        // only those that really wait again: something else can be waiting for the same video
        let waiting: std::collections::HashSet<(String, String)> = g.jobs.iter().filter(|j| active(j))
            .map(|j| (j["item_id"].as_str().unwrap_or("").to_string(), j["mode"].as_str().unwrap_or("").to_string())).collect();
        let gone: std::collections::HashSet<&str> = todo.iter().filter(|t| waiting.contains(&(t.1.clone(), t.2 .0.clone()))).map(|t| t.0.as_str()).collect();
        g.jobs.retain(|j| !gone.contains(j["id"].as_str().unwrap_or("")));
        Self::save(&mut g);
        n
    }

    pub fn set_paused(&self, p: bool) {
        let mut g = self.inner.lock();
        g.paused = p;
        Self::save(&mut g);
    }

    /// Someone pressed "Try again": a few of them go to the front, or the answer would come after everything that waits.
    pub fn again(&self, add: impl FnOnce() -> usize) -> usize {
        let from = self.inner.lock().next_seq;
        let n = add();
        if n == 0 || n > FEW {
            return n;
        }
        let mut g = self.inner.lock();
        let first = g.jobs.iter().filter(|j| j["status"] == "queued").filter_map(|j| j["seq"].as_i64()).min().unwrap_or(0);
        for j in g.jobs.iter_mut().filter(|j| j["status"] == "queued") {
            let seq = j["seq"].as_i64().unwrap_or(0);
            if seq >= from {
                j["seq"] = json!(first - n as i64 + (seq - from)); // in the order they were
            }
        }
        Self::save(&mut g);
        n
    }

    /// Move a waiting job to the front.
    pub fn do_next(&self, id: &str) -> bool {
        let mut g = self.inner.lock();
        let first = g.jobs.iter().filter(|j| j["status"] == "queued").filter_map(|j| j["seq"].as_i64()).min().unwrap_or(0);
        let Some(j) = g.jobs.iter_mut().find(|j| j["id"] == id && j["status"] == "queued") else { return false };
        j["seq"] = json!(first - 1);
        if j["held"] == true {
            j["held"] = json!(false);
            j["stage"] = json!("Waiting");
            j["message"] = json!("Waiting in queue");
            g.batch_total += 1;
        }
        Self::save(&mut g);
        true
    }

    /// "next": move the picked waiting jobs to the front (keeping their order); "hold": keep them waiting until released;
    /// "remove": take them off the queue.
    pub fn bulk(&self, action: &str, pick: &Pick) -> usize {
        let mut g = self.inner.lock();
        let mut hit: Vec<(i64, usize)> = g.jobs.iter().enumerate()
            .filter(|(_, j)| j["status"] == "queued" && pick.covers(j))
            .map(|(i, j)| (j["seq"].as_i64().unwrap_or(0), i))
            .collect();
        let n = hit.len();
        if n == 0 {
            return 0;
        }
        match action {
            "next" => {
                hit.sort();
                let first = g.jobs.iter().filter(|j| j["status"] == "queued").filter_map(|j| j["seq"].as_i64()).min().unwrap_or(0);
                let mut freed = 0u64;
                for (k, (_, i)) in hit.iter().enumerate() {
                    g.jobs[*i]["seq"] = json!(first - n as i64 + k as i64);
                    if g.jobs[*i]["held"] == true {
                        g.jobs[*i]["held"] = json!(false);
                        g.jobs[*i]["stage"] = json!("Waiting");
                        g.jobs[*i]["message"] = json!("Waiting in queue");
                        freed += 1;
                    }
                }
                g.batch_total += freed;
            }
            "hold" => {
                let mut held = 0u64;
                for (_, i) in &hit {
                    let j = &mut g.jobs[*i];
                    if j["held"] != true {
                        j["held"] = json!(true);
                        j["stage"] = json!("On hold");
                        j["message"] = json!("On hold until you start it");
                        held += 1;
                    }
                }
                g.batch_total = g.batch_done.max(g.batch_total.saturating_sub(held));
            }
            _ => {
                let gone: std::collections::HashSet<usize> = hit.iter().map(|x| x.1).collect();
                let n = hit.iter().filter(|x| g.jobs[x.1]["held"] != true).count();
                let mut i = 0;
                g.jobs.retain(|_| {
                    let keep = !gone.contains(&i);
                    i += 1;
                    keep
                });
                g.batch_total = g.batch_done.max(g.batch_total.saturating_sub(n as u64));
            }
        }
        Self::save(&mut g);
        n
    }

    /// The languages picked before for videos that still wait for that: how many videos, and everything picked.
    pub fn waiting_languages(&self, ids: &std::collections::HashSet<String>) -> Value {
        let g = self.inner.lock();
        let (mut n, mut out) = (0, json!({"audio": [], "subtitles": [], "first": ""}));
        for j in g.jobs.iter().filter(|j| j["status"] == "queued" && j["mode"] == "langs" && ids.contains(j["item_id"].as_str().unwrap_or(""))) {
            n += 1;
            for k in ["audio", "subtitles"] {
                for l in j["opts"][k].as_array().into_iter().flatten().filter_map(|l| l.as_str()) {
                    let l = Some(library::lang_key(l)).filter(|x| !x.is_empty()).unwrap_or_else(|| "und".into());
                    if !out[k].as_array().map(|a| a.iter().any(|x| x == l.as_str())).unwrap_or(true) {
                        out[k].as_array_mut().unwrap().push(json!(l));
                    }
                }
            }
            if j["opts"]["first"].as_str().map(|f| !f.is_empty()).unwrap_or(false) {
                out["first"] = j["opts"]["first"].clone();
            }
        }
        out["videos"] = json!(n);
        out
    }

    /// Take jobs that the app itself put on hold off the queue: something else was asked for these videos.
    pub fn drop_offers(&self, items: &std::collections::HashSet<String>) {
        let mut g = self.inner.lock();
        let before = g.jobs.len();
        g.jobs.retain(|j| !(j["status"] == "queued" && j["held"] == true && items.contains(j["item_id"].as_str().unwrap_or(""))
            && (j["auto"] == true || j["message"].as_str().unwrap_or("").starts_with("Found automatically"))));
        if g.jobs.len() != before {
            Self::save(&mut g);
        }
    }

    /// The id of the job that waits for a video.
    pub fn waiting_for(&self, item_id: &str) -> Option<String> {
        self.inner.lock().jobs.iter().find(|j| j["item_id"] == item_id && j["status"] == "queued")?["id"].as_str().map(String::from)
    }

    /// Take a waiting job off the queue without a trace (the answer that asked for it was taken back). False when it
    /// isn't waiting any more.
    pub fn take_out(&self, job_id: &str) -> bool {
        let mut g = self.inner.lock();
        let Some(i) = g.jobs.iter().position(|j| j["id"] == job_id && j["status"] == "queued") else { return false };
        if g.jobs.remove(i)["held"] != true {
            g.batch_total = g.batch_done.max(g.batch_total.saturating_sub(1));
        }
        Self::save(&mut g);
        true
    }

    /// Remove a waiting job, or stop the running one.
    pub fn cancel_job(&self, id: &str) -> bool {
        let mut g = self.inner.lock();
        if g.running.as_deref() == Some(id) {
            self.cancel.store(true, Ordering::SeqCst); // while the lock is held: the job can't end and the next begin
            tools::STOPPING.store(true, Ordering::SeqCst);
            drop(g);
            tools::kill_tracked();
            return true;
        }
        let Some(j) = g.jobs.iter_mut().find(|j| j["id"] == id && j["status"] == "queued") else { return false };
        j["status"] = json!("cancelled");
        j["stage"] = json!("Cancelled");
        j["message"] = json!("Removed from the queue");
        j["finished"] = json!(now_hms());
        g.batch_total = g.batch_total.saturating_sub(1).max(g.batch_done);
        Self::save(&mut g);
        true
    }

    /// Queue failed (or cancelled) jobs again, at the end. None = all failed ones.
    pub fn retry(&self, id: Option<&str>) -> usize {
        let todo: Vec<(String, (String, Value))> = {
            let g = self.inner.lock();
            g.jobs
                .iter()
                .filter(|j| match id {
                    Some(id) => j["id"] == id && !active(j),
                    None => j["status"] == "failed" && !tries_again(j),
                })
                .filter_map(|j| Some((j["item_id"].as_str()?.to_string(), (j["mode"].as_str()?.to_string(), j["opts"].clone()))))
                .collect()
        };
        let mut by_mode: Vec<((String, Value), Vec<String>)> = vec![];
        for (item, mode) in todo {
            match by_mode.iter_mut().find(|m| m.0 == mode) {
                Some(m) => m.1.push(item),
                None => by_mode.push((mode, vec![item])),
            }
        }
        let mut n = 0;
        for ((mode, opts), items) in by_mode {
            n += self.add_with(&items, &mode, &opts);
        }
        if n > 0 {
            // what was retried leaves the finished list
            let mut g = self.inner.lock();
            let retried: std::collections::HashSet<String> =
                g.jobs.iter().filter(|j| j["status"] == "queued").filter_map(|j| j["item_id"].as_str().map(String::from)).collect();
            g.jobs.retain(|j| !((if id.is_some() { id == j["id"].as_str() && !active(j) } else { j["status"] == "failed" && !tries_again(j) }) && j["item_id"].as_str().map(|i| retried.contains(i)).unwrap_or(false)));
            Self::save(&mut g);
        }
        n
    }

    /// Jobs that found nothing while a site was over its limit: start them again when their time has come.
    fn try_again(&self) {
        let now = chrono::Utc::now().timestamp();
        let due: Vec<(String, String, i64)> = self.inner.lock().jobs.iter()
            .filter(|j| j["status"] == "failed" && j["again_at"].as_i64().map(|t| t <= now).unwrap_or(false))
            .map(|j| (j["id"].as_str().unwrap_or("").into(), j["item_id"].as_str().unwrap_or("").into(), j["again"].as_i64().unwrap_or(0))).collect();
        for (id, item, tried) in due {
            if self.retry(Some(&id)) > 0 {
                if let Some(j) = self.inner.lock().jobs.iter_mut().find(|j| j["item_id"] == item.as_str() && j["status"] == "queued") {
                    j["again"] = json!(tried + 1);
                }
                tracing::info!("trying again: {item}");
            } else {
                // no longer there, or something else is being done with it: it has had its turn
                self.with_job(&id, |j| j["again_at"] = Value::Null);
            }
        }
    }

    /// A subtitle came in that isn't what is said in `it`: is it what is said in another episode of the show, one that
    /// found nothing? Then that one gets another turn.
    fn look_again(&self, it: &Item) {
        let failed: Vec<(String, String)> = self.inner.lock().jobs.iter()
            .filter(|j| j["status"] == "failed" && j["series_id"] == it.series_id.as_str() && j["item_id"] != it.id.as_str() && matches!(j["mode"].as_str(), Some("auto" | "deep")))
            .filter_map(|j| Some((j["id"].as_str()?.to_string(), j["item_id"].as_str()?.to_string()))).collect();
        for (id, item) in failed {
            let fits = LIBRARY.get(&item).and_then(|o| crate::mixed::find(&o, o.path.as_deref()?)).is_some();
            if fits && self.again(|| self.retry(Some(&id))) > 0 {
                tracing::info!("another episode's subtitle is what is said in {item}: trying it");
            }
        }
    }

    /// Items that are waiting or running (one look for many items; is_busy is for a single one).
    pub fn busy_items(&self) -> std::collections::HashSet<String> {
        self.inner.lock().jobs.iter().filter(|j| active(j)).filter_map(|j| j["item_id"].as_str().map(String::from)).collect()
    }

    /// Videos a finished job downloaded a subtitle for.
    pub fn downloaded_items(&self) -> std::collections::HashSet<String> {
        self.inner.lock().jobs.iter().filter(|j| j["status"] == "done" && j["message"].as_str().unwrap_or("").starts_with("Downloaded"))
            .filter_map(|j| j["item_id"].as_str().map(String::from)).collect()
    }

    /// Did a finished job download this subtitle? (For subtitles from before that was kept in the history.)
    pub fn downloaded_by_app(&self, item_id: &str, name: &str) -> bool {
        self.inner.lock().jobs.iter().rev().filter(|j| j["item_id"] == item_id && j["status"] == "done").any(|j| {
            let m = j["message"].as_str().unwrap_or("");
            m.starts_with(&format!("Downloaded + synced: {name}")) || m.starts_with(&format!("Downloaded {name} "))
        })
    }

    pub fn is_busy(&self, item_id: &str) -> bool {
        self.inner.lock().jobs.iter().any(|j| j["item_id"] == item_id && active(j))
    }

    pub fn job(&self, id: &str) -> Option<Value> {
        self.inner.lock().jobs.iter().find(|j| j["id"] == id).map(full)
    }

    /// Average seconds per job of each mode, from recent finished jobs.
    fn averages(jobs: &[Value]) -> HashMap<String, f64> {
        let mut sums: HashMap<String, (f64, u32)> = HashMap::new();
        for j in jobs.iter().rev().filter(|j| j["status"] == "done" || j["status"] == "failed").take(200) {
            if let (Some(m), Some(s)) = (j["mode"].as_str(), j["seconds"].as_f64()) {
                let e = sums.entry(m.to_string()).or_insert((0.0, 0));
                if e.1 < 30 {
                    e.0 += s;
                    e.1 += 1;
                }
            }
        }
        sums.into_iter().map(|(k, (s, n))| (k, s / n.max(1) as f64)).collect()
    }

    /// How many jobs are in each state.
    pub fn counts(&self) -> Value {
        Self::count(&self.inner.lock().jobs)
    }

    fn count(jobs: &[Value]) -> Value {
        let mut counts: std::collections::BTreeMap<&str, u64> = Default::default();
        for j in jobs {
            *counts.entry(if j["status"] == "queued" && j["held"] == true { "held" } else if tries_again(j) { "later" } else { j["status"].as_str().unwrap_or("?") }).or_default() += 1;
        }
        json!(counts)
    }

    /// Counts, batch progress, the running job, pause/hold state and time left.
    pub fn summary(&self) -> Value {
        self.summary_since(None)
    }

    /// Like summary, but "active" (every waiting job: megabytes with a long queue) is null when the page already
    /// has the lists as they are at `rev`. The running job is in "running" either way.
    pub fn summary_since(&self, rev: Option<u64>) -> Value {
        let g = self.inner.lock();
        let counts = Self::count(&g.jobs);
        let warn = g.jobs.iter().filter(|j| needs_look(j)).count();
        let act: Option<Vec<Value>> = (rev != Some(g.rev)).then(|| g.jobs.iter().filter(|j| active(j))
            .map(|j| json!({"id": j["id"], "item_id": j["item_id"], "series_id": j["series_id"], "status": j["status"],
                            "stage": j["stage"], "progress": j["progress"]}))
            .collect());
        let running = g.jobs.iter().find(|j| j["status"] == "running").map(full);
        let frac = running.as_ref().map(|j| j["progress"].as_f64().unwrap_or(0.0) / 100.0).unwrap_or(0.0);
        let pct = if g.batch_total > 0 { (100.0 * (g.batch_done as f64 + frac) / g.batch_total as f64).min(100.0) as u64 } else { 0 };
        // time left: average time per job of each kind (or a guess before there is any)
        let avg = Self::averages(&g.jobs);
        let guess = |m: &str| guess(&avg, m);
        let mut eta: f64 = g.jobs.iter().filter(|j| j["status"] == "queued" && j["held"] != true).map(|j| guess(j["mode"].as_str().unwrap_or("auto"))).sum();
        if let Some(r) = &running {
            eta += guess(r["mode"].as_str().unwrap_or("auto")) * (1.0 - frac);
        }
        let waiting = counts.get("queued").and_then(|v| v.as_u64()).unwrap_or(0);
        json!({"rev": g.rev, "counts": counts, "warn": warn, "active": act, "running": running, "paused": g.paused,
               "hold": match AWAY.lock().as_str() { "" => playback::status(), d => json!({"drive": d}) }, "eta_seconds": if waiting > 0 || running.is_some() { Some(eta.round()) } else { None },
               "batch": {"total": g.batch_total, "done": g.batch_done, "percent": pct}})
    }

    /// One page of a queue section. section: waiting | finished; filter (finished): all | done | warn | failed | cancelled.
    pub fn page(&self, section: &str, filter: &str, offset: usize, limit: usize, group: bool) -> Value {
        let g = self.inner.lock();
        let mut list: Vec<&Value> = match section {
            "waiting" => {
                let mut v: Vec<&Value> = g.jobs.iter().filter(|j| j["status"] == "queued").collect();
                v.sort_by_key(|j| j["seq"].as_i64().unwrap_or(0));
                v
            }
            _ => g
                .jobs
                .iter()
                .rev()
                .filter(|j| !active(j))
                .filter(|j| in_filter(j, filter))
                .collect(),
        };
        // when each waiting job is likely to start, in seconds from now
        let mut starts: HashMap<&str, f64> = HashMap::new();
        if section == "waiting" {
            let avg = Self::averages(&g.jobs);
            let running = g.jobs.iter().find(|j| j["status"] == "running");
            let mut t = running.map(|r| guess(&avg, r["mode"].as_str().unwrap_or("auto")) * (1.0 - r["progress"].as_f64().unwrap_or(0.0) / 100.0)).unwrap_or(0.0);
            for j in list.iter().filter(|j| j["held"] != true) {
                starts.insert(j["id"].as_str().unwrap_or(""), t.round());
                t += guess(&avg, j["mode"].as_str().unwrap_or("auto"));
            }
        }
        if group {
            // one row per show (movies each on their own), in queue order; a show's episodes also by season
            let mut order: Vec<String> = vec![];
            let mut groups: HashMap<String, (String, Vec<&Value>)> = HashMap::new();
            for j in list.drain(..) {
                let key = group_key(j);
                let name = j["series"].as_str().filter(|s| !s.is_empty()).map(String::from).unwrap_or_else(|| j["title"].as_str().unwrap_or("").to_string());
                let e = groups.entry(key.clone()).or_insert_with(|| {
                    order.push(key.clone());
                    (name, vec![])
                });
                e.1.push(j);
            }
            let total = order.len();
            let rows: Vec<Value> = order
                .iter()
                .skip(offset)
                .take(limit)
                .map(|k| {
                    let (name, jobs) = &groups[k];
                    let mut sorder: Vec<i64> = vec![];
                    let mut by_season: HashMap<i64, Vec<&Value>> = HashMap::new();
                    for j in jobs {
                        if let Some(s) = season_of(j) {
                            by_season.entry(s).or_insert_with(|| { sorder.push(s); vec![] }).push(j);
                        }
                    }
                    let seasons: Vec<Value> = sorder.iter().map(|s| {
                        let v = &by_season[s];
                        json!({"season": s, "count": v.len(), "jobs": v.iter().take(500).map(|j| brief(j)).collect::<Vec<_>>()})
                    }).collect();
                    let start = jobs.iter().filter_map(|j| starts.get(j["id"].as_str().unwrap_or("")).copied()).fold(None, |a: Option<f64>, x| Some(a.map_or(x, |a| a.min(x))));
                    let mut modes: Vec<(&str, usize)> = vec![];
                    for j in jobs {
                        let m = j["mode"].as_str().unwrap_or("");
                        match modes.iter_mut().find(|x| x.0 == m) { Some(x) => x.1 += 1, None => modes.push((m, 1)) }
                    }
                    let held = jobs.iter().filter(|j| j["status"] == "queued" && j["held"] == true).count();
                    json!({"group": k, "title": name, "count": jobs.len(), "start": start, "held": held, "modes": modes, "series_id": jobs[0]["series_id"], "item_id": jobs[0]["item_id"], "movie": k.starts_with("item:"), "seasons": seasons,
                           "jobs": jobs.iter().take(500).map(|j| brief(j)).collect::<Vec<_>>()})
                })
                .collect();
            return json!({"total": total, "offset": offset, "items": rows, "grouped": true});
        }
        let total = list.len();
        let items: Vec<Value> = list.iter().skip(offset).take(limit).map(|j| brief(j)).collect();
        json!({"total": total, "offset": offset, "items": items, "grouped": false})
    }

    fn with_job<T>(&self, id: &str, f: impl FnOnce(&mut Value) -> T) -> Option<T> {
        let mut g = self.inner.lock();
        // not a change worth saving: a job cut off by a restart starts over anyway.
        g.jobs.iter_mut().find(|j| j["id"] == id).map(f)
    }

    fn work(&self, id: &str) {
        let ok_to_run = {
            let mut g = self.inner.lock();
            let paused = g.paused; // pressed in the moment between choosing this job and starting it
            let r = g.jobs.iter_mut().find(|j| j["id"] == id).and_then(|j| {
                if j["status"] != "queued" || j["held"] == true || paused {
                    return None;
                }
                j["status"] = json!("running");
                j["stage"] = json!("Starting");
                j["progress"] = json!(1);
                j["heard"] = Value::Null;
                j["message"] = json!("Starting");
                j["started"] = json!(now_hms());
                Some((j["item_id"].as_str().unwrap_or("").to_string(), j["mode"].as_str().unwrap_or("auto").to_string()))
            });
            if r.is_some() {
                g.running = Some(id.to_string());
                self.cancel.store(false, Ordering::SeqCst);
                tools::STOPPING.store(false, Ordering::SeqCst);
                Self::save(&mut g);
            }
            r
        };
        let Some((item_id, mode)) = ok_to_run else { return };
        let t0 = Instant::now();
        let title = LIBRARY.get(&item_id).map(|i| i.title).unwrap_or_default();
        let job = Job { id: id.to_string(), mode: mode.clone(), item_id: item_id.clone(), title };
        let (mut ok, mut msg) = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run(&job, &item_id))) {
            Ok(r) => r,
            Err(_) => (false, "Error: unexpected failure (see log)".to_string()),
        };
        let _ = std::fs::remove_dir_all(paths::file("work").join(id));
        // a job that got to its end before Cancel reached it did its work: say so
        let cancelled = self.cancel.swap(false, Ordering::SeqCst) && !ok;
        tools::kill_tracked(); // nothing of this job may keep running
        tools::STOPPING.store(false, Ordering::SeqCst);
        if cancelled {
            ok = false;
            msg = "Cancelled while running — the video itself wasn't changed".into();
        }
        {
            // whatever half-made files are left go away; the originals were never touched before the swap
            let mut t = TMPS.lock();
            if !t.is_empty() {
                t.retain(|x| !remove_tmp(x));
                save_tmps(&t);
            }
        }
        let warn = {
            let mut g = self.inner.lock();
            g.running = None;
            let warn = if let Some(j) = g.jobs.iter_mut().find(|j| j["id"] == id) {
                let again = if cancelled { None } else { again_at(ok, j["_back"].as_i64(), j["again"].as_i64().unwrap_or(0)) };
                if let Some(t) = again {
                    j["again_at"] = json!(t);
                    let at = chrono::DateTime::from_timestamp(t, 0).unwrap_or_default().with_timezone(&chrono::Local);
                    let day = if at.date_naive() == chrono::Local::now().date_naive() { "" } else { "tomorrow " };
                    msg += &format!(". Tries again by itself {day}at {}", at.format("%H:%M"));
                }
                if let Some(o) = j.as_object_mut() {
                    o.retain(|k, _| !k.starts_with('_'));
                }
                j["status"] = json!(if cancelled { "cancelled" } else if ok { "done" } else { "failed" });
                j["message"] = json!(msg);
                j["progress"] = json!(if ok { 100 } else { 0 });
                j["stage"] = json!(if cancelled { "Cancelled" } else if ok { "Done" } else { "Failed" });
                j["finished"] = json!(now_hms());
                j["seconds"] = json!(t0.elapsed().as_secs());
                j["warn"].as_bool().unwrap_or(false)
            } else {
                false
            };
            g.batch_done = (g.batch_done + 1).min(g.batch_total.max(g.batch_done + 1));
            Self::save(&mut g);
            warn
        };
        if !ok && !cancelled && !msg.starts_with("Already has") && !matches!(mode.as_str(), "strip" | "undo" | "convert" | "langs") {
            STATS.failed(msg.starts_with("No subtitle found"));
        }
        LIBRARY.rescan(&item_id, false);
        let path = LIBRARY.get(&item_id).and_then(|i| i.path);
        let cached = path.as_deref().and_then(|p| PROBES.cached(p));
        let sound = path.as_deref().and_then(|p| PROBES.cached_audio(p));
        LIBRARY.update(&item_id, |it| {
            if cached.is_some() {
                it.embedded = cached;
            }
            if sound.is_some() {
                it.audio = sound;
            }
            // which languages are inside says nothing about the subtitle; the queue's list has the result
            if !cancelled && mode != "langs" {
                it.last = Some(json!({"ok": ok, "message": msg, "time": chrono::Local::now().format("%Y-%m-%d %H:%M").to_string(), "warn": warn}));
            }
        });
    }

    pub fn cancel_requested(&self) -> bool {
        self.cancel.load(Ordering::SeqCst)
    }
}

/// Handle to the running job, for progress and log lines.
/// How far into the video a job is listening (seconds), and what is being said there.
pub fn hear(id: &str, at: f64, total: f64, text: &str) {
    JOBS.with_job(id, |j| j["heard"] = json!({"at": at.round(), "total": total.round(), "text": text}));
}

pub struct Job {
    pub id: String,
    pub mode: String,
    pub item_id: String,
    pub title: String,
}

impl Job {
    pub fn set(&self, stage: Option<&str>, progress: Option<f64>, line: Option<String>) {
        JOBS.with_job(&self.id, |j| {
            if let Some(s) = stage {
                j["stage"] = json!(s);
            }
            if let Some(p) = progress {
                j["progress"] = json!(p.clamp(1.0, 99.0) as i64);
            }
            if let Some(l) = line {
                if let Some(a) = j["log"].as_array_mut() {
                    a.push(json!(l));
                }
                j["message"] = json!(l);
            }
        });
    }

    pub fn say(&self, line: impl Into<String>) {
        self.set(None, None, Some(line.into()));
    }

    pub fn progress(&self, p: f64) {
        self.set(None, Some(p), None);
    }

    pub fn warn(&self, w: bool) {
        JOBS.with_job(&self.id, |j| j["warn"] = json!(w));
    }

    pub fn note(&self, key: &str, v: Value) {
        JOBS.with_job(&self.id, |j| j[key] = v);
    }

    pub fn noted(&self, key: &str) -> Value {
        JOBS.with_job(&self.id, |j| j[key].clone()).unwrap_or(Value::Null)
    }

    /// True once the user pressed Cancel on this (running) job.
    pub fn cancelled(&self) -> bool {
        JOBS.cancel_requested()
    }

    /// A temp path in the video's folder (hidden name, remembered so a restart can clean it up).
    pub fn tmp(&self, folder: &Path, name: &str) -> PathBuf {
        // a number of its own each time: a program left over from before a restart may still be writing to the last one
        let p = folder.join(format!(".captionarr-tmp-{}-{:04x}-{name}", self.id, rand::random::<u16>()));
        let mut t = TMPS.lock();
        t.push(p.to_string_lossy().to_string());
        save_tmps(&t);
        p
    }
}

/// Replace target with tmp. Err(message) if the file is in use or can't be replaced.
pub fn swap(tmp: &Path, target: &Path) -> Result<(), String> {
    swap_within(tmp, target, 3, None)
}

/// The same, waiting up to so many seconds for whatever holds the file.
/// `still`: the size and time the target has to have (file_key); anything else is somebody's newer file.
pub fn swap_within(tmp: &Path, target: &Path, seconds: u32, still: Option<&str>) -> Result<(), String> {
    if std::fs::metadata(target).map(|m| m.permissions().readonly()).unwrap_or(false) && cfg!(windows) {
        let _ = std::fs::remove_file(tmp);
        return Err("the file is marked read-only — untick \"Read-only\" in its Properties and try again".into());
    }
    let mut tries = 0;
    loop {
        if still.map(|s| crate::history::file_key(target) != s).unwrap_or(false) {
            let _ = std::fs::remove_file(tmp);
            return Err("the video was changed or replaced meanwhile".into());
        }
        let Err(e) = std::fs::rename(tmp, target) else { return Ok(()) };
        let busy = e.kind() == std::io::ErrorKind::PermissionDenied || matches!(e.raw_os_error(), Some(16 | 26 | 32 | 33));
        // virus scanners and Jellyfin's own scan hold a file for a moment
        if busy && tries < seconds * 2 && cfg!(windows) && !JOBS.cancel_requested() {
            tries += 1;
            std::thread::sleep(Duration::from_millis(500));
            continue;
        }
        let _ = std::fs::remove_file(tmp);
        return Err(if busy {
            "the file is in use (playing in Jellyfin?) — stop playback and try again".into()
        } else {
            format!("couldn't replace the file ({e})")
        });
    }
}

/// The same file, as the computer sees it (Windows doesn't tell "Movie.EN.srt" from "movie.en.srt").
pub fn same_path(a: &Path, b: &Path) -> bool {
    a == b || (cfg!(windows) && crate::history::path_key(&a.to_string_lossy()) == crate::history::path_key(&b.to_string_lossy()))
}

pub fn cleanup(p: &Path) {
    let _ = std::fs::remove_file(p);
}

fn file_name(p: &Path) -> String {
    p.file_name().map(|f| f.to_string_lossy().to_string()).unwrap_or_default()
}

fn query_for(it: &Item) -> Query {
    let mut q = Query {
        kind: it.kind.clone(), title: it.title.clone(), year: it.year, imdb: it.imdb.clone(),
        season: it.season, episode: it.episode, episode_end: it.episode_end, series_title: it.series_title.clone(), ..Default::default()
    };
    if it.kind == "episode" {
        if let Some(s) = LIBRARY.series_of(it) {
            q.series_imdb = s.imdb;
            q.series_tvdb = s.tvdb;
            if q.series_title.is_empty() {
                q.series_title = s.title;
            }
        }
    }
    q
}

pub fn is_sdh_file(p: &Path) -> bool {
    let n = file_name(p).to_lowercase();
    [".sdh.", ".hi.", ".cc."].iter().any(|t| n.contains(t))
}

/// Where a subtitle to be saved comes from, and what goes with it.
#[derive(Default)]
struct Save {
    /// "picture", or the site
    source: &'static str,
    /// take the place of the regular subtitle that's there (it's kept for Undo); otherwise that's an error
    replace: bool,
    /// a synced download
    kept: Option<Kept>,
    /// words of a picture subtitle that couldn't be read with certainty
    unclear: String,
    /// it has sound notes: saved as the one for the hearing-impaired
    sdh: bool,
}

/// Put a subtitle next to the video, as <video>.<language>.srt. It appears there in one go, complete. Returns its name.
fn save_text(job: &Job, it: &Item, video: &str, language: &str, text: &str, s: Save) -> Result<String, String> {
    let vp = Path::new(video);
    let mut text = std::borrow::Cow::Borrowed(text);
    let mut ext = if text.trim_start().starts_with("[Script Info]") { "ass" } else { "srt" };
    let was_ass = ext == "ass";
    if was_ass && config::flag("ass_to_srt") {
        match crate::tosrt::convert(&crate::subs::SubFile::parse(&text, "ass")) {
            Ok((t, _)) => {
                text = t.into();
                ext = "srt";
                job.say("Converted from .ass to plain .srt");
            }
            Err(e) => job.say(format!("Kept as .ass: {e}")),
        }
    }
    let target = vp.with_extension(format!("{language}{}.{ext}", if s.sdh { ".sdh" } else { "" }));
    let name = file_name(&target);
    let mut old: Vec<PathBuf> = library::subtitle_files(video, language, None).into_iter().filter(|p| !is_sdh_file(p)).collect();
    if (!old.is_empty() || target.exists()) && !s.replace {
        return Err("a subtitle turned up next to the video meanwhile — left it as it is".into());
    }
    // the one that goes is kept first, so nothing is ever lost
    let (mut original, mut original_name, mut others) = (String::new(), String::new(), vec![]);
    old.sort_by_key(|p| !same_path(p, &target));
    for p in old.iter().rev() {
        let data = std::fs::read(p).map_err(|e| format!("couldn't read {} ({e})", file_name(p)))?;
        if !original.is_empty() {
            others.push((original_name, original));
        }
        original = undo::keep(&data).map_err(|e| format!("couldn't keep a copy of {} ({e})", file_name(p)))?;
        original_name = file_name(p);
    }
    let tmp = job.tmp(vp.parent().unwrap_or(Path::new(".")), &format!("new.{ext}"));
    std::fs::write(&tmp, text.replace("\r\n", "\n")).map_err(|e| {
        cleanup(&tmp);
        format!("couldn't save the subtitle ({e})")
    })?;
    swap(&tmp, &target)?;
    for p in old.iter().filter(|p| !same_path(p, &target)) {
        if let Err(e) = std::fs::remove_file(p) {
            job.say(format!("Couldn't delete {}: {e}", file_name(p)));
        }
    }
    let mut e = match s.kept {
        // the sync wrote its record while the subtitle was still in the work folder: point it at the real one
        Some(k) => Entry {
            // the copy from before the sync is the download as it came
            original_name: if was_ass && ext == "srt" && !k.original.is_empty() { file_name(&vp.with_extension(format!("{language}.ass"))) } else { String::new() },
            original: k.original, ..k.record.unwrap_or_default()
        },
        None if s.source == "picture" => Entry { how: "picture".into(), info: format!("read from the picture subtitle{}", s.unclear), ..Default::default() },
        None => Entry::default(),
    };
    if !original.is_empty() {
        e.original = original;
        e.original_name = original_name.clone();
        e.others = others;
        job.say(format!("Kept a copy of the {original_name} that was there"));
    }
    HISTORY.made(&target, s.source);
    if !e.how.is_empty() {
        HISTORY.put(Entry {
            path: video.into(), item_id: it.id.clone(), title: job.title.clone(), subtitle: name.clone(),
            sub_key: crate::history::file_key(&target), ..e
        });
    }
    if !matches!(s.source, "picture" | "builtin") {
        STATS.downloaded(s.source);
    }
    Ok(name)
}

/// Sync one subtitle file in place, and keep what Undo needs. Returns (ok, short description).
pub fn sync_file(job: &Job, it: &Item, video: &str, sub: &Path, lo: f64, hi: f64, deep: bool) -> (bool, String) {
    for k in ["_transform", "_verdict", "_last_after"] {
        job.note(k, Value::Null);
    }
    let before = std::fs::read(sub).unwrap_or_default();
    let was_made = HISTORY.made_by_app(sub);
    let first = crate::subs::read_file(sub).ok().and_then(|f| f.spans().iter().map(|x| x.0).min()).unwrap_or(0);
    let r = sync::sync(job, video, sub, lo, hi, deep);
    if std::fs::read(sub).map(|b| b != before).unwrap_or(false) {
        let t = job.noted("_transform");
        // a plain shift can be calculated back, unless it pushed the first lines against the start
        let kind = t["kind"].as_str().unwrap_or("");
        let shift = t["shift_ms"].as_f64();
        let back = shift.map(|s| first as f64 * t["ratio"].as_f64().unwrap_or(1.0) + s >= 0.0).unwrap_or(false);
        let original = if back && !matches!(kind, "piecewise" | "deep") { None } else { undo::keep(&before).ok() };
        HISTORY.synced_file(video, &it.id, sub, was_made, &t, original);
    }
    r
}

pub fn refresh_jellyfin(it: &Item) {
    if !config::flag("refresh_jellyfin") {
        return;
    }
    let _ = Jellyfin::new().post(&format!("/Items/{}/Refresh", it.id), &[
        ("metadataRefreshMode", "Default".into()), ("imageRefreshMode", "None".into()),
        ("replaceAllMetadata", "false".into()), ("replaceAllImages", "false".into()),
    ]);
}

/// The text subtitle inside the video, saved next to it. None: there is no whole one in the user's language, or it
/// doesn't go with the sound. `notes`: one with sound notes will do.
fn from_inside(job: &Job, it: &Item, video: &str, language: &str, notes: bool) -> Option<(bool, String)> {
    let s = strip::inside(job, video, language, notes)?;
    job.set(Some("Checking"), Some(30.0), Some(format!("There is a whole subtitle inside the video (track {}, {} lines) — checking it against the sound…", s.track, s.lines)));
    let clear = sync::clarity(job, video, &parse_text(&s.text).spans());
    if job.cancelled() || clear.map(|c| c < 3.0).unwrap_or(false) {
        job.say("It doesn't stand out in the sound (it may be for something else), so it isn't used");
        return None;
    }
    let good = clear.map(|c| c >= sync::CLEAR).unwrap_or(false);
    let info = format!("exactly as it is inside the video{}", if good { ", and it clearly goes with the voices" } else { "" });
    let record = Entry { how: "builtin".into(), info: info.clone(), ..Default::default() };
    let kept = Kept { text: s.text.clone(), provider: "builtin", info, good: true, score: 100.0, record: Some(record), original: String::new() };
    match save_text(job, it, video, language, &s.text, Save { source: "builtin", kept: Some(kept), sdh: s.notes, ..Default::default() }) {
        Ok(name) => {
            job.warn(false);
            refresh_jellyfin(it);
            Some((true, format!("Saved the subtitle that is inside the video: {name} ({})", if good { "it clearly goes with the voices" } else { "as it is there" })))
        }
        Err(e) => {
            job.say(format!("Couldn't save the one inside the video: {e}"));
            None
        }
    }
}

fn run(job: &Job, item_id: &str) -> (bool, String) {
    let r = find_and_fix(job, item_id);
    if r.0 || job.cancelled() || !matches!(job.mode.as_str(), "auto" | "find" | "deep") {
        return r;
    }
    // nothing better was found: the one inside the video then, sound notes and all
    let language = config::language();
    let it = LIBRARY.get(item_id);
    match it.as_ref().and_then(|i| Some((i, i.path.clone()?))) {
        Some((it, video)) if Path::new(&video).exists() && library::subtitle_files(&video, &language, None).is_empty() => from_inside(job, it, &video, &language, true).unwrap_or(r),
        _ => r,
    }
}

fn find_and_fix(job: &Job, item_id: &str) -> (bool, String) {
    let Some(it) = LIBRARY.get(item_id) else { return (false, "Item is no longer in the library".into()) };
    if it.jf_path.is_empty() {
        return (false, "Jellyfin has no video file for this item".into());
    }
    let Some(video) = it.path.clone() else {
        return (false, "This file's folder isn't reachable (Settings → Folders lists which ones)".into());
    };
    if !Path::new(&video).exists() {
        return (false, format!("Video file not found: {video}"));
    }
    if tools::find("ffmpeg").is_none() || tools::find("ffprobe").is_none() {
        job.say("Getting ffmpeg first…");
        if let Err(e) = crate::setup::ensure_ffmpeg() {
            return (false, format!("ffmpeg is missing: {e}"));
        }
    }
    let language = config::language();
    let mode = job.mode.as_str();
    if mode == "undo" {
        return undo::run(job, &it, &video);
    }
    if mode == "langs" {
        return strip::languages(job, &it, &video, &language, &strip::Languages::from(&job.noted("opts")));
    }
    if mode == "strip" {
        return strip::run(job, &it, &video, &language);
    }
    let existing = library::subtitle_files(&video, &language, None);
    let regular: Option<PathBuf> = existing.iter().find(|p| !is_sdh_file(p)).cloned();
    if let ("another", Some(now)) = (mode, regular) {
        return another(job, &it, &video, &language, &now, &existing);
    }
    let mode = if mode == "another" { "auto" } else { mode };
    if mode == "convert" {
        return tosrt::run(job, &it, &video, &existing);
    }
    // a whole text subtitle inside the video: right words, right times, and nothing to download
    if existing.is_empty() && matches!(mode, "auto" | "find" | "deep") {
        if let Some(r) = from_inside(job, &it, &video, &language, !config::flag("skip_hearing_impaired")) {
            return r;
        }
        if job.cancelled() {
            return (false, "Cancelled".into());
        }
    }
    // a full picture track inside the video is the next best source: before anything else, text from that
    if matches!(mode, "auto" | "find") || (mode == "deep" && existing.is_empty()) {
        if let Some(t) = pictures::full_track(&video, &language) {
            if let Some(r) = pictures::first(job, &it, &video, &language, &t, &existing) {
                return r;
            }
        }
    }
    // a picture subtitle (.sup, exported from a Blu-ray) counts as having a subtitle; it plays but can't be synced
    let pics = library::picture_files(&video, &language, None);
    if existing.is_empty() && !pics.is_empty() {
        if matches!(mode, "auto" | "deep" | "find") {
            return pictures::replace_files(job, &it, &video, &language);
        }
        return (true, format!("Has a picture subtitle ({}) — it plays in Jellyfin but can't be synced (it's images, not text). \
                               Find or Find + Sync looks for a text subtitle to replace it", pics.join(", ")));
    }

    if mode == "find" && !existing.is_empty() {
        let names: Vec<String> = existing.iter().map(|p| file_name(p)).collect();
        return (true, format!("Already has a subtitle ({}) — delete it first to get a new one", names.join(", ")));
    }
    if matches!(mode, "auto" | "find" | "deep") && existing.is_empty() {
        job.set(Some("Searching"), Some(5.0), Some("No subtitle on disk, searching sources…".into()));
        let q = query_for(&it);
        if mode != "find" {
            return download_and_sync(job, &it, &video, &language, mode == "deep", None);
        }
        let mut got: Option<(String, &'static str)> = None;
        let o = providers::for_each_subtitle(&q, &language, &video, &|s| job.say(s), 1, &rejected(&video), |f| {
            got = Some((f.text, f.provider));
            false
        });
        later(job, &o);
        let Some((text, prov)) = got else { return (false, none_found(&o)) };
        return match save_text(job, &it, &video, &language, &text, Save { source: prov, ..Default::default() }) {
            Ok(name) => {
                job.say(format!("Saved {name} (from {prov})"));
                refresh_jellyfin(&it);
                (true, format!("Downloaded {name} (not synced)"))
            }
            Err(e) => (false, format!("Couldn't save the subtitle: {e}")),
        };
    }
    if existing.is_empty() {
        return (false, "No subtitle to sync".into());
    }
    let span = 90.0 / existing.len() as f64;
    let mut results = vec![];
    let mut look = false;
    for (i, sub) in existing.iter().enumerate() {
        if job.cancelled() {
            return (false, "Cancelled".into());
        }
        let lo = 5.0 + i as f64 * span;
        let before = std::fs::read(sub).unwrap_or_default();
        let (ok, mut info) = sync_file(job, &it, &video, sub, lo, lo + span, mode == "deep");
        // sync clears the flag for a good one: a doubtful one before it still needs its look
        look |= job.noted("warn") == true || (ok && job.noted("_verdict") == "wrong");
        if it.episode_end > it.episode && info.contains("it stops at minute") {
            info += &format!(". This file holds episodes {} to {}, and the subtitle is for the first one: “Find another” looks for the rest and joins them", it.episode, it.episode_end);
        }
        let mut name = file_name(sub);
        if ok && tosrt::wanted(sub) {
            match tosrt::convert_file(job, &it, &video, sub, &before) {
                Ok(new) => {
                    info += &format!("; converted from .{}", library::ext_of(&name));
                    name = new;
                }
                Err(e) => job.say(format!("{name} stays as it is: {e}")),
            }
        }
        results.push((ok, name, info));
    }
    job.warn(look);
    refresh_jellyfin(&it);
    let good: Vec<String> = results.iter().filter(|r| r.0).map(|r| format!("{} ({})", r.1, r.2)).collect();
    if good.is_empty() {
        return (false, results.iter().map(|r| format!("{}: {}", r.1, r.2)).collect::<Vec<_>>().join("; "));
    }
    (true, format!("Synced: {}", good.join("; ")))
}

// ------------------------------------------------------------------------------------------------ downloading
/// Downloads that turned out wrong for a video, so a later try goes on to others instead of the same three.
/// Forgotten after two weeks, and by a new version (which may judge better).
#[derive(serde::Serialize, serde::Deserialize, Default)]
struct Rejected {
    version: String,
    at: i64,
    keys: Vec<String>,
}

fn rejected_file() -> HashMap<String, Rejected> {
    let mut m: HashMap<String, Rejected> = read_safely(&paths::file("rejected.json")).unwrap_or_default();
    let now = chrono::Utc::now().timestamp();
    m.retain(|_, r| r.version == env!("CARGO_PKG_VERSION") && now - r.at < 14 * 24 * 3600);
    m
}

fn rejected(video: &str) -> std::collections::HashSet<String> {
    rejected_file().remove(&crate::history::path_key(video)).map(|r| r.keys.into_iter().collect()).unwrap_or_default()
}

/// The one that was tried first of those that didn't fit.
fn first_rejected(video: &str) -> Option<String> {
    rejected_file().remove(&crate::history::path_key(video)).and_then(|r| r.keys.into_iter().next())
}

fn reject(video: &str, keys: &[String]) {
    if keys.is_empty() {
        return;
    }
    let mut m = rejected_file();
    let r = m.entry(crate::history::path_key(video)).or_default();
    r.version = env!("CARGO_PKG_VERSION").into();
    r.at = chrono::Utc::now().timestamp();
    let new: Vec<String> = keys.iter().filter(|k| !r.keys.contains(k)).cloned().collect();
    r.keys.extend(new);
    let _ = write_safely(&paths::file("rejected.json"), &serde_json::to_vec(&m).unwrap_or_default());
}

/// "No subtitle found…", with what stood in the way.
/// A site was over its daily limit: if this job finds nothing, it's worth another try once the limit is over.
fn later(job: &Job, o: &providers::Outcome) {
    if let Some(t) = o.back {
        job.note("_back", json!(t));
    }
}

/// This many or fewer tried again by hand go to the front of the queue.
const FEW: usize = 10;

/// How often a job that found nothing is tried again by itself.
const AGAIN: i64 = 3;

/// When to try again: a few minutes after the limit is over (more than one site may have run into it).
fn again_at(ok: bool, back: Option<i64>, tried: i64) -> Option<i64> {
    back.filter(|_| !ok && tried < AGAIN).map(|t| t + 300)
}

fn none_found(o: &providers::Outcome) -> String {
    let mut m = "No subtitle found on any source".to_string();
    if o.skipped > 0 {
        m += &format!(" (besides {} that didn't fit this video before)", o.skipped);
    }
    if !o.unavailable.is_empty() {
        m += &format!(" — not all could be asked, so try again later: {}", o.unavailable.join("; "));
    }
    m
}

#[derive(Clone, Copy, PartialEq, PartialOrd, Debug)]
enum Verdict {
    Failed,
    Wrong,
    Uncertain,
    Good,
}

/// What a finished sync says about a download. `verdict` and `after` are the notes the sync left.
fn verdict(ok: bool, verdict: &Value, after: Option<f64>) -> Verdict {
    match verdict.as_str() {
        // something went wrong with the work itself (the sound couldn't be read, a full disk): no fault of the subtitle
        v if !ok => if v == Some("wrong") { Verdict::Wrong } else { Verdict::Failed },
        Some("good") => Verdict::Good,
        Some("uncertain") => Verdict::Uncertain,
        Some(_) => Verdict::Wrong,
        None => match after {
            Some(a) if a >= sync::GOOD_MATCH => Verdict::Good,
            Some(a) if a < 35.0 => Verdict::Wrong,
            _ => Verdict::Uncertain,
        },
    }
}

/// A download worth keeping, synced. Nothing is next to the video yet.
struct Kept {
    text: String,
    provider: &'static str,
    info: String,
    good: bool,
    score: f64,
    record: Option<Entry>,
    original: String,
}

/// The same words, whatever the times and the numbering.
fn same_words(a: &str, b: &str) -> bool {
    let words = |t: &str| -> std::collections::HashSet<String> {
        let ext = if t.trim_start().starts_with("[Script Info]") { "ass" } else { "srt" };
        crate::subs::SubFile::parse(t, ext).cues.iter().map(|c| c.text.chars().filter(|c| c.is_alphanumeric()).collect::<String>().to_lowercase()).filter(|t| t.len() > 3).collect()
    };
    let (a, b) = (words(a), words(b));
    let both = a.intersection(&b).count() as f64;
    !a.is_empty() && both >= 0.97 * a.len().max(b.len()) as f64
}

/// "Find another": a different subtitle takes the place of the one that's there. That one stays until a better one
/// is really there, and a copy is kept for Undo.
fn another(job: &Job, it: &Item, video: &str, language: &str, now: &Path, existing: &[PathBuf]) -> (bool, String) {
    // the disc's own subtitle beats anything from a site
    if HISTORY.find(video, &it.id).map(|e| e.how != "picture").unwrap_or(true) {
        if let Some(t) = pictures::full_track(video, language) {
            if let Some(r) = pictures::first(job, it, video, language, &t, existing) {
                return r;
            }
        }
    }
    let text = match std::fs::read(now) {
        Ok(b) => providers::to_utf8(&b),
        Err(e) => return (false, format!("Couldn't read {} ({e})", file_name(now))),
    };
    job.set(Some("Searching"), Some(5.0), Some(format!("Looking for another one than {}…", file_name(now))));
    let (ok, msg) = download_and_sync(job, it, video, language, false, Some(&text));
    if ok || job.cancelled() {
        return (ok, msg);
    }
    // nothing went wrong with the video: it stands as it did
    (true, format!("Kept the subtitle that was there — {}", msg.trim_end_matches('.')))
}

/// Download subtitles best-first and sync each in the work folder, out of sight of Jellyfin: the first good one
/// wins, else the best uncertain one. One that doesn't fit is never kept. With `pics` (the times of a picture
/// subtitle of the same video) only one that lines up with those counts.
fn download_best(job: &Job, it: &Item, video: &str, language: &str, deep: bool, pics: Option<&[(i64, i64)]>, not: Option<&str>) -> Result<Kept, String> {
    let work = paths::file("work").join(&job.id);
    std::fs::create_dir_all(&work).map_err(|e| format!("couldn't make a work folder ({e})"))?;
    let record = HISTORY.find(video, &it.id);
    let mut best: Option<Kept> = None;
    let mut bad: Vec<String> = vec![];
    let mut failed: Option<String> = None;
    let mut tries = 0;
    // a file with several episodes: subtitles that only cover a part of it are kept for joining
    let double = it.episode_end > it.episode && pics.is_none();
    let length = if double { crate::engine::duration(video).unwrap_or(0.0) * 1000.0 } else { 0.0 };
    let mut halves: Vec<Part> = vec![];
    if double {
        job.say(format!("This file holds episodes {} to {}", it.episode, it.episode_end));
    }
    if let (None, None, Some(k)) = (pics, not, misnamed(job, it, video, language, &work)) {
        let _ = std::fs::remove_dir_all(&work);
        if !crate::mixed::has(it) {
            // the one under this name belongs to another file, which is most likely waiting for it
            job.say("Getting the subtitle that goes with this name too: another episode of the show may need it");
            providers::for_each_subtitle(&query_for(it), language, video, &|s| job.say(s), 1, &Default::default(), |f| {
                crate::mixed::keep(it, f.provider, &f.text);
                false
            });
            JOBS.look_again(it);
        }
        return Ok(k);
    }
    let mut skip = rejected(video);
    if !crate::mixed::has(it) {
        // what was wrong here may be right for another episode: get one of them again, to compare
        if let Some(k) = first_rejected(video) {
            skip.remove(&k);
        }
    }
    let mut spares = vec![];
    let o = providers::for_each_subtitle(&query_for(it), language, video, &|s| job.say(s), if double { 2 } else { TRIES }, &skip, |f| {
        if job.cancelled() {
            return false;
        }
        tries += 1;
        let more = format!("({tries}/{TRIES})");
        if not.map(|n| same_words(n, &f.text)).unwrap_or(false) {
            job.say(format!("That is the one you have already {more}"));
            bad.push(f.key);
            return true;
        }
        let ext = if f.text.trim_start().starts_with("[Script Info]") { "ass" } else { "srt" };
        let sub = work.join(format!("{}.{language}.{ext}", library::stem_of(video)));
        if let Err(e) = std::fs::write(&sub, f.text.replace("\r\n", "\n")) {
            job.say(format!("Couldn't write to the work folder ({e})"));
            return false;
        }
        if let Some(p) = pics {
            let (_, _, fit) = pictures::align(&pictures::spans_of(&sub), p);
            if !fit.ok && fit.wrong() {
                job.say(format!("Its lines don't come when the picture subtitle's do — it's for something else {more}"));
                bad.push(f.key);
                return true;
            }
        }
        let half = double && is_a_part(&f.text, length, it.episode_end - it.episode + 1);
        if half {
            job.say(format!("That one is for one episode only {more}"));
            halves.push(Part { text: f.text, provider: f.provider });
            return halves.len() < 2;
        }
        let lo = 20.0 + (tries - 1) as f64 * 25.0;
        let (ok, info) = sync_file(job, it, video, &sub, lo, (lo + 25.0).min(95.0), deep);
        if job.cancelled() {
            return false;
        }
        let after = job.noted("_last_after").as_f64();
        let mut v = verdict(ok, &job.noted("_verdict"), after);
        if let (Some(p), true) = (pics, v > Verdict::Wrong) {
            let fit = pictures::fit(&pictures::spans_of(&sub), p);
            job.say(format!("{:.0}% of its lines start with the picture subtitle's", fit.score));
            v = if fit.ok { Verdict::Good } else { Verdict::Wrong };
        }
        match v {
            Verdict::Wrong => {
                job.say(format!("That subtitle doesn't fit this video — not used {more}"));
                bad.push(f.key);
                spares.push((f.provider, f.text));
            }
            Verdict::Failed => {
                job.say(format!("That one couldn't be checked: {info} {more}"));
                failed = Some(info);
                return false; // it would be the same for the next one
            }
            _ => {
                let good = v == Verdict::Good;
                let score = after.unwrap_or(0.0);
                if best.as_ref().map(|b| good || score > b.score).unwrap_or(true) {
                    let text = std::fs::read(&sub).map(|b| providers::to_utf8(&b)).unwrap_or_default();
                    let r = HISTORY.find(video, &it.id);
                    let original = r.as_ref().map(|r| r.original.clone()).unwrap_or_default();
                    best = Some(Kept { text, provider: f.provider, info, good, score, record: r, original });
                }
                if good {
                    return false;
                }
                job.say(format!("Not certain that this one is right — trying another {more}"));
            }
        }
        true
    });
    if double && !job.cancelled() && failed.is_none() && !best.as_ref().map(|b| b.good).unwrap_or(false) {
        match join_episodes(job, it, video, language, deep, length, halves, not) {
            Ok(k) => best = Some(k),
            Err(why) => {
                job.say(why.clone());
                if best.is_none() {
                    failed = Some(why);
                }
            }
        }
    }
    if best.is_none() && pics.is_none() && !job.cancelled() {
        spares.iter().for_each(|(p, t)| crate::mixed::keep(it, p, t));
        if !spares.is_empty() {
            JOBS.look_again(it);
        }
        if not.is_none() {
            best = misnamed(job, it, video, language, &work);
        }
    }
    // what the tries wrote into the history was about files that never got next to the video
    HISTORY.put_back(video, &it.id, record);
    reject(video, &bad);
    let _ = std::fs::remove_dir_all(&work);
    if job.cancelled() {
        return Err("cancelled".into());
    }
    later(job, &o);
    match best {
        Some(k) if pics.is_none() || k.good => Ok(k),
        _ if failed.is_some() => Err(failed.unwrap_or_default()),
        _ if tries == 0 => Err(none_found(&o)),
        _ => Err(format!("Tried {tries} subtitle{} — none fit this video{}", if tries == 1 { "" } else { "s" },
                         if o.unavailable.is_empty() { String::new() } else { format!(" (not all sources could be asked: {})", o.unavailable.join("; ")) })),
    }
}

/// The file of another episode under this one's name: the subtitle that says what is said in it, synced.
fn misnamed(job: &Job, it: &Item, video: &str, language: &str, work: &Path) -> Option<Kept> {
    let (s, share) = crate::mixed::find(it, video)?;
    job.say(format!("What is said in this video isn't this episode, but season {} episode {}{}: {:.0}% of the lines of that subtitle are said here",
                    s.season, s.episode, if s.title.is_empty() { String::new() } else { format!(" “{}”", s.title) }, share * 100.0));
    let _ = std::fs::create_dir_all(work);
    let ext = if s.text.trim_start().starts_with("[Script Info]") { "ass" } else { "srt" };
    let sub = work.join(format!("{}.{language}.{ext}", library::stem_of(video)));
    std::fs::write(&sub, s.text.replace("\r\n", "\n")).ok()?;
    let record = HISTORY.find(video, &it.id);
    let (ok, info) = sync_file(job, it, video, &sub, 60.0, 95.0, false);
    let after = job.noted("_last_after").as_f64();
    let good = !job.cancelled() && verdict(ok, &job.noted("_verdict"), after) == Verdict::Good;
    let r = HISTORY.find(video, &it.id);
    HISTORY.put_back(video, &it.id, record);
    if !good {
        return None;
    }
    let text = std::fs::read(&sub).map(|b| providers::to_utf8(&b)).ok()?;
    let provider = providers::PROVIDERS.iter().map(|p| p.name()).find(|n| *n == s.provider).unwrap_or("another episode");
    let original = r.as_ref().map(|r| r.original.clone()).unwrap_or_default();
    Some(Kept { text, provider, info: format!("{info} — {}", crate::mixed::note(&s)), good: true, score: after.unwrap_or(0.0), record: r, original })
}

/// A subtitle for one of the episodes in a file.
struct Part {
    text: String,
    provider: &'static str,
}

fn parse_text(text: &str) -> crate::subs::SubFile {
    crate::subs::SubFile::parse(text, if text.trim_start().starts_with("[Script Info]") { "ass" } else { "srt" })
}

/// Its last line comes long before the end of a video that holds `parts` episodes.
fn is_a_part(text: &str, length_ms: f64, parts: i64) -> bool {
    let last = parse_text(text).spans().iter().map(|s| s.1).max().unwrap_or(0) as f64;
    // (part of the way between "one episode's worth" and "nearly all of it")
    length_ms > 0.0 && last > 0.0 && last < length_ms * (1.0 / parts as f64 + 1.0) / 2.0 * 0.95
}

/// One subtitle out of one for each episode, every part put where its episode begins by an even split. The sync then
/// moves each part to where it really belongs.
fn join_texts(texts: &[&str], length_ms: f64) -> String {
    let mut lines: Vec<(i64, i64, String)> = vec![];
    for (i, t) in texts.iter().enumerate() {
        let at = (length_ms * i as f64 / texts.len() as f64) as i64;
        let plain = if t.trim_start().starts_with("[Script Info]") { crate::tosrt::convert(&parse_text(t)).map(|x| x.0).unwrap_or_default() } else { t.to_string() };
        let f = crate::subs::SubFile::parse(&plain, "srt");
        lines.extend(f.cues.iter().filter(|c| c.end > c.start).map(|c| (c.start + at, c.end + at, c.text.clone())));
    }
    lines.iter().enumerate().map(|(i, (a, b, t))| format!("{}\n{} --> {}\n{t}\n\n", i + 1, crate::subs::fmt_srt(*a), crate::subs::fmt_srt(*b))).collect()
}

/// The names of the episodes in a file, from its own name ("… - S03E17-E18 - Rock-a-Bye Ed + O-Ed Eleven WEBDL").
fn part_titles(video: &str, n: usize) -> Vec<String> {
    let stem = library::stem_of(video);
    let name = stem.rsplit(" - ").next().unwrap_or("");
    static REST: LazyLock<regex::Regex> = LazyLock::new(|| regex::Regex::new(r"(?i)\s+(web(-?dl|rip)?|hdtv|sdtv|dvd(rip)?|blu-?ray|remux|raw-?hd|\d{3,4}p)\b.*$").unwrap());
    let name = REST.replace(name, "");
    let v: Vec<String> = name.split(" + ").map(|t| t.split(" [").next().unwrap_or("").trim().to_string()).collect();
    if v.len() == n { v } else { vec![String::new(); n] }
}

/// No subtitle for the whole file: one for each of its episodes, joined.
#[allow(clippy::too_many_arguments)]
fn join_episodes(job: &Job, it: &Item, video: &str, language: &str, deep: bool, length: f64, first: Vec<Part>, not: Option<&str>) -> Result<Kept, String> {
    let n = (it.episode_end - it.episode + 1) as usize;
    if length <= 0.0 || n > 4 {
        return Err(format!("No subtitle for all {n} episodes in this file was found"));
    }
    job.set(Some("Searching"), Some(45.0), Some("No subtitle for the whole file: looking for one for each episode, to join them…".into()));
    let titles = part_titles(video, n);
    let mut lists: Vec<Vec<Part>> = vec![];
    for (i, title) in titles.iter().enumerate() {
        let mut list = if i == 0 { vec![] } else { Vec::with_capacity(2) };
        if i == 0 {
            list.extend(first.iter().map(|p| Part { text: p.text.clone(), provider: p.provider }));
        }
        if list.is_empty() {
            let q = Query { episode: it.episode + i as i64, episode_end: 0, title: title.clone(), ..query_for(it) };
            providers::for_each_subtitle(&q, language, video, &|s| job.say(s), 2, &std::collections::HashSet::new(), |f| {
                if is_a_part(&f.text, length, n as i64) {
                    list.push(Part { text: f.text, provider: f.provider });
                }
                list.len() < 2 && !job.cancelled()
            });
        }
        if job.cancelled() {
            return Err("cancelled".into());
        }
        if list.is_empty() {
            return Err(format!("This file holds {n} episodes, and no subtitle was found for episode {}: nothing to join", it.episode + i as i64));
        }
        lists.push(list);
    }
    // the first choice for every episode, then the second choice for one of them at a time
    let mut choices: Vec<Vec<usize>> = vec![vec![0; n]];
    for i in (0..n).filter(|&i| lists[i].len() > 1) {
        let mut c = vec![0; n];
        c[i] = 1;
        choices.push(c);
    }
    let sub = paths::file("work").join(&job.id).join(format!("{}.{language}.srt", library::stem_of(video)));
    let mut best: Option<Kept> = None;
    for (k, c) in choices.iter().take(TRIES).enumerate() {
        let parts: Vec<&Part> = c.iter().enumerate().map(|(i, &x)| &lists[i][x]).collect();
        let text = join_texts(&parts.iter().map(|p| p.text.as_str()).collect::<Vec<_>>(), length);
        // the same text twice: a site filed one episode under both numbers
        let twice = (1..n).any(|i| (0..i).any(|j| same_words(&parts[i].text, &parts[j].text)));
        if twice || not.map(|x| same_words(x, &text)).unwrap_or(false) {
            continue;
        }
        std::fs::write(&sub, &text).map_err(|e| format!("Couldn't write to the work folder ({e})"))?;
        job.say(format!("Joined the subtitles of episodes {} to {} ({}/{})", it.episode, it.episode_end, k + 1, choices.len().min(TRIES)));
        let lo = 60.0 + k as f64 * 12.0;
        let (ok, info) = sync_file(job, it, video, &sub, lo, lo + 12.0, deep);
        if job.cancelled() {
            return Err("cancelled".into());
        }
        let after = job.noted("_last_after").as_f64();
        let v = verdict(ok, &job.noted("_verdict"), after);
        if v <= Verdict::Wrong {
            job.say("Joined like this, they don't fit this video");
            continue;
        }
        let (mut good, mut score, mut info) = (v == Verdict::Good, after.unwrap_or(0.0), info);
        // one right half can carry a wrong one: every episode has to fit by itself
        let mut wrong = false;
        let now = std::fs::read(&sub).map(|b| parse_text(&providers::to_utf8(&b)).spans()).unwrap_or_default();
        for (i, p) in parts.iter().enumerate() {
            let (from, to) = (length * i as f64 / n as f64, length * (i + 1) as f64 / n as f64);
            let mine: Vec<(i64, i64)> = now.iter().copied().filter(|s| s.0 as f64 >= from && (s.0 as f64) < to).collect();
            let clear = sync::clarity(job, video, &mine).unwrap_or(0.0);
            let said = if clear >= sync::CLEAR { None } else { crate::deep::share_said(job, video, &parse_text(&p.text), from / 1000.0 - 90.0, to / 1000.0 + 90.0) };
            let e = it.episode + i as i64;
            match said {
                _ if clear >= sync::CLEAR => job.say(format!("Episode {e} fits by itself")),
                Some(s) if s * 100.0 >= crate::deep::SURE_COVERAGE => job.say(format!("Episode {e} fits by itself: {:.0}% of its lines are said there", s * 100.0)),
                Some(s) if s < crate::wordalign::MIN_COVERAGE => {
                    job.say(format!("The part for episode {e} is for something else: only {:.0}% of its lines are said there", s * 100.0));
                    wrong = true;
                }
                None if clear < 3.0 => {
                    job.say(format!("The part for episode {e} doesn't fit there"));
                    wrong = true;
                }
                _ => {
                    job.say(format!("The part for episode {e} isn't certain"));
                    if good {
                        info += &format!(" ⚠ but the part for episode {e} isn't certain — check it");
                    }
                    good = false;
                    score = score.min(sync::LOW_MATCH - 1.0);
                }
            }
        }
        if job.cancelled() {
            return Err("cancelled".into());
        }
        if wrong {
            continue;
        }
        if best.as_ref().map(|b| good || score > b.score).unwrap_or(true) {
            let r = HISTORY.find(video, &it.id);
            best = Some(Kept {
                text: std::fs::read(&sub).map(|b| providers::to_utf8(&b)).unwrap_or_default(), provider: parts[0].provider,
                info: format!("joined from the subtitles of episodes {} to {}; {}", it.episode, it.episode_end, info.replace(" — it was made for a different cut", "")), good, score,
                original: r.as_ref().map(|r| r.original.clone()).unwrap_or_default(), record: r,
            });
        }
        if good {
            break;
        }
    }
    best.ok_or_else(|| format!("This file holds {n} episodes. Subtitles for each were found, but joined they don't fit this video"))
}

/// `not`: a subtitle that isn't wanted; what is found takes its place.
fn download_and_sync(job: &Job, it: &Item, video: &str, language: &str, deep: bool, not: Option<&str>) -> (bool, String) {
    let k = match download_best(job, it, video, language, deep, None, not) {
        Ok(k) => k,
        Err(e) => {
            job.warn(false);
            return (false, e);
        }
    };
    let (good, prov, info) = (k.good, k.provider, k.info.clone());
    match save_text(job, it, video, language, &k.text.clone(), Save { source: prov, kept: Some(k), replace: not.is_some(), ..Default::default() }) {
        Ok(name) => {
            job.warn(!good);
            refresh_jellyfin(it);
            (true, format!("Downloaded + synced: {name} from {prov} ({info}){}",
                           if good { "" } else { " — not certain it's the right one, please have a look" }))
        }
        Err(e) => (false, format!("Couldn't save the subtitle: {e}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_gone_work_folder_leaves_nothing_on_record() {
        assert!(remove_tmp(&paths::file("work").join("none").join(".captionarr-tmp-x.srt").to_string_lossy()));
        assert!(!remove_tmp("/no/such/drive/.captionarr-tmp-x.mkv"));
    }

    #[test]
    fn tries_again_when_the_limit_is_over_but_not_for_ever() {
        assert_eq!(again_at(false, Some(1000), 0), Some(1300));
        assert_eq!(again_at(true, Some(1000), 0), None);
        assert_eq!(again_at(false, None, 0), None);
        assert_eq!(again_at(false, Some(1000), AGAIN), None);
    }

    #[test]
    fn verdicts() {
        use Verdict::*;
        let v = |s: &str| verdict(true, &json!(s), Some(90.0));
        assert_eq!((v("good"), v("uncertain"), v("wrong")), (Good, Uncertain, Wrong));
        assert_eq!(verdict(false, &json!("wrong"), Some(90.0)), Wrong);
        assert_eq!(verdict(false, &Value::Null, None), Failed, "the drive hiccupped: not the subtitle's fault");
        assert_eq!(verdict(true, &Value::Null, Some(66.0)), Good);
        assert_eq!(verdict(true, &Value::Null, Some(51.0)), Uncertain);
        assert_eq!(verdict(true, &Value::Null, Some(4.0)), Wrong);
        assert_eq!(verdict(true, &Value::Null, None), Uncertain);
    }

    #[test]
    fn two_subtitles_become_one() {
        let one = |n: i64| (0..n).map(|i| format!("{}\n{} --> {}\nLine {i}\n\n", i + 1, crate::subs::fmt_srt(5_000 + i * 6_000), crate::subs::fmt_srt(7_000 + i * 6_000))).collect::<String>();
        let (a, b) = (one(100), one(100)); // ten minutes each, for a video of 22
        let len = 22.0 * 60_000.0;
        assert!(is_a_part(&a, len, 2) && !is_a_part(&one(210), len, 2));
        let j = parse_text(&join_texts(&[&a, &b], len));
        assert_eq!(j.cues.len(), 200);
        assert_eq!((j.cues[100].start, j.cues[100].text.as_str()), (5_000 + 11 * 60_000, "Line 0"));
        assert_eq!(part_titles("x/Ed, Edd n Eddy - S03E17-E18 - Rock-a-Bye Ed + O-Ed Eleven WEBDL-1080p.mkv", 2), ["Rock-a-Bye Ed", "O-Ed Eleven"]);
        assert_eq!(providers::episodes_in_name("The Show - S01E46-E48 - A + B + C HDTV-720p.mp4"), Some((1, 46, 48)));
        assert_eq!(providers::episodes_in_name("The Show - S01E46 - A WEBDL-1080p.mkv"), None);
    }

    #[test]
    fn a_damaged_file_falls_back_to_the_one_before() {
        let dir = std::env::temp_dir().join(format!("captionarr-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("jobs.json");
        write_safely(&f, b"[1]").unwrap();
        write_safely(&f, b"[1,2]").unwrap();
        assert_eq!(read_safely::<Vec<i32>>(&f), Some(vec![1, 2]));
        std::fs::write(&f, b"[1,2,").unwrap(); // cut off mid-write
        assert_eq!(read_safely::<Vec<i32>>(&f), Some(vec![1]));
        std::fs::remove_file(&f).unwrap(); // stopped between the two renames
        assert_eq!(read_safely::<Vec<i32>>(&f), Some(vec![1]));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn clearing_keeps_what_needs_attention() {
        let j = |s: &str, w: bool| json!({"status": s, "warn": w});
        assert!(keep_on_clear(&j("failed", false)) && keep_on_clear(&j("done", true)));
        assert!(!keep_on_clear(&j("done", false)) && !keep_on_clear(&j("cancelled", false)));
    }
}

#[cfg(test)]
mod finished_tests {
    use super::*;

    fn jobs(list: &[(&str, &str, &str, bool)]) -> Jobs {
        let jobs = list.iter().map(|(id, status, series, warn)| json!({"id": id, "item_id": format!("i{id}"), "series_id": series, "series": series,
            "title": format!("{series} S01E01"), "mode": "sync", "status": status, "warn": warn, "message": "Synced: a.en.srt (shifted +1s)"})).collect();
        Jobs { inner: Mutex::new(Inner { jobs, batch_total: 0, batch_done: 0, paused: true, next_seq: 9, running: None, dirty: false, rev: 0 }), cancel: AtomicBool::new(false) }
    }

    fn pick(all: bool, ids: &[&str], groups: &[&str]) -> Pick {
        Pick { all, ids: ids.iter().map(|s| s.to_string()).collect(), groups: groups.iter().map(|s| s.to_string()).collect(), seasons: Default::default() }
    }

    fn left(j: &Jobs) -> Vec<String> {
        j.inner.lock().jobs.iter().map(|x| x["id"].as_str().unwrap().to_string()).collect()
    }

    #[test]
    fn removing_only_touches_what_is_shown() {
        // never write the real queue file from a test
        std::env::set_var("CAPTIONARR_DATA", std::env::temp_dir().join(format!("captionarr-jobs-{}", std::process::id())));
        let list = [("a", "done", "s1", false), ("b", "done", "s1", true), ("c", "failed", "s1", false), ("d", "queued", "s1", false), ("e", "done", "s2", false)];
        let j = jobs(&list);
        assert_eq!(j.finished("remove", &pick(true, &[], &[]), "done"), 2);
        assert_eq!(left(&j), ["b", "c", "d"], "failed, flagged and waiting jobs stay");
        let j = jobs(&list);
        assert_eq!(j.finished("remove", &pick(false, &[], &["s1"]), "all"), 3);
        assert_eq!(left(&j), ["d", "e"], "a show's waiting jobs stay");
        let j = jobs(&list);
        assert_eq!(j.finished("remove", &pick(false, &["d"], &[]), "all"), 0, "a waiting job isn't in this list");
    }
}
