//! New episodes and movies: when something new turns up in Jellyfin it gets a subtitle and its timing is checked, by
//! itself. Often no subtitle is out yet on the first day, so it looks again a few times over the next week.
//! Only what is added after the switch was turned on counts as new; the library as it was then is left alone.
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;
use std::time::{Duration, SystemTime};

use crate::{config, jellyfin::Jellyfin, jobs::JOBS, library::LIBRARY, paths};

const HOUR: i64 = 3600;
/// When to look again after nothing was found, counted from the time before.
const AGAIN: [i64; 5] = [6 * HOUR, 18 * HOUR, 48 * HOUR, 48 * HOUR, 72 * HOUR];
/// More than this at once isn't a few new episodes but a new library (or an old one read in again): those wait on hold.
const MANY: usize = 150;

#[derive(Default, Serialize, Deserialize)]
struct Store {
    /// everything that has been here before
    known: HashSet<String>,
    /// new ones that still need something: how often it was tried, and when to try again
    waiting: HashMap<String, Again>,
}

#[derive(Clone, Copy, Default, Serialize, Deserialize)]
struct Again {
    tries: usize,
    next: i64,
}

static STORE: LazyLock<Mutex<Option<Store>>> = LazyLock::new(|| Mutex::new(std::fs::read(file()).ok().and_then(|b| serde_json::from_slice(&b).ok())));

fn file() -> std::path::PathBuf {
    paths::file("new-videos.json")
}

fn on() -> bool {
    config::flag("new_videos")
}

/// Jellyfin's newest items: is there one the library doesn't have yet? Costs next to nothing, unlike reading it all.
fn something_new(ignore: &mut HashSet<String>) -> bool {
    let jf = Jellyfin::new();
    if jf.key.is_empty() {
        return false;
    }
    let mut ask: Vec<(&str, String)> = vec![("Recursive", "true".into()), ("IncludeItemTypes", "Movie,Episode".into()), ("SortBy", "DateCreated".into()),
                                            ("SortOrder", "Descending".into()), ("Limit", "60".into()), ("Fields", "Path".into()), ("ExcludeLocationTypes", "Virtual".into())];
    if let Some((id, _)) = jf.library_user() {
        ask.push(("UserId", id));
    }
    let Ok(v) = jf.get("/Items", &ask) else { return false };
    let new: Vec<String> = v["Items"].as_array().into_iter().flatten().filter(|i| i["Path"].as_str().map(|p| !p.is_empty()).unwrap_or(false))
        .filter_map(|i| i["Id"].as_str()).filter(|id| !ignore.contains(*id) && LIBRARY.path_of(id).is_none() && LIBRARY.get(id).is_none()).map(String::from).collect();
    // one that doesn't turn up in the library after reading it (a trailer, an extra) isn't asked for again
    ignore.extend(new.iter().cloned());
    !new.is_empty()
}

/// The file is all there: nothing has been written to it for two minutes.
fn settled(path: &str) -> bool {
    std::fs::metadata(path).map(|m| m.len() > 0 && m.modified().ok().and_then(|t| SystemTime::now().duration_since(t).ok()).map(|d| d.as_secs() > 120).unwrap_or(true)).unwrap_or(false)
}

/// What to do next with one that waits. None: it's done with, one way or the other.
fn next_time(a: Again, now: i64) -> Option<Again> {
    AGAIN.get(a.tries).map(|d| Again { tries: a.tries + 1, next: now + d })
}

fn look(store: &mut Store) -> bool {
    let now = chrono::Utc::now().timestamp();
    let mut changed = false;
    let fresh: Vec<String> = LIBRARY.all_ids().into_iter().filter(|id| !store.known.contains(id)).collect();
    if fresh.len() > MANY {
        let offers: Vec<(String, &str)> = fresh.iter().filter(|id| LIBRARY.get(id).and_then(|i| crate::web::job_needed(&i)).is_some()).map(|id| (id.clone(), "auto")).collect();
        let n = JOBS.add_offers(&offers, "New in your library. On hold because so many came at once: start them when it suits you");
        tracing::info!("{} new videos at once: {n} put on hold", fresh.len());
        store.known.extend(fresh);
        return true;
    }
    let mut go: Vec<String> = vec![];
    for id in fresh {
        let Some(it) = LIBRARY.get(&id) else { continue };
        let Some(path) = &it.path else { store.known.insert(id); changed = true; continue };
        if !settled(path) {
            continue; // still being copied, or its drive is off: next time
        }
        store.known.insert(id.clone());
        changed = true;
        if crate::web::job_needed(&it).is_some() {
            store.waiting.insert(id.clone(), next_time(Again::default(), now).unwrap_or_default());
            go.push(id);
        }
    }
    let due: Vec<(String, Again)> = store.waiting.iter().filter(|(id, a)| a.next <= now && !go.contains(id)).map(|(id, a)| (id.clone(), *a)).collect();
    for (id, a) in due {
        changed = true;
        let Some(it) = LIBRARY.get(&id) else { store.waiting.remove(&id); continue };
        if crate::web::job_needed(&it).is_none() {
            store.waiting.remove(&id); // it has its subtitle, or it's a question for a person
        } else if JOBS.is_busy(&id) || it.missing_on_disk {
            store.waiting.insert(id, Again { next: now + HOUR, ..a });
        } else {
            match next_time(a, now) {
                Some(n) => { store.waiting.insert(id.clone(), n); }
                None => { store.waiting.remove(&id); }
            }
            go.push(id);
        }
    }
    // the ones that are done don't need to be counted as waiting until their time comes
    let done: Vec<String> = store.waiting.keys().filter(|id| !go.contains(id) && !JOBS.is_busy(id) && LIBRARY.get(id).map(|i| crate::web::job_needed(&i).is_none()).unwrap_or(true)).cloned().collect();
    for id in done {
        store.waiting.remove(&id);
        changed = true;
    }
    if !go.is_empty() {
        let n = JOBS.add(&go, "auto");
        tracing::info!("new videos: {n} added to the queue");
    }
    changed
}

/// For the settings page: how many new ones still wait for a subtitle to come out.
pub fn status() -> Value {
    if !on() {
        return Value::Null;
    }
    let s = STORE.lock();
    json!({"waiting": s.as_ref().map(|s| s.waiting.len()).unwrap_or(0)})
}

pub fn start() {
    std::thread::spawn(|| {
        let mut ignore = HashSet::new();
        std::thread::sleep(Duration::from_secs(20));
        loop {
            if !on() {
                // switched off: what comes meanwhile isn't new when it's switched on again
                if STORE.lock().take().is_some() {
                    let _ = std::fs::remove_file(file());
                }
            } else if LIBRARY.loaded() && LIBRARY.state.lock()["status"] == "ready" {
                let mut g = STORE.lock();
                match g.as_mut() {
                    None => {
                        let known: HashSet<String> = LIBRARY.all_ids().into_iter().collect();
                        tracing::info!("looking after new videos from now on ({} are here already)", known.len());
                        *g = Some(Store { known, ..Default::default() });
                        save(&g);
                    }
                    Some(s) => {
                        if look(s) {
                            save(&g);
                        }
                    }
                }
                drop(g);
                if something_new(&mut ignore) {
                    // read the library, then see to it right away
                    LIBRARY.refresh_async();
                    for _ in 0..200 {
                        std::thread::sleep(Duration::from_secs(3));
                        if LIBRARY.state.lock()["status"] == "ready" {
                            break;
                        }
                    }
                    continue;
                }
            }
            // (a change of the setting is noticed soon; Jellyfin is asked every five minutes)
            for _ in 0..30 {
                let was = on();
                std::thread::sleep(Duration::from_secs(10));
                if was != on() {
                    break;
                }
            }
        }
    });
}

fn save(s: &Option<Store>) {
    if let Some(s) = s {
        let _ = paths::write_atomic(&file(), &serde_json::to_vec(s).unwrap_or_default());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn looks_again_for_a_week_and_then_stops() {
        let (mut a, mut now, mut n) = (Again::default(), 0, 0);
        while let Some(x) = next_time(a, now) {
            (a, now, n) = (x, x.next, n + 1);
        }
        assert_eq!(n, AGAIN.len());
        assert!((7 * 24 * HOUR..9 * 24 * HOUR).contains(&now), "{}", now / HOUR);
    }
}
