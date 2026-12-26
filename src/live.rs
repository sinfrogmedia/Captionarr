//! What the picture reader is looking at right now, for the page's live view: the subtitle pictures of the episode
//! being read and, as the engine gets to them, the words it saw and where. Only kept in memory.
use std::collections::VecDeque;
use std::sync::Arc;

use parking_lot::Mutex;
use serde_json::{json, Value};

use crate::pgs::Picture;

pub struct Seen {
    pub text: String,
    /// left, top, right, bottom in picture pixels
    pub at: (i32, i32, i32, i32),
}

struct Item {
    seq: u64,
    n: usize,
    words: Vec<Seen>,
}

#[derive(Default)]
struct Live {
    /// goes up with every episode, so a picture's address is never reused
    run: u64,
    title: String,
    on: bool,
    phase: &'static str,
    done: usize,
    total: usize,
    pics: Arc<Vec<Picture>>,
    items: VecDeque<Item>,
    seq: u64,
    result: Value,
}

static LIVE: Mutex<Option<Live>> = Mutex::new(None);
const KEEP: usize = 24;

/// A new episode is about to be read.
pub fn begin(title: &str) {
    let mut g = LIVE.lock();
    let (run, seq) = g.as_ref().map(|l| (l.run + 1, l.seq)).unwrap_or((chrono::Utc::now().timestamp() as u64, 0));
    *g = Some(Live { run, seq, title: title.into(), on: true, phase: "Getting the pictures", ..Default::default() });
}

pub fn pictures(p: &Arc<Vec<Picture>>) {
    if let Some(l) = LIVE.lock().as_mut().filter(|l| l.on) {
        l.pics = p.clone();
    }
}

pub fn phase(name: &'static str, total: usize) {
    if let Some(l) = LIVE.lock().as_mut().filter(|l| l.on) {
        (l.phase, l.done, l.total) = (name, 0, total);
    }
}

/// The engine is through with picture `n`.
pub fn seen(n: usize, words: Vec<Seen>) {
    if let Some(l) = LIVE.lock().as_mut().filter(|l| l.on) {
        l.done = (l.done + 1).min(l.total);
        if words.is_empty() {
            return;
        }
        l.seq += 1;
        l.items.push_back(Item { seq: l.seq, n, words });
        while l.items.len() > KEEP {
            l.items.pop_front();
        }
    }
}

/// Done with the episode: `lines` read and `unclear` words left, or None when it didn't work out.
pub fn end(result: Option<(usize, usize)>) {
    if let Some(l) = LIVE.lock().as_mut() {
        l.on = false;
        l.phase = "Done";
        l.result = result.map(|(lines, unclear)| json!({"lines": lines, "unclear": unclear})).unwrap_or(Value::Null);
    }
}

/// For the page: the state, and what was read since `after`.
pub fn state(after: u64) -> Value {
    let g = LIVE.lock();
    let Some(l) = g.as_ref() else { return json!({"run": 0, "on": false}) };
    let items: Vec<Value> = l.items.iter().filter(|i| i.seq > after).filter_map(|i| {
        let p = l.pics.get(i.n)?;
        let (w, h) = (p.width.max(1) as f64, p.height.max(1) as f64);
        let pct = |v: i32, of: f64| (v as f64 / of * 10_000.0).round() / 100.0;
        let words: Vec<Value> = i.words.iter().map(|x| json!({"t": x.text, "x": pct(x.at.0, w), "y": pct(x.at.1, h),
            "w": pct(x.at.2 - x.at.0, w), "h": pct(x.at.3 - x.at.1, h)})).collect();
        Some(json!({"seq": i.seq, "n": i.n, "w": p.width, "h": p.height, "start": p.start, "words": words}))
    }).collect();
    json!({"run": l.run, "on": l.on, "title": l.title, "phase": l.phase, "done": l.done, "total": l.total, "seq": l.seq, "items": items, "result": l.result})
}

/// Picture `n` of the episode, light letters on black, as a PNG.
pub fn png(run: u64, n: usize) -> Option<Vec<u8>> {
    let pics = LIVE.lock().as_ref().filter(|l| l.run == run)?.pics.clone();
    picture_png(pics.get(n)?)
}

pub fn picture_png(p: &Picture) -> Option<Vec<u8>> {
    let mut out = vec![];
    let px: Vec<u8> = p.gray.iter().map(|v| 255 - v).collect();
    image::ImageEncoder::write_image(image::codecs::png::PngEncoder::new(&mut out), &px, p.width as u32, p.height as u32, image::ExtendedColorType::L8).ok()?;
    Some(out)
}
