//! Deep sync's line-by-line retiming: match the subtitle's words to the words heard in the video, then move
//! each line to when its words are spoken. Only timestamps change. (Port of the tested Python version.)
use regex::Regex;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::LazyLock;

use crate::subs::{Format, SubFile};

const OUTLIER: f64 = 2.0; // s: a line whose shift is this far from its (agreeing) neighbours' isn't trusted
const JUMP: f64 = 2.0; // s: shifts differing more than this between matched lines = a cut between them
pub const MIN_COVERAGE: f64 = 0.30; // below this share of matched lines the subtitle doesn't belong to the video

static TAG: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\{[^}]*\}|<[^>]+>").unwrap());
static CUE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\[[^\]]*\]|\([^)]*\)|^\s*[-–—]?\s*\p{Lu}[\p{Lu}0-9 .'&-]{1,24}:\s*").unwrap());
static WORD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[\p{L}\p{M}\p{N}]+").unwrap());

/// Normalised words of one subtitle line (sound cues, speaker labels and formatting removed).
pub fn words_of(text: &str) -> Vec<String> {
    let t = text.replace("\\N", "\n").replace("\\n", "\n");
    let t = TAG.replace_all(&t, " ");
    let t: String = t.split('\n').map(|l| CUE.replace_all(l, " ").to_string()).collect::<Vec<_>>().join("\n");
    tokens(&t)
}

/// The words of a text, without apostrophes ("dont"). In writing without spaces every character counts as one.
pub fn tokens(t: &str) -> Vec<String> {
    let solo = |c: char| matches!(c as u32, 0x0E00..=0x0EFF | 0x3040..=0x30FF | 0x3400..=0x9FFF | 0xF900..=0xFAFF);
    let t = t.to_lowercase().replace(['’', '‘', '\''], "");
    let mut out = vec![];
    for m in WORD.find_iter(&t) {
        let mut w = String::new();
        for c in m.as_str().chars() {
            if solo(c) {
                if !w.is_empty() {
                    out.push(std::mem::take(&mut w));
                }
                out.push(c.to_string());
            } else {
                w.push(c);
            }
        }
        if !w.is_empty() {
            out.push(w);
        }
    }
    out
}

pub fn norm(w: &str) -> String {
    let w = w.to_lowercase().replace(['’', '\''], "");
    WORD.find_iter(&w).map(|m| m.as_str()).collect()
}

/// Longest chain of pairs increasing in both values (pairs sorted by the first).
fn lis(pairs: &[(usize, usize)]) -> Vec<(usize, usize)> {
    let mut tails: Vec<usize> = vec![];
    let mut tails_idx: Vec<usize> = vec![];
    let mut prev: Vec<Option<usize>> = vec![None; pairs.len()];
    for (k, &(_, j)) in pairs.iter().enumerate() {
        let p = tails.partition_point(|&t| t < j);
        if p == tails.len() {
            tails.push(j);
            tails_idx.push(k);
        } else {
            tails[p] = j;
            tails_idx[p] = k;
        }
        prev[k] = if p > 0 { Some(tails_idx[p - 1]) } else { None };
    }
    let mut out = vec![];
    let mut k = tails_idx.last().copied();
    while let Some(i) = k {
        out.push(pairs[i]);
        k = prev[i];
    }
    out.reverse();
    out
}

/// difflib-style matching blocks (recursive longest common run), no junk heuristics.
fn matching_blocks(a: &[String], b: &[String]) -> Vec<(usize, usize, usize)> {
    let mut b2j: HashMap<&str, Vec<usize>> = HashMap::new();
    for (j, w) in b.iter().enumerate() {
        b2j.entry(w.as_str()).or_default().push(j);
    }
    let mut out = vec![];
    let mut stack = vec![(0usize, a.len(), 0usize, b.len())];
    while let Some((alo, ahi, blo, bhi)) = stack.pop() {
        // longest match in a[alo..ahi], b[blo..bhi]
        let (mut bi, mut bj, mut bk) = (alo, blo, 0usize);
        let mut j2len: HashMap<usize, usize> = HashMap::new();
        for (i, w) in a.iter().enumerate().take(ahi).skip(alo) {
            let mut new: HashMap<usize, usize> = HashMap::new();
            if let Some(js) = b2j.get(w.as_str()) {
                for &j in js {
                    if j < blo {
                        continue;
                    }
                    if j >= bhi {
                        break;
                    }
                    let k = j.checked_sub(1).and_then(|p| j2len.get(&p)).copied().unwrap_or(0) + 1;
                    new.insert(j, k);
                    if k > bk {
                        bi = i + 1 - k;
                        bj = j + 1 - k;
                        bk = k;
                    }
                }
            }
            j2len = new;
        }
        if bk > 0 {
            out.push((bi, bj, bk));
            if alo < bi && blo < bj {
                stack.push((alo, bi, blo, bj));
            }
            if bi + bk < ahi && bj + bk < bhi {
                stack.push((bi + bk, ahi, bj + bk, bhi));
            }
        }
    }
    out.sort();
    out
}

/// In-order word matches between a (subtitle words) and b (transcript words).
pub fn match_words(a: &[String], b: &[String]) -> Vec<(usize, usize)> {
    const N: usize = 3;
    fn grams(seq: &[String]) -> HashMap<Vec<&str>, Vec<usize>> {
        let mut d: HashMap<Vec<&str>, Vec<usize>> = HashMap::new();
        if seq.len() >= N {
            for i in 0..=seq.len() - N {
                d.entry(seq[i..i + N].iter().map(|s| s.as_str()).collect()).or_default().push(i);
            }
        }
        d
    }
    let (ga, gb) = (grams(a), grams(b));
    let mut anchors: Vec<(usize, usize)> = ga
        .iter()
        .filter(|(_, ia)| ia.len() == 1)
        .filter_map(|(g, ia)| gb.get(g).filter(|jb| jb.len() == 1).map(|jb| (ia[0], jb[0])))
        .collect();
    anchors.sort();
    let chain = lis(&anchors);
    let mut matches: BTreeSet<(usize, usize)> = BTreeSet::new();
    for &(i, j) in &chain {
        for k in 0..N {
            matches.insert((i + k, j + k));
        }
    }
    // fill the stretches between anchors (and before the first / after the last, within reach)
    let mut bounds: Vec<(isize, isize)> = vec![(-1, -1)];
    bounds.extend(chain.iter().map(|&(i, j)| ((i + N - 1) as isize, (j + N - 1) as isize)));
    let mut nexts: Vec<(usize, usize)> = chain.clone();
    nexts.push((a.len(), b.len()));
    for (&(pi, pj), &(ni, nj)) in bounds.iter().zip(nexts.iter()) {
        let a0 = (pi + 1) as usize;
        let b0 = (pj + 1) as usize;
        if a0 >= ni || b0 >= nj {
            continue;
        }
        let sa = &a[a0..ni];
        let (sb, off): (&[String], usize) = if pi == -1 {
            let take = (sa.len() * 3 + 50).min(nj - b0);
            (&b[nj - take..nj], nj - take)
        } else if ni == a.len() {
            let take = (sa.len() * 3 + 50).min(nj - b0);
            (&b[b0..b0 + take], b0)
        } else {
            (&b[b0..nj], b0)
        };
        if sa.len() * sb.len() > 4_000_000 {
            continue;
        }
        for (x, y, n) in matching_blocks(sa, sb) {
            for k in 0..n {
                matches.insert((a0 + x + k, off + y + k));
            }
        }
    }
    // a single common word matching on its own is unreliable: keep matches inside runs
    let set: HashSet<(usize, usize)> = matches.iter().copied().collect();
    matches
        .into_iter()
        .filter(|&(i, j)| (i > 0 && j > 0 && set.contains(&(i - 1, j - 1))) || set.contains(&(i + 1, j + 1)))
        .collect()
}

#[derive(Debug, Default, Clone)]
pub struct Stats {
    pub lines: usize,
    pub matched: usize,
    pub coverage: f64,
    pub dropped: usize,
    pub shift_median: f64,
    pub sections: usize,
}

fn median(v: &mut [f64]) -> f64 {
    v.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let n = v.len();
    if n == 0 {
        0.0
    } else if n % 2 == 1 {
        v[n / 2]
    } else {
        (v[n / 2 - 1] + v[n / 2]) / 2.0
    }
}

/// Retime a subtitle from (word, start s, end s) that were heard (or read in another subtitle). Returns whether it
/// fits, the retimed file (lines left out are removed) and the numbers.
pub fn retime(file: &SubFile, words: &[(String, f64, f64)]) -> (bool, SubFile, Stats) {
    // signs, songs and drawings in .ass files: nobody says those, so they don't take part in the matching (and don't
    // count against it); they move along with the dialogue around them
    let said: HashSet<usize> = file.spoken().into_iter().collect();
    let mut idx: Vec<usize> = file.visible().map(|(i, _)| i).collect();
    if file.format != Format::Srt {
        idx.sort_by_key(|&i| file.cues[i].start); // .ass lines may be listed in any order
    }
    let events: Vec<(i64, i64, String)> = idx.iter().map(|&i| {
        let c = &file.cues[i];
        (c.start, c.end, if said.contains(&i) { c.text.clone() } else { String::new() })
    }).collect();
    let (res, st) = align(&events, words, file.format == Format::Srt);
    let mut out = file.clone();
    let Some(res) = res else { return (false, out, st) };
    let mut gone = HashSet::new();
    for (k, &i) in idx.iter().enumerate() {
        match res[k] {
            Some((s, e)) => (out.cues[i].start, out.cues[i].end) = (s, e),
            None => {
                gone.insert(i);
            }
        }
    }
    if !gone.is_empty() {
        out = SubFile::parse(&out.write(&|i| !gone.contains(&i)), "srt"); // only .srt lines are ever left out
    }
    (true, out, st)
}

/// Words whose times run backwards are misheard times: keep the longest run of words that go forward. (One word
/// stamped far too late must not take everything after it along.)
pub fn in_order(words: Vec<(String, f64, f64)>) -> Vec<(String, f64, f64)> {
    // each index is made unique so equal times stay in order
    let n = words.len();
    let mut rank: Vec<usize> = (0..n).collect();
    rank.sort_by(|&a, &b| words[a].1.total_cmp(&words[b].1).then(a.cmp(&b)));
    let mut place = vec![0; n];
    for (r, &i) in rank.iter().enumerate() {
        place[i] = r;
    }
    let keep: HashSet<usize> = lis(&place.iter().copied().enumerate().collect::<Vec<_>>()).into_iter().map(|p| p.0).collect();
    words.into_iter().enumerate().filter(|(i, _)| keep.contains(i)).map(|(_, w)| w).collect()
}

/// events: (start ms, end ms, text); words: (word, start s, end s). Returns new (start, end) per event —
/// None = left out (a scene this version doesn't have) — or None overall if the subtitle doesn't fit.
pub fn align(events: &[(i64, i64, String)], words: &[(String, f64, f64)], drop_orphans: bool)
    -> (Option<Vec<Option<(i64, i64)>>>, Stats) {
    let mut sub_words = vec![];
    let mut owner = vec![];
    let mut pos = vec![];
    let line_words: Vec<Vec<String>> = events.iter().map(|e| words_of(&e.2)).collect();
    for (li, ws) in line_words.iter().enumerate() {
        for (k, w) in ws.iter().enumerate() {
            sub_words.push(w.clone());
            owner.push(li);
            pos.push((k, ws.len()));
        }
    }
    let tw: Vec<String> = words.iter().map(|w| w.0.clone()).collect();
    let pairs = if sub_words.is_empty() || tw.is_empty() { vec![] } else { match_words(&sub_words, &tw) };
    let t = |li: usize| (events[li].0 as f64 / 1000.0, events[li].1 as f64 / 1000.0);

    // lines with no words (signs, music notes) are "free": they just take the shift of the dialogue around them and
    // stay out of the untangling and tidy-up below, which only order the spoken lines
    let spoken: Vec<usize> = (0..events.len()).filter(|&i| !line_words[i].is_empty()).collect();
    let scrambled = spoken.windows(2).filter(|w| events[w[1]].0 < events[w[0]].1 - 500).count() > (spoken.len() / 20).max(5);
    // in a scrambled file the times of such lines mean nothing either: they go between the lines around them
    let free = |i: usize| line_words[i].is_empty() && !(scrambled && drop_orphans);
    let spoken: Vec<usize> = (0..events.len()).filter(|&i| !free(i)).collect();

    let mut per_line: BTreeMap<usize, Vec<f64>> = BTreeMap::new();
    for &(i, j) in &pairs {
        let li = owner[i];
        let (k, n) = pos[i];
        let (s, e) = t(li);
        // where in the line the word is said: by its share of the line's time, or, in a scrambled file (whose times
        // mean nothing), at an ordinary speaking pace
        let est = s + if scrambled { 0.3 * k as f64 } else { (e - s) * k as f64 / n.max(1) as f64 };
        per_line.entry(li).or_default().push(words[j].1 - est);
    }
    let mut shift: BTreeMap<usize, f64> = BTreeMap::new();
    for (li, mut offs) in per_line {
        if offs.len() >= line_words[li].len().min(2) {
            shift.insert(li, median(&mut offs));
        }
    }
    // distrust a shift that disagrees with neighbours that agree among themselves (a false match); in a scrambled
    // file the neighbours disagree too, and every line keeps its own shift
    let keys: Vec<usize> = shift.keys().copied().collect();
    let mut good: BTreeMap<usize, f64> = BTreeMap::new();
    for (idx, &li) in keys.iter().enumerate() {
        let mut win: Vec<f64> = (idx.saturating_sub(4)..(idx + 5).min(keys.len())).filter(|&x| x != idx).map(|x| shift[&keys[x]]).collect();
        if win.len() < 2 {
            good.insert(li, shift[&li]);
            continue;
        }
        let med = median(&mut win);
        let mut dev: Vec<f64> = win.iter().map(|w| (w - med).abs()).collect();
        let mad = median(&mut dev);
        if (shift[&li] - med).abs() <= OUTLIER.max(3.0 * mad) {
            good.insert(li, shift[&li]);
        }
    }
    // the retimed matched lines must run forward in time: keep the longest chain that does
    let starts: Vec<(usize, usize)> = good.iter().map(|(&li, &d)| (li, ((t(li).0 + d) * 100.0).max(0.0) as usize)).collect();
    let chain = lis(&starts);
    let good: BTreeMap<usize, f64> = chain.iter().map(|&(li, _)| (li, good[&li])).collect();
    let keys: Vec<usize> = good.keys().copied().collect();

    let text_lines = line_words.iter().filter(|w| !w.is_empty()).count();
    let coverage = keys.len() as f64 / text_lines.max(1) as f64;
    let mut stats = Stats { lines: events.len(), matched: keys.len(), coverage, ..Default::default() };
    if keys.is_empty() || coverage < MIN_COVERAGE {
        return (None, stats);
    }
    stats.shift_median = median(&mut good.values().copied().collect::<Vec<_>>());
    stats.sections = 1 + keys.windows(2).filter(|w| (good[&w[0]] - good[&w[1]]).abs() > JUMP).count();
    // shift for every line
    let mut new: Vec<(f64, f64)> = vec![];
    let mut orphan: HashSet<usize> = HashSet::new();
    for li in 0..events.len() {
        let (s, e) = t(li);
        let d = if let Some(&d) = good.get(&li) {
            d
        } else {
            let p = keys.partition_point(|&k| k < li);
            let a = if p > 0 { Some(keys[p - 1]) } else { None };
            let b = keys.get(p).copied();
            match (a, b) {
                (None, Some(b)) => good[&b],
                (Some(a), None) => good[&a],
                (Some(a), Some(b)) => {
                    let (da, db) = (good[&a], good[&b]);
                    let (sa, sb) = (t(a).0, t(b).0);
                    if (da - db).abs() <= JUMP || sb <= sa {
                        let f = if sb <= sa { 0.0 } else { ((s - sa) / (sb - sa)).clamp(0.0, 1.0) };
                        da + (db - da) * f
                    } else {
                        if db < da - JUMP {
                            orphan.insert(li); // the subtitle has more here than the video
                        }
                        if s - sa <= sb - s { da } else { db }
                    }
                }
                (None, None) => 0.0,
            }
        };
        new.push((s + d, e + d));
    }

    // untangle: matched lines are fixed; unmatched ones must fit between them
    let mut out: Vec<Option<(f64, f64)>> = vec![None; events.len()];
    let mut dropped = vec![false; events.len()];
    for &li in &keys {
        out[li] = Some(new[li]);
    }
    // what comes before this video begins (the first half of a double episode, a longer recap) isn't squeezed into it
    if drop_orphans && !scrambled {
        for &i in spoken.iter().filter(|&&i| i < keys[0] && new[i].1 <= 0.3) {
            dropped[i] = true;
            out[i] = Some((0.0, 0.0));
            stats.dropped += 1;
        }
    }
    let n = spoken.len();
    let mut p = 0;
    while p < n {
        if out[spoken[p]].is_some() {
            p += 1;
            continue;
        }
        let mut q = p;
        while q < n && out[spoken[q]].is_none() {
            q += 1;
        }
        let lo = if p > 0 { out[spoken[p - 1]].map(|x| x.1).unwrap_or(0.0) } else { 0.0 };
        let hi = if q < n { out[spoken[q]].map(|x| x.0).unwrap_or(f64::INFINITY) } else { f64::INFINITY };
        let run: Vec<usize> = spoken[p..q].to_vec();
        // two people talking at once in the original may do so here too
        let both = |a: usize, b: usize| events[b].0 < events[a].1;
        let from = if p > 0 && both(spoken[p - 1], spoken[p]) { out[spoken[p - 1]].map(|x| x.0).unwrap_or(lo) } else { lo };
        let until = if q < n && both(spoken[q - 1], spoken[q]) { out[spoken[q]].map(|x| x.1.max(hi)).unwrap_or(hi) } else { hi };
        let fits = !scrambled && run.iter().all(|&x| from - 0.3 <= new[x].0 && new[x].1 <= until + 0.3);
        if fits {
            for &x in &run {
                out[x] = Some(new[x]);
            }
        } else {
            let need: f64 = run.iter().map(|&x| (new[x].1 - new[x].0).min(4.0)).sum();
            let room = hi - lo;
            if drop_orphans && !scrambled && run.iter().any(|x| orphan.contains(x)) && room < 0.5 * need {
                stats.dropped += run.len(); // lines of a scene this version doesn't have
                for &x in &run {
                    dropped[x] = true;
                    out[x] = Some((0.0, 0.0)); // placeholder so the scan moves on
                }
                p = q;
                continue;
            }
            let room = if hi.is_finite() { room.max(0.4 * run.len() as f64) } else { need + 0.2 * run.len() as f64 };
            let scale = (room / (need + 0.05 * run.len() as f64).max(0.01)).min(1.0);
            let mut tt = lo + 0.05;
            for &x in &run {
                let dur = ((new[x].1 - new[x].0).min(4.0) * scale).max(0.3);
                out[x] = Some((tt, tt + dur));
                tt += dur + 0.05 * scale;
            }
        }
        p = q;
    }
    // tidy-up of the spoken lines: order, no negatives, a line ends before the next starts (unless the two
    // overlapped in the original too, like two people talking at once)
    let mut live: Vec<(usize, f64, f64)> = spoken.iter().copied()
        .filter(|&i| !dropped[i])
        .map(|i| {
            let (s, e) = out[i].unwrap();
            (i, s.max(0.0), e.max(0.0))
        })
        .collect();
    for k in 1..live.len() {
        let (a, b) = (live[k - 1], live[k]);
        let mut a = a;
        let mut b = b;
        if b.1 < a.1 {
            b.1 = a.1 + 0.05;
        }
        let overlapped = events[b.0].0 < events[a.0].1;
        if !overlapped && a.2 > b.1 - 0.04 && b.1 - a.1 > 0.35 {
            a.2 = b.1 - 0.04;
        }
        if a.2 <= a.1 {
            a.2 = a.1 + 0.3;
        }
        live[k - 1] = a;
        live[k] = b;
    }
    for i in (0..events.len()).filter(|i| free(*i)) {
        // a sound or music note of a scene that was left out goes with it
        let next_to_dropped = || {
            let p = spoken.partition_point(|&x| x < i);
            p > 0 && dropped[spoken[p - 1]] || p < spoken.len() && dropped[spoken[p]]
        };
        if drop_orphans && (new[i].1 <= 0.0 || orphan.contains(&i) && next_to_dropped()) {
            stats.dropped += 1;
            continue;
        }
        live.push((i, new[i].0.max(0.0), new[i].1.max(0.0)));
    }
    let mut result: Vec<Option<(i64, i64)>> = vec![None; events.len()];
    for (i, s, mut e) in live {
        if e <= s {
            e = s + 0.3;
        }
        result[i] = Some(((s * 1000.0).round() as i64, (e * 1000.0).round() as i64));
    }
    (Some(result), stats)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fake episode: 300 lines of distinct sentences, and a "transcript" missing a quarter of the words.
    fn episode() -> (Vec<(i64, i64, String)>, Vec<(String, f64, f64)>) {
        let vocab: Vec<String> = (0..900).map(|i| format!("w{i}")).collect();
        let mut events = vec![];
        let mut words = vec![];
        let mut t = 5_000i64;
        let mut seed = 7u64;
        let mut rnd = || {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (seed >> 33) as usize
        };
        for _ in 0..300 {
            let n = 3 + rnd() % 6;
            let text: Vec<String> = (0..n).map(|_| vocab[rnd() % vocab.len()].clone()).collect();
            let dur = 400 * n as i64;
            for (k, w) in text.iter().enumerate() {
                if rnd() % 4 != 0 {
                    let st = (t + 150 + (dur - 300) * k as i64 / n as i64) as f64 / 1000.0;
                    words.push((w.clone(), st, st + 0.25));
                }
            }
            events.push((t, t + dur, text.join(" ")));
            t += dur + 500 + (rnd() % 2000) as i64;
        }
        (events, words)
    }

    #[test]
    fn retimes_late_subtitle() {
        let (truth, words) = episode();
        let late: Vec<(i64, i64, String)> = truth.iter().map(|(s, e, x)| (s + 7300, e + 7300, x.clone())).collect();
        let (res, st) = align(&late, &words, true);
        let res = res.expect("fits");
        let ok = res.iter().zip(&truth).filter(|(r, t)| r.map(|r| (r.0 - t.0).abs() <= 500).unwrap_or(false)).count();
        assert!(ok as f64 >= 0.9 * truth.len() as f64, "{ok}/{} in sync, {st:?}", truth.len());
    }

    #[test]
    fn scrambled_times_are_rebuilt() {
        // the text in the right order, but every line at a random time and 4 s long
        let (truth, words) = episode();
        let mixed: Vec<(i64, i64, String)> = truth.iter().enumerate().map(|(i, x)| { let t = (i as i64 * 7919 * 131) % 900_000; (t, t + 4000, x.2.clone()) }).collect();
        let (res, st) = align(&mixed, &words, true);
        let res = res.expect("fits");
        let ok = res.iter().zip(&truth).filter(|(r, t)| r.map(|r| (r.0 - t.0).abs() <= 700).unwrap_or(false)).count();
        assert!(ok * 10 >= truth.len() * 8, "{ok}/{} in place, {st:?}", truth.len());
    }

    #[test]
    fn missing_scene_is_left_out() {
        let (truth, words) = episode();
        // the video lacks lines 150..170: their words aren't heard and later lines come earlier
        let gap = truth[170].0 - truth[150].0;
        let t150 = truth[150].0 as f64 / 1000.0;
        let t170 = truth[170].0 as f64 / 1000.0;
        let words: Vec<(String, f64, f64)> = words
            .into_iter()
            .filter(|w| !(w.1 >= t150 && w.1 < t170))
            .map(|w| if w.1 >= t170 { (w.0, w.1 - gap as f64 / 1000.0, w.2 - gap as f64 / 1000.0) } else { w })
            .collect();
        let (res, st) = align(&truth, &words, true);
        let res = res.expect("fits");
        assert!(st.dropped >= 15, "{st:?}");
        let later_ok = (175..300).filter(|&i| res[i].map(|r| (r.0 - (truth[i].0 - gap)).abs() <= 500).unwrap_or(false)).count();
        assert!(later_ok >= 110, "{later_ok}/125");
    }

    #[test]
    fn one_bad_word_time_does_not_drop_the_rest() {
        let mut w: Vec<(String, f64, f64)> = (0..100).map(|i| (format!("w{i}"), i as f64, i as f64 + 0.3)).collect();
        w[20].1 = 900.0;
        let out = in_order(w);
        assert_eq!(out.len(), 99);
        assert!(out.iter().all(|x| x.0 != "w20"));
    }

    #[test]
    fn wrong_episode_is_rejected() {
        let (truth, _) = episode();
        let other: Vec<(String, f64, f64)> = (0..2000).map(|i| (format!("z{}", i % 700), i as f64, i as f64 + 0.3)).collect();
        assert!(align(&truth, &other, true).0.is_none());
    }

    #[test]
    fn signs_keep_their_place() {
        // every 3rd line gets an on-screen sign (no spoken words) that overlaps the dialogue and lasts 6 s
        let (truth, words) = episode();
        let mut late = vec![];
        let mut sign_truth = vec![];
        for (k, (s, e, x)) in truth.iter().enumerate() {
            late.push((s + 7300, e + 7300, x.clone()));
            if k % 3 == 0 {
                sign_truth.push((late.len(), *s - 200));
                late.push((s - 200 + 7300, s + 5800 + 7300, String::new()));
            }
        }
        let (res, st) = align(&late, &words, false);
        let res = res.expect("fits");
        assert!(st.coverage > 0.6, "{st:?}");
        let mut ok = 0;
        for (idx, start) in &sign_truth {
            let r = res[*idx].unwrap();
            if (r.0 - start).abs() <= 500 && (r.1 - r.0 - 6000).abs() <= 10 { ok += 1; }
        }
        assert!(ok as f64 >= 0.9 * sign_truth.len() as f64, "{ok}/{} signs in place", sign_truth.len());
        let signs: std::collections::HashSet<usize> = sign_truth.iter().map(|x| x.0).collect();
        let spoken: Vec<_> = res.iter().enumerate().filter(|(i, _)| !signs.contains(i)).map(|x| x.1).collect();
        let good = spoken.iter().zip(&truth).filter(|(r, t)| r.map(|r| (r.0 - t.0).abs() <= 500).unwrap_or(false)).count();
        assert!(good as f64 >= 0.9 * truth.len() as f64, "{good}/{} lines in sync", truth.len());
    }
}
