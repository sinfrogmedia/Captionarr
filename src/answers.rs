//! Answers given on the page (this word is right, this timing is fine, do a deep sync…), each of which can be taken
//! back. Before an answer changes anything, a picture of how things were is taken; Undo puts exactly that back, and
//! refuses when something else changed the subtitle since.
use std::collections::VecDeque;
use std::path::{Path, PathBuf};

use parking_lot::Mutex;

use crate::history::{file_key, Entry, HISTORY};
use crate::jobs::{self, undo, JOBS};
use crate::library::LIBRARY;
use crate::{clip, subs, words};

struct Before {
    token: String,
    id: String,
    video: String,
    record: Option<Entry>,
    words: Option<Vec<u8>>,
    /// (subtitle, what was in it, its key then, made by the app, its key after the answer)
    file: Option<(PathBuf, Vec<u8>, String, bool, String)>,
    /// the answer put a job in the queue
    /// the job this answer put in the queue
    job: Option<String>,
}

static BEFORE: Mutex<VecDeque<Before>> = Mutex::new(VecDeque::new());

/// How things are now. `file`: the subtitle that is about to change.
fn before(id: &str, file: Option<&Path>) -> Result<Before, String> {
    let video = LIBRARY.get(id).ok_or("this video isn't in the library any more")?.path.ok_or("the folder of this video can't be reached")?;
    let file = match file {
        Some(p) => Some((p.to_path_buf(), std::fs::read(p).map_err(|e| format!("couldn't read the subtitle ({e})"))?, file_key(p), HISTORY.made_by_app(p), String::new())),
        None => None,
    };
    let mut b = [0u8; 8];
    rand::RngCore::fill_bytes(&mut rand::rng(), &mut b);
    Ok(Before { token: crate::auth::hex(&b), id: id.into(), record: HISTORY.find(&video, id), words: words::raw(id), video, file, job: None })
}

/// The answer is in: remember how it was. Returns what to hand to `undo`.
fn done(mut b: Before) -> String {
    if let Some(f) = &mut b.file {
        f.4 = file_key(&f.0);
    }
    let token = b.token.clone();
    let mut q = BEFORE.lock();
    q.push_back(b);
    while q.len() > 300 {
        q.pop_front();
    }
    token
}

fn free(id: &str) -> Result<(), String> {
    if JOBS.is_busy(id) { Err("this video is in the queue, so it can't be changed right now".into()) } else { Ok(()) }
}

/// "The timing is right", after moving the subtitle by `shift` ms (0: as it is).
pub fn right(id: &str, shift: i64) -> Result<String, String> {
    free(id)?;
    if shift == 0 {
        let b = before(id, None)?;
        LIBRARY.mark_synced(id, true).map_err(|e| e.to_string())?;
        return Ok(done(b));
    }
    if shift.abs() > 600_000 {
        return Err("that is too far to move a subtitle".into());
    }
    let it = LIBRARY.get(id).ok_or("this video isn't in the library any more")?;
    let sub = clip::subtitle_of(&it).ok_or("there is no subtitle next to this video")?;
    let b = before(id, Some(&sub))?;
    let mut f = subs::read_file(&sub).map_err(|e| format!("couldn't read the subtitle ({e})"))?;
    f.shift(shift);
    let name = sub.file_name().map(|f| f.to_string_lossy().to_string()).unwrap_or_default();
    let original = undo::keep(&b.file.as_ref().map(|f| f.1.clone()).unwrap_or_default()).map_err(|e| format!("couldn't keep a copy ({e})"))?;
    write(&sub, f.write(&|_| true).as_bytes())?;
    HISTORY.put(Entry {
        path: b.video.clone(), item_id: id.into(), title: it.title.clone(), how: "marked".into(),
        info: format!("moved {:+.1}s by hand", shift as f64 / 1000.0), subtitle: name.clone(), sub_key: file_key(&sub),
        shift_ms: Some(shift), ratio: Some(1.0), kind: "linear".into(), original, original_name: name, ..Default::default()
    });
    LIBRARY.rescan(id, false);
    refresh(&it);
    Ok(done(b))
}

/// An unclear word: `text` is the line as it should be, None when it's right. Returns (undo, how many are left).
pub fn word(id: &str, key: usize, text: Option<&str>) -> Result<(String, usize), String> {
    let sub = words::subtitle(id).ok_or("the subtitle was changed or replaced since it was read")?;
    let b = before(id, Some(&sub))?;
    let left = words::settle(id, key, text)?;
    Ok((done(b), left))
}

/// Put a job in the queue instead ("deep", "another").
pub fn job(id: &str, mode: &str) -> Result<String, String> {
    free(id)?;
    let mut b = before(id, None)?;
    if JOBS.add(&[id.to_string()], mode) == 0 {
        return Err("it couldn't be added to the queue".into());
    }
    b.job = JOBS.waiting_for(id);
    Ok(done(b))
}

/// Take an answer back.
pub fn undo(token: &str) -> Result<(), String> {
    let gone = "that was taken back already, or it's too long ago";
    // a video that is busy right now can still have its answer taken back afterwards
    let id = BEFORE.lock().iter().find(|b| b.token == token && b.job.is_none()).map(|b| b.id.clone());
    if let Some(id) = id {
        free(&id)?;
    }
    let b = {
        let mut q = BEFORE.lock();
        let i = q.iter().position(|b| b.token == token).ok_or(gone)?;
        q.remove(i).unwrap()
    };
    if let Some(job) = &b.job {
        return match JOBS.take_out(job) {
            true => Ok(()),
            false => Err("it was started already. When it's done, use Undo last sync on its page".into()),
        };
    }
    let mut record = b.record;
    if let Some((sub, data, key, made, after)) = &b.file {
        if file_key(sub) != *after {
            return Err("the subtitle was changed since, so it stays as it is".into());
        }
        if std::fs::read(sub).map(|now| now != *data).unwrap_or(true) {
            write(sub, data)?;
        }
        if let Some(r) = record.as_mut().filter(|r| r.sub_key == *key) {
            r.sub_key = file_key(sub);
        }
        if *made {
            HISTORY.same_again(sub);
        }
    }
    words::put_raw(&b.id, b.words.as_deref());
    HISTORY.put_back(&b.video, &b.id, record);
    LIBRARY.rescan(&b.id, false);
    if let (Some(_), Some(it)) = (&b.file, LIBRARY.get(&b.id)) {
        refresh(&it);
    }
    Ok(())
}

fn write(sub: &Path, data: &[u8]) -> Result<(), String> {
    let name = crate::auth::hex(&crate::web::sha1_bytes(sub.to_string_lossy().as_bytes())[..8]);
    let tmp = sub.with_file_name(format!(".captionarr-tmp-answer-{name}.{}", crate::library::ext_of(&sub.to_string_lossy())));
    std::fs::write(&tmp, data).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("couldn't write the subtitle ({e})")
    })?;
    jobs::swap(&tmp, sub)
}

/// Tell Jellyfin, without making the page wait for it.
fn refresh(it: &crate::library::Item) {
    let it = it.clone();
    std::thread::spawn(move || jobs::refresh_jellyfin(&it));
}
