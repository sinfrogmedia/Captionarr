//! Running counts of what Captionarr has done (stats.json in the data folder).
use parking_lot::Mutex;
use serde_json::{json, Map, Value};

use crate::paths;

const KEEP_DAYS: usize = 120;
const COUNTERS: &[&str] = &["downloaded", "synced", "failed", "not_found"];

fn blank() -> Value {
    let mut m = Map::new();
    for c in COUNTERS {
        m.insert(c.to_string(), json!(0));
    }
    for (k, v) in [("by_source", json!({})), ("sync_seconds", json!(0)), ("shift_abs", json!(0.0)),
                   ("shift_n", json!(0)), ("match_before", json!(0.0)), ("match_after", json!(0.0)),
                   ("match_n", json!(0)), ("low_match", json!(0))] {
        m.insert(k.to_string(), v);
    }
    Value::Object(m)
}

fn today() -> String {
    chrono::Local::now().format("%Y-%m-%d").to_string()
}

fn fill(v: &mut Value) {
    if let (Some(o), Value::Object(b)) = (v.as_object_mut(), blank()) {
        for (k, d) in b {
            o.entry(k).or_insert(d);
        }
    }
}

fn add(v: &mut Value, key: &str, n: f64) {
    let cur = v[key].as_f64().unwrap_or(0.0) + n;
    v[key] = if v[key].is_f64() || n.fract() != 0.0 { json!(cur) } else { json!(cur as i64) };
}

pub struct Stats {
    data: Mutex<Value>,
}

pub static STATS: std::sync::LazyLock<Stats> = std::sync::LazyLock::new(Stats::load);

impl Stats {
    fn load() -> Stats {
        let mut data = json!({"since": today(), "total": blank(), "days": {}, "quotas": {}});
        if let Ok(b) = std::fs::read(paths::file("stats.json")) {
            if let Ok(Value::Object(saved)) = serde_json::from_slice::<Value>(&b) {
                for (k, v) in saved {
                    data[k] = v;
                }
                fill(&mut data["total"]);
            }
        }
        Stats { data: Mutex::new(data) }
    }

    fn save(data: &mut Value) {
        if let Some(days) = data["days"].as_object_mut() {
            let mut keys: Vec<String> = days.keys().cloned().collect();
            keys.sort();
            if keys.len() > KEEP_DAYS {
                for k in &keys[..keys.len() - KEEP_DAYS] {
                    days.remove(k);
                }
            }
        }
        if cfg!(test) {
            return; // not into the real numbers of whoever runs the tests
        }
        let _ = paths::write_atomic(&paths::file("stats.json"), data.to_string().as_bytes());
    }

    fn update(&self, f: impl Fn(&mut Value)) {
        let mut d = self.data.lock();
        let t = today();
        if !d["days"].get(&t).is_some() {
            d["days"][&t] = blank();
        }
        fill(&mut d["days"][&t]);
        f(&mut d["total"]);
        f(&mut d["days"][&t]);
        Self::save(&mut d);
    }

    pub fn downloaded(&self, source: &str) {
        self.update(|b| {
            add(b, "downloaded", 1.0);
            let n = b["by_source"][source].as_i64().unwrap_or(0) + 1;
            b["by_source"][source] = json!(n);
        });
    }

    pub fn synced(&self, shift: Option<f64>, seconds: u64, before: Option<f64>, after: Option<f64>, low: bool) {
        self.update(|b| {
            add(b, "synced", 1.0);
            if let Some(a) = after {
                add(b, "match_after", a);
                add(b, "match_before", before.unwrap_or(a));
                add(b, "match_n", 1.0);
            }
            if low {
                add(b, "low_match", 1.0);
            }
            add(b, "sync_seconds", seconds as f64);
            if let Some(s) = shift {
                add(b, "shift_abs", s.abs());
                add(b, "shift_n", 1.0);
            }
        });
    }

    pub fn failed(&self, not_found: bool) {
        self.update(|b| add(b, if not_found { "not_found" } else { "failed" }, 1.0));
    }

    pub fn quota(&self, source: &str, remaining: Option<i64>, reset: Option<String>, exhausted: bool) {
        let mut d = self.data.lock();
        d["quotas"][source] = json!({"remaining": remaining, "reset": reset, "exhausted": exhausted,
                                     "updated": chrono::Local::now().format("%Y-%m-%d %H:%M").to_string()});
        Self::save(&mut d);
    }

    pub fn snapshot(&self) -> Value {
        let mut data = self.data.lock().clone();
        let t = today();
        let mut td = data["days"].get(&t).cloned().unwrap_or_else(blank);
        fill(&mut td);
        data["today"] = td;
        let mut hist = vec![];
        for i in (0..14).rev() {
            let d = (chrono::Local::now() - chrono::Duration::days(i)).format("%Y-%m-%d").to_string();
            let v = data["days"].get(&d).cloned().unwrap_or(json!({}));
            let g = |k: &str| v[k].as_i64().unwrap_or(0);
            hist.push(json!({"day": d, "downloaded": g("downloaded"), "synced": g("synced"),
                             "failed": g("failed") + g("not_found")}));
        }
        data["history"] = json!(hist);
        // "none left" is over once the time for new ones has come
        if let Some(q) = data["quotas"].as_object_mut() {
            let past = |t: &str| chrono::DateTime::parse_from_rfc3339(t).map(|t| t <= chrono::Utc::now()).unwrap_or(false);
            q.retain(|_, v| !v["reset"].as_str().map(past).unwrap_or(false));
        }
        if let Some(o) = data.as_object_mut() {
            o.remove("days");
        }
        data
    }
}
