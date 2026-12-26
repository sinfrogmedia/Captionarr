//! What a result really means, in plain words. Jobs and sync records store one long sentence; the page needs to
//! know whether it was good, needs a look, failed or changed nothing — and must never show "Synced" for something
//! that was left as it was. This is the only place that decides it, so the library, the queue and the filters agree.
use regex::Regex;
use serde_json::{json, Value};
use std::sync::LazyLock;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Good,
    /// finished, but a person should check it
    Look,
    Failed,
    /// nothing was changed, or nothing was promised (skipped, left as is, cancelled)
    Neutral,
}

impl State {
    pub fn name(self) -> &'static str {
        match self {
            State::Good => "good",
            State::Look => "look",
            State::Failed => "failed",
            State::Neutral => "neutral",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Outcome {
    pub state: State,
    pub label: String,
    /// why, without the file name; may be empty
    pub why: String,
}

impl Outcome {
    pub fn json(&self) -> Value {
        json!({"state": self.state.name(), "label": self.label, "why": self.why})
    }
}

/// The words and times come from the video's own (picture) subtitle: the most trustworthy result there is.
const FROM_DISC: &str = "Read from the disc's own subtitle";

/// The video's own text subtitle, saved next to it.
const FROM_INSIDE: &str = "Taken from inside the video";

const EXT: &str = r"\.(?:srt|ass|ssa|vtt|sup)";
static RESULT_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(&format!(r"^(?:Synced|Downloaded \+ synced): [^;]*?{EXT}(?: from (.+?))? \((.*)\)(.*)$")).unwrap());
static FILE_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(&format!(r"(^|; |: |\(|Exported |Downloaded |Saved |, )[^;:(]*?(?:\([^)]*\)[^;:(]*?)*{EXT}\b(: )?")).unwrap());

fn upper_first(s: &str) -> String {
    let mut c = s.chars();
    c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default()
}

/// The reason, unless the label already says all of it.
fn why(label: &str, msg: &str) -> String {
    match label {
        "Cancelled" if msg == "Cancelled" => return String::new(),
        "No other one found, kept yours" => return msg.split_once(" — ").map(|x| upper_first(x.1)).unwrap_or_default(),
        "No subtitle found" if msg.ends_with("on any source") => return "None of your sources had one".into(),
        "Downloaded, not synced" if msg.ends_with("(not synced)") => return "Press Sync only to check its timing".into(),
        "Skipped — already has a subtitle" => return "Delete the current one first to get a new one".into(),
        FROM_INSIDE => return msg.rsplit_once(" (").map(|x| upper_first(x.1.trim_end_matches(')'))).unwrap_or_default(),
        FROM_DISC if msg.starts_with("Read the picture subtitle") => return msg.split_once(" — ").map(|x| upper_first(x.1)).unwrap_or_default(),
        "Undone" => return "The subtitle is as it was before the last change".into(),
        _ => {}
    }
    let text = reason(msg.strip_prefix("No subtitle found on any source").map(|r| r.trim_start_matches([' ', '—'])).unwrap_or(msg));
    let text = text.trim_start_matches("Already in sync — ").to_string();
    let text = upper_first(text.strip_prefix("The subtitle · ").unwrap_or(&text));
    match text.strip_prefix(label) {
        Some(rest) => upper_first(rest.trim_start_matches([' ', '—', ':', '·'])),
        None => text,
    }
}

/// The sentence without file names and the parts the label already says.
fn reason(msg: &str) -> String {
    let m = msg.replace(" ⚠ low — check it", "").replace(" ⚠ not sure — check it", "").replace(" ⚠", "");
    let text = match RESULT_RE.captures(&m) {
        // one file: "Synced: NAME.srt (info) · extra"
        Some(c) if !c[2].contains("; ") => {
            let from = c.get(1).map(|s| format!("from {} · ", s.as_str())).unwrap_or_default();
            format!("{from}{}{}", &c[2], &c[3])
        }
        _ => FILE_RE.replace_all(&m, |c: &regex::Captures| if c.get(2).is_some() { c[1].to_string() } else { format!("{}the subtitle", &c[1]) }).to_string(),
    };
    let text = text.trim().trim_start_matches("left as is — ").trim_start_matches("Synced: ").trim_start_matches("Downloaded + synced: ");
    upper_first(text)
}

/// status: done | failed | cancelled. `verdict`: what the sync itself concluded, when it says so.
fn classify(status: &str, msg: &str, warn: bool, verdict: Option<State>) -> (State, &'static str) {
    let low = msg.to_lowercase();
    let has = |s: &str| low.contains(s);
    if status == "cancelled" {
        return (State::Neutral, "Cancelled");
    }
    if status == "failed" && has("tries again by itself") {
        return (State::Neutral, "No subtitle yet");
    }
    if status == "failed" {
        let label = if has("no subtitle found") { "No subtitle found" }
            else if has("took away") { "Wrong subtitle taken away" }
            else if has("undo") { "Not undone" }
            else if has("doesn't match this video") || has("none fit this video") { "Doesn't match this video" }
            else if has("scrambled") { "Subtitle file is scrambled" }
            else if has("file itself is damaged") { "The video is damaged" }
            else if has("free space") { "Not enough free space" }
            else if has("is in use") { "File is in use" }
            else { "Failed" };
        return (State::Failed, label);
    }
    // nothing was done: say so, whatever the message starts with
    if low.starts_with("already has a subtitle") {
        return (State::Neutral, "Skipped — already has a subtitle");
    }
    if low.starts_with("has a picture subtitle") {
        return (State::Neutral, "Skipped — picture subtitle");
    }
    if low.starts_with("kept the subtitle") {
        return (State::Neutral, "No other one found, kept yours");
    }
    if has("nothing to remove") || has("nothing to do") || low.starts_with("nothing to undo") {
        return (State::Neutral, "Nothing to do");
    }
    if low.starts_with("left unchanged") {
        return (State::Look, "Left unchanged");
    }
    if low.starts_with("converted") {
        return (State::Good, "Converted to .srt");
    }
    if low.starts_with("undone") {
        return (State::Neutral, "Undone");
    }
    if low.starts_with("saved the subtitle that is inside") {
        return (State::Good, FROM_INSIDE);
    }
    if low.starts_with("read the picture subtitle") || has("from the disc's own") {
        return (if warn { State::Look } else { State::Good }, FROM_DISC);
    }
    let unchanged = has("left as is") || has("already in sync") || has("left unchanged");
    let state = match verdict {
        // a flag on the job still counts when the verdict is good
        Some(State::Good) if warn => State::Look,
        Some(s) => s,
        None if warn || has("⚠") || has("too little to trust") => State::Look,
        None if unchanged && !has("already in sync") => State::Neutral,
        None => State::Good,
    };
    let look = state == State::Look;
    if has("not synced)") {
        return (if state == State::Good { State::Neutral } else { state }, "Downloaded, not synced");
    }
    let label = if has("the video has the wrong name") {
        "Right subtitle, but the video has the wrong name"
    } else if unchanged {
        if state == State::Good { "Already in sync" } else { "Left as is" }
    } else if low.starts_with("downloaded + synced") {
        if look { "Downloaded — check the timing" } else { "Downloaded and synced" }
    } else if low.starts_with("synced") {
        if look { "Synced — check the timing" } else { "Synced" }
    } else if low.starts_with("took") {
        "Built-in subtitles taken out"
    } else if low.starts_with("languages changed") {
        "Languages changed"
    } else if low.starts_with("exported") {
        "Exported"
    } else if low.starts_with("removed") {
        "Removed built-in subtitles"
    } else if look {
        "Needs a look"
    } else {
        "Done"
    };
    (state, label)
}

/// `full` = with the reason; without it only state and label are worked out (for counting thousands of videos).
fn of(status: &str, msg: &str, warn: bool, verdict: Option<(State, String)>, full: bool) -> Outcome {
    let (state, label) = classify(status, msg, warn, verdict.as_ref().map(|v| v.0));
    let why = match verdict {
        Some((_, w)) if !w.is_empty() && state != State::Good => upper_first(&w),
        _ if !full => String::new(),
        _ => why(label, msg),
    };
    Outcome { state, label: label.into(), why }
}

/// The verdict stored with a job or sync record, if there is one ("verdict" + optional "reason").
fn verdict_of(v: &Value) -> Option<(State, String)> {
    let s = v["verdict"].as_str()?;
    let state = match s {
        "" => return None,
        "good" | "ok" | "sure" | "confirmed" => State::Good,
        "failed" | "bad" => State::Failed,
        "unchanged" | "skipped" => State::Neutral,
        _ => State::Look,
    };
    let why = ["reason", "verdict_reason", "why"].iter().find_map(|k| v[*k].as_str()).unwrap_or("").to_string();
    Some((state, why))
}

/// A finished job (as the queue lists it).
pub fn of_job(j: &Value) -> Outcome {
    of(j["status"].as_str().unwrap_or(""), j["message"].as_str().unwrap_or(""), j["warn"] == true, verdict_of(j), true)
}

/// The same, only the state.
pub fn state_of_job(j: &Value) -> State {
    of(j["status"].as_str().unwrap_or(""), j["message"].as_str().unwrap_or(""), j["warn"] == true, verdict_of(j), false).state
}

/// A sync record (history.json), as `history::public` gives it.
fn of_record(y: &Value, full: bool) -> Outcome {
    let info = y["info"].as_str().unwrap_or("");
    let how = y["how"].as_str().unwrap_or("");
    if y["changed"] == true {
        return Outcome { state: State::Neutral, label: "Subtitle replaced since the last sync".into(), why: String::new() };
    }
    match how {
        "removed" => Outcome { state: State::Neutral, label: "Wrong subtitle taken away".into(), why: "It was for something else. Undo brings it back".into() },
        "picture" | "ocr" => {
            let o = of("done", info, false, verdict_of(y), full);
            Outcome { state: if o.state == State::Look { State::Look } else { State::Good }, label: FROM_DISC.into(), why: o.why }
        }
        "builtin" => Outcome { state: State::Good, label: FROM_INSIDE.into(), why: String::new() },
        "converted" => Outcome { state: State::Neutral, label: "Converted, timing not checked".into(), why: String::new() },
        "marked" => Outcome { state: State::Good, label: "Marked as fine".into(), why: String::new() },
        "checked" => {
            let msg = if info.contains("as is") || info.contains("in sync") { info.to_string() } else { format!("left as is — {info}") };
            of("done", &msg, false, verdict_of(y), full)
        }
        _ => {
            let mut o = of("done", info, false, verdict_of(y), full);
            if o.label == "Done" || o.label == "Needs a look" {
                o.label = match (o.state, how) {
                    (State::Look, _) => "Synced — check the timing",
                    (_, "deep") => "Deep-synced",
                    (_, "downloaded") => "Downloaded",
                    _ => "Synced",
                }
                .into();
            }
            o
        }
    }
}

/// Finished jobs summed up for a person: "115 read from the disc, 51 already fine, 4 need a look".
pub fn tally<'a>(jobs: impl Iterator<Item = &'a Value>) -> Vec<Value> {
    const ORDER: &[(&str, State)] = &[
        ("read from the disc", State::Good), ("taken from inside the video", State::Good), ("downloaded and synced", State::Good), ("synced", State::Good), ("exported", State::Good),
        ("languages changed", State::Good), ("converted", State::Good), ("already fine", State::Good), ("done", State::Good), ("downloaded, not synced", State::Neutral), ("already had a subtitle", State::Neutral),
        ("left as they were", State::Neutral), ("undone", State::Neutral), ("cancelled", State::Neutral), ("will be tried again", State::Neutral), ("need a look", State::Look),
        ("without any subtitle found", State::Failed), ("failed", State::Failed),
    ];
    let mut n = vec![0u32; ORDER.len()];
    for j in jobs {
        let o = of(j["status"].as_str().unwrap_or(""), j["message"].as_str().unwrap_or(""), j["warn"] == true, verdict_of(j), false);
        let text = match (o.state, o.label.as_str()) {
            (State::Look, _) => "need a look",
            (State::Failed, "No subtitle found") => "without any subtitle found",
            (State::Failed, _) => "failed",
            (_, "No subtitle yet") => "will be tried again",
            (_, "Cancelled") => "cancelled",
            (_, "Undone") => "undone",
            (_, "Already in sync") => "already fine",
            (_, l) if l.starts_with("Skipped") => "already had a subtitle",
            (_, "Left as is" | "Left unchanged" | "Nothing to do" | "No other one found, kept yours") => "left as they were",
            (_, "Converted to .srt") => "converted",
            (_, FROM_DISC) => "read from the disc",
            (_, FROM_INSIDE) => "taken from inside the video",
            (_, "Downloaded and synced") => "downloaded and synced",
            (_, "Downloaded, not synced") => "downloaded, not synced",
            (_, "Exported" | "Built-in subtitles taken out" | "Removed built-in subtitles") => "exported",
            (_, "Languages changed") => "languages changed",
            (_, "Synced") => "synced",
            _ => "done",
        };
        n[ORDER.iter().position(|x| x.0 == text).unwrap_or(0)] += 1;
    }
    ORDER.iter().zip(n).filter(|(_, n)| *n > 0).map(|((t, s), n)| json!({"n": n, "text": match *t { "need a look" if n == 1 => "needs a look", "left as they were" if n == 1 => "left as it was", t => t }, "state": s.name()})).collect()
}

/// Only the state, for counting thousands of videos quickly.
pub fn state_of_item(last: Option<&Value>, synced: Option<&Value>) -> Option<State> {
    item(last, synced, false).map(|o| o.state)
}

/// What to show for a library item: the newer of its last job (this session) and its sync record. None = nothing yet.
pub fn of_item(last: Option<&Value>, synced: Option<&Value>) -> Option<Outcome> {
    item(last, synced, true)
}

fn item(last: Option<&Value>, synced: Option<&Value>, full: bool) -> Option<Outcome> {
    let marked_after = |l: &Value| {
        synced.map(|y| y["how"] == "marked" && y["time"].as_str().unwrap_or("") >= l["time"].as_str().unwrap_or("")).unwrap_or(false)
    };
    if let Some(l) = last.filter(|l| l.is_object()) {
        if !marked_after(l) {
            let status = if l["ok"] == true { "done" } else { "failed" };
            let o = of(status, l["message"].as_str().unwrap_or(""), l["warn"] == true, verdict_of(l), full);
            // "skipped"/"exported" says nothing about the timing: a sync record says more
            let about_timing = o.label.contains("ync") || o.label == "Left as is" || o.state == State::Look || o.state == State::Failed;
            if about_timing || synced.is_none() {
                return Some(o);
            }
        }
    }
    synced.filter(|y| y.is_object()).map(|y| of_record(y, full))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fruitless_search_changes_nothing() {
        let last = json!({"ok": true, "message": "Kept the subtitle that was there — No subtitle found on any source", "time": "12-25 21:15"});
        assert_eq!(of_item(Some(&last), None).unwrap().state, State::Neutral);
        let weak = json!({"how": "synced", "time": "2026-12-24 20:00", "changed": false, "info": "shifted +2.00s, speech match 12% → 41% ⚠ low — check it"});
        assert_eq!(of_item(Some(&last), Some(&weak)).unwrap().state, State::Look, "a doubtful one stays doubtful");
    }

    fn o(status: &str, msg: &str, warn: bool) -> Outcome {
        of(status, msg, warn, None, true)
    }

    // the messages below are real ones from the queue
    #[test]
    fn left_as_is_is_never_called_synced() {
        let r = o("done", "Synced: A Certain Scientific Railgun - S02E024 - Eternal Party - HDTV-1080p.en.ass (left as is — a -151s shift only moved speech match 45% → 49%, too little to trust ⚠ low — check it)", true);
        assert_eq!((r.state, r.label.as_str()), (State::Look, "Left as is"));
        assert_eq!(r.why, "A -151s shift only moved speech match 45% → 49%, too little to trust");
        let r = o("done", "Synced: X (2000).en.srt (left as is — no better position found (speech match 66%))", false);
        assert_eq!((r.state, r.label.as_str(), r.why.as_str()), (State::Neutral, "Left as is", "No better position found (speech match 66%)"));
    }

    /// Messages of the new sync and picture code.
    #[test]
    fn version_two_messages() {
        let r = o("done", "Synced: Movie (1999).en.srt (already in sync — clear match with the speech)", false);
        assert_eq!((r.state, r.label.as_str(), r.why.as_str()), (State::Good, "Already in sync", "Clear match with the speech"));
        let r = o("done", "Synced: a.en.srt (shifted +0.52s, only a faint match with the speech ⚠ not sure — check it)", true);
        assert_eq!((r.state, r.why.as_str()), (State::Look, "Shifted +0.52s, only a faint match with the speech"));
        let r = o("done", "Read the picture subtitle as text: Black Clover - S01E01.en.srt", false);
        assert_eq!((r.state, r.label.as_str(), r.why.as_str()), (State::Good, FROM_DISC, ""));
        assert_eq!(o("done", "Undone: a.en.srt is as it was before the last change (moved back)", false).state, State::Neutral);
        assert_eq!(o("failed", "Can't undo — it was moved line by line, and the original wasn't kept", false).label, "Not undone");
        let r = o("failed", "No subtitle found on any source — not all could be asked, so try again later: SubDL", false);
        assert_eq!((r.label.as_str(), r.why.as_str()), ("No subtitle found", "Not all could be asked, so try again later: SubDL"));
        let rec = json!({"how": "picture", "info": "read from the picture subtitle", "time": "2026-12-24 20:00", "changed": false});
        assert_eq!(of_item(None, Some(&rec)).unwrap().label, FROM_DISC);
    }

    #[test]
    fn low_match_needs_a_look() {
        let r = o("done", "Synced: 28 Days (2000) Bluray-1080p.en.srt (shifted +0.00s, speech match 36% → 36% ⚠ low — check it)", true);
        assert_eq!((r.state, r.label.as_str(), r.why.as_str()), (State::Look, "Synced — check the timing", "Shifted +0.00s, speech match 36% → 36%"));
        let r = o("done", "Downloaded + synced: Late Movie (2020).en.srt from Test (shifted -4.00s, speech match 71% → 89%) · removed the picture subtitle Late Movie (2020).en.sup", false);
        assert_eq!((r.state, r.label.as_str()), (State::Good, "Downloaded and synced"));
        assert!(r.why.starts_with("From Test · shifted -4.00s"), "{}", r.why);
    }

    #[test]
    fn failures_and_skips() {
        let r = o("failed", "50 States of Fright - S01E012 - Destino (Florida) (1) WEBRip-720p.en.srt: doesn't match this video — only 26% of its lines are said in it (wrong episode or version?); left unchanged", true);
        assert_eq!((r.state, r.label.as_str()), (State::Failed, "Doesn't match this video"));
        assert!(r.why.starts_with("Only 26% of its lines"), "{}", r.why);
        let r = o("failed", "The video file itself is damaged, around minute 17 — original left unchanged, because a new copy would miss a piece. Downloading the video again fixes that", false);
        assert_eq!((r.state, r.label.as_str()), (State::Failed, "The video is damaged"));
        eprintln!("{}", r.why);
        let r = o("failed", "Movie (1999).en.sup stays — Tried 3 subtitles — none fit this video (not all sources could be asked: OpenSubtitles: daily download limit reached, asking again after 18:59). Tries again by itself at 19:04", false);
        eprintln!("{}", r.why);
        assert!(r.why.ends_with("Tries again by itself at 19:04"), "{}", r.why);
        assert_eq!((r.state, r.label.as_str()), (State::Neutral, "No subtitle yet"));
        let r = o("failed", "No subtitle found on any source", false);
        assert_eq!((r.label.as_str(), r.why.as_str()), ("No subtitle found", "None of your sources had one"));
        let r = o("done", "Already has a subtitle (Movie (1999).en.srt) — delete it first to get a new one", false);
        assert_eq!(r.state, State::Neutral);
        assert_eq!(o("done", "Downloaded Movie (1999).en.srt (not synced)", false).state, State::Neutral);
        assert_eq!(o("done", "Left unchanged — its English subtitle is a picture subtitle", true).state, State::Look);
        assert_eq!(o("cancelled", "Cancelled", false), Outcome { state: State::Neutral, label: "Cancelled".into(), why: String::new() });
    }

    #[test]
    fn verdicts_win_but_flags_still_count() {
        let v = |s, w: &str| Some((s, w.to_string()));
        assert_eq!(of("done", "Synced: a.en.srt (shifted +1s)", false, v(State::Look, "only half the lines were confirmed"), true).why, "Only half the lines were confirmed");
        assert_eq!(of("done", "Synced: a.en.srt (left as is — already right)", false, v(State::Good, ""), true).label, "Already in sync");
        assert_eq!(of("done", "Synced: a.en.srt (shifted +1s)", true, v(State::Good, ""), true).state, State::Look);
    }

    #[test]
    fn a_whole_show_summed_up() {
        let j = |n: usize, msg: &str, warn: bool| vec![json!({"status": "done", "warn": warn, "message": msg}); n];
        let all = [j(115, "Exported X - S01E01.en.srt, read from the disc's own subtitle", false), j(51, "Synced: X.en.srt (left as is — no better position found (speech match 66%))", false),
                   j(4, "Synced: X.en.srt (shifted +1s, speech match 30% → 31% ⚠ low — check it)", true)].concat();
        let text = |v: Vec<Value>| v.iter().map(|x| format!("{} {}", x["n"], x["text"].as_str().unwrap())).collect::<Vec<_>>().join(", ");
        // "left as is" isn't called fine; "already in sync" is
        assert_eq!(text(tally(all.iter())), "115 read from the disc, 51 left as they were, 4 need a look");
        let mut sure = all.clone();
        sure[115..166].iter_mut().for_each(|j| j["message"] = json!("Synced: X.en.srt (already in sync — clear match with the speech)"));
        assert_eq!(text(tally(sure.iter())), "115 read from the disc, 51 already fine, 4 need a look");
    }

    #[test]
    fn items() {
        let look = json!({"ok": true, "warn": true, "message": "Synced: a.en.srt (shifted +1s, speech match 30% → 40%)", "time": "2026-12-24 20:00"});
        let rec = json!({"how": "synced", "info": "shifted +1s, speech match 30% → 40% ⚠ low — check it", "time": "2026-12-24 20:00", "changed": false});
        assert_eq!(of_item(Some(&look), Some(&rec)).unwrap().state, State::Look);
        assert_eq!(of_item(None, Some(&rec)).unwrap().label, "Synced — check the timing");
        let marked = json!({"how": "marked", "info": "", "time": "2026-12-24 20:05", "changed": false});
        assert_eq!(of_item(Some(&look), Some(&marked)).unwrap().state, State::Good);
        let mut c = rec.clone();
        c["changed"] = json!(true);
        assert_eq!(of_item(None, Some(&c)).unwrap().state, State::Neutral);
        let skip = json!({"ok": true, "message": "Already has a subtitle (a.en.srt) — delete it first", "time": "2026-12-24 21:00"});
        assert_eq!(of_item(Some(&skip), Some(&rec)).unwrap().state, State::Look, "a skip must not hide an older warning");
        assert!(of_item(None, None).is_none());
    }
}
