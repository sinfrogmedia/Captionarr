//! Learns the font of a picture subtitle. A disc draws the same letter with (almost) the same pixels every time, so
//! the letter shapes of a whole episode are grouped, each group is named by what the OCR engine called it most of
//! the time, and words are then spelled from the shapes. A one-off misread ("hot" for "not", "youl!" for "you!") is
//! outvoted by the hundreds of other times that same shape was read correctly.
use crate::pgs::Picture;

#[derive(Clone, Debug)]
pub struct Glyph {
    pub left: i32,
    pub right: i32, // inclusive
    pub top: i32,
    pub bottom: i32,
    bits: Vec<bool>,
    /// the same as `bits`, a number per row (empty when the shape is too wide for that)
    rows: Vec<u128>,
    ink: usize,
    /// left edge with the slant of italics taken out, for putting letters in order
    pub order: f32,
    pub width_u: f32,
    /// distance of the bottom from the line's baseline (tells , from ')
    pub drop: i32,
    pub shape: usize,
}

/// The widest shape that is compared a row at a time.
const WIDE: usize = 120;

fn packed(bits: &[bool], w: usize) -> Vec<u128> {
    if w == 0 || w > WIDE {
        return vec![];
    }
    bits.chunks(w).map(|r| r.iter().enumerate().fold(0, |n, (x, on)| n | (*on as u128) << x)).collect()
}

impl Glyph {
    fn w(&self) -> i32 {
        self.right - self.left + 1
    }
    fn h(&self) -> i32 {
        self.bottom - self.top + 1
    }
}

/// One line of text in a picture: vertical range (picture pixels) and its letter shapes, left to right.
#[derive(Clone, Debug, Default)]
pub struct Line {
    pub top: i32,
    pub bottom: i32,
    pub glyphs: Vec<Glyph>,
    pub italic: bool,
}

struct Blob {
    left: i32,
    right: i32,
    top: i32,
    bottom: i32,
    px: Vec<(i32, i32)>,
}

fn blobs(p: &Picture) -> Vec<Blob> {
    let (w, h) = (p.width as i32, p.height as i32);
    let ink = |x: i32, y: i32| p.gray[(y * w + x) as usize] < 128;
    let mut seen = vec![false; (w * h) as usize];
    let mut out = vec![];
    for y in 0..h {
        for x in 0..w {
            if seen[(y * w + x) as usize] || !ink(x, y) {
                continue;
            }
            let mut b = Blob { left: x, right: x, top: y, bottom: y, px: vec![] };
            let mut stack = vec![(x, y)];
            seen[(y * w + x) as usize] = true;
            while let Some((a, c)) = stack.pop() {
                b.px.push((a, c));
                b.left = b.left.min(a);
                b.right = b.right.max(a);
                b.top = b.top.min(c);
                b.bottom = b.bottom.max(c);
                for (dx, dy) in [(-1, -1), (0, -1), (1, -1), (-1, 0), (1, 0), (-1, 1), (0, 1), (1, 1)] {
                    let (nx, ny) = (a + dx, c + dy);
                    if nx >= 0 && ny >= 0 && nx < w && ny < h && !seen[(ny * w + nx) as usize] && ink(nx, ny) {
                        seen[(ny * w + nx) as usize] = true;
                        stack.push((nx, ny));
                    }
                }
            }
            if b.px.len() >= 4 {
                out.push(b);
            }
        }
    }
    out
}

/// How far the letters lean (pixels sideways per pixel of height): the lean that makes the upright strokes line up.
fn slant(blobs: &[&Blob], height: i32) -> f32 {
    if blobs.is_empty() || height < 10 {
        return 0.0;
    }
    let left = blobs.iter().map(|b| b.left).min().unwrap() - height;
    let right = blobs.iter().map(|b| b.right).max().unwrap() + height;
    let base = blobs.iter().map(|b| b.bottom).max().unwrap();
    let score = |s: f32| -> f64 {
        let mut col = vec![0f64; (right - left + 1) as usize];
        for b in blobs {
            for &(x, y) in &b.px {
                let u = x as f32 - s * (base - y) as f32;
                let i = (u.round() as i32 - left).clamp(0, col.len() as i32 - 1);
                col[i as usize] += 1.0;
            }
        }
        col.windows(2).map(|w| (w[1] - w[0]) * (w[1] - w[0])).sum()
    };
    let upright = score(0.0);
    let (best, val) = [0.12, 0.15, 0.18, 0.21, 0.24, 0.27, 0.3].iter().map(|&s| (s, score(s)))
        .fold((0.0, 0.0), |a, b| if b.1 > a.1 { b } else { a });
    if val > upright * 1.35 { best } else { 0.0 }
}

/// Cut a picture into lines of letter shapes.
pub fn lines(p: &Picture) -> Vec<Line> {
    let bl = blobs(p);
    if bl.is_empty() {
        return vec![];
    }
    // rows of ink separated by empty rows are lines; small bits (dots, commas) that ended up alone join the nearest
    let mut rows = vec![false; p.height];
    for b in &bl {
        for y in b.top..=b.bottom {
            rows[y as usize] = true;
        }
    }
    let mut bands: Vec<(i32, i32)> = vec![];
    let mut y = 0;
    while y < p.height {
        if rows[y] {
            let a = y;
            while y < p.height && rows[y] {
                y += 1;
            }
            bands.push((a as i32, y as i32 - 1));
        }
        y += 1;
    }
    let tallest = bands.iter().map(|b| b.1 - b.0 + 1).max().unwrap_or(1);
    let mut k = 0;
    while bands.len() > 1 && k < bands.len() {
        if (bands[k].1 - bands[k].0 + 1) * 3 < tallest {
            let up = if k > 0 { bands[k].0 - bands[k - 1].1 } else { i32::MAX };
            let down = if k + 1 < bands.len() { bands[k + 1].0 - bands[k].1 } else { i32::MAX };
            if up.min(down) * 2 < tallest {
                if up <= down {
                    bands[k - 1].1 = bands[k].1;
                } else {
                    bands[k + 1].0 = bands[k].0;
                }
                bands.remove(k);
                continue;
            }
        }
        k += 1;
    }
    let mut out = vec![];
    for (top, bottom) in bands {
        let mine: Vec<&Blob> = bl.iter().filter(|b| (b.top + b.bottom) / 2 >= top && (b.top + b.bottom) / 2 <= bottom).collect();
        let lean = slant(&mine, bottom - top + 1);
        // baseline: where most letters stand
        let mut feet: Vec<i32> = mine.iter().filter(|b| (b.bottom - b.top) * 3 > bottom - top).map(|b| b.bottom).collect();
        feet.sort();
        let base = feet.get(feet.len() / 2).copied().unwrap_or(bottom);
        // bits stacked above each other are one letter (i, !, :, ?, é)
        struct Part<'a> {
            l: f32,
            r: f32,
            b: Vec<&'a Blob>,
        }
        let mut parts: Vec<Part> = mine.iter().map(|b| {
            let (mut l, mut r) = (f32::MAX, f32::MIN);
            for &(x, y) in &b.px {
                let u = x as f32 - lean * (base - y) as f32;
                l = l.min(u);
                r = r.max(u);
            }
            Part { l, r, b: vec![b] }
        }).collect();
        parts.sort_by(|a, b| a.l.total_cmp(&b.l));
        let mut merged: Vec<Part> = vec![];
        for q in parts {
            if let Some(m) = merged.iter_mut().rev().take(3).find(|m| {
                let over = m.r.min(q.r) - m.l.max(q.l) + 1.0;
                over > 0.55 * (m.r - m.l + 1.0).min(q.r - q.l + 1.0)
            }) {
                m.l = m.l.min(q.l);
                m.r = m.r.max(q.r);
                m.b.extend(q.b);
            } else {
                merged.push(q);
            }
        }
        merged.sort_by(|a, b| a.l.total_cmp(&b.l));
        let glyphs = merged.iter().map(|m| {
            let left = m.b.iter().map(|b| b.left).min().unwrap();
            let right = m.b.iter().map(|b| b.right).max().unwrap();
            let t = m.b.iter().map(|b| b.top).min().unwrap();
            let bt = m.b.iter().map(|b| b.bottom).max().unwrap();
            let gw = (right - left + 1) as usize;
            let mut bits = vec![false; gw * (bt - t + 1) as usize];
            for b in &m.b {
                for &(x, y) in &b.px {
                    bits[(y - t) as usize * gw + (x - left) as usize] = true;
                }
            }
            Glyph { left, right, top: t, bottom: bt, rows: packed(&bits, gw), ink: bits.iter().filter(|b| **b).count(), bits, order: m.l, width_u: m.r - m.l + 1.0, drop: bt - base, shape: usize::MAX }
        }).collect();
        out.push(Line { top, bottom, glyphs, italic: lean > 0.0 });
    }
    out
}

/// How differently two shapes are drawn (0 = identical), or None when they aren't the same letter. Letters land
/// between pixels, so edges flicker by a pixel; a real difference (the bar of an e, the arm of an h) is thicker than
/// that, so any solid 2x3 or 3x2 patch of differing pixels means a different letter.
fn difference(a: &Glyph, b: &Glyph) -> Option<usize> {
    if (a.w() - b.w()).abs() > 1 || (a.h() - b.h()).abs() > 1 || (a.drop - b.drop).abs() > 2 {
        return None;
    }
    let allowed = ((a.ink + b.ink) / 2 * 22 / 100).max(4);
    // (as many pixels differ as one has more than the other, at least)
    if a.ink.abs_diff(b.ink) > allowed {
        return None;
    }
    if a.rows.is_empty() || b.rows.is_empty() {
        return difference_wide(a, b, allowed);
    }
    let (ra, rb) = (&a.rows, &b.rows);
    let h = ra.len().max(rb.len()) + 3;
    let mut best: Option<usize> = None;
    for dx in 0..=2 {
        for dy in 0..=2 {
            let most = best.unwrap_or(allowed);
            let mut diff = 0;
            // the two rows before this one, for the patches
            let (mut two, mut three) = ((0u128, 0u128), 0u128);
            let mut patch = false;
            for y in 0..h {
                let row = |r: &Vec<u128>, n: Option<usize>| n.and_then(|n| r.get(n)).copied().unwrap_or(0);
                let d = row(ra, y.checked_sub(1)) << 1 ^ row(rb, y.checked_sub(dy)) << dx;
                diff += d.count_ones() as usize;
                if diff > most {
                    break;
                }
                let (pair, triple) = (d & d >> 1, d & d >> 1 & d >> 2);
                patch |= pair & two.0 & two.1 != 0 || triple & three != 0;
                (two, three) = ((pair, two.0), triple);
            }
            if diff <= most && !patch {
                best = Some(diff);
            }
        }
    }
    best
}

/// The same, pixel by pixel, for shapes of any width.
fn difference_wide(a: &Glyph, b: &Glyph, allowed: usize) -> Option<usize> {
    let ink = |g: &Glyph, x: i32, y: i32| x >= 0 && y >= 0 && x < g.w() && y < g.h() && g.bits[(y * g.w() + x) as usize];
    let (w, h) = (a.w().max(b.w()) + 3, a.h().max(b.h()) + 3);
    let mut best: Option<usize> = None;
    let mut map = vec![false; (w * h) as usize];
    for dx in -1..=1 {
        for dy in -1..=1 {
            let mut diff = 0;
            for y in 0..h {
                for x in 0..w {
                    let d = ink(a, x - 1, y - 1) != ink(b, x - 1 + dx, y - 1 + dy);
                    map[(y * w + x) as usize] = d;
                    diff += d as usize;
                }
            }
            if diff > best.unwrap_or(allowed) {
                continue;
            }
            let solid = |x0: i32, y0: i32, bw: i32, bh: i32| (0..bh).all(|y| (0..bw).all(|x| map[((y0 + y) * w + x0 + x) as usize]));
            let patch = (0..h - 2).any(|y| (0..w - 2).any(|x| solid(x, y, 2, 3) || solid(x, y, 3, 2)));
            if !patch {
                best = Some(diff);
            }
        }
    }
    best
}

/// The letter shapes of a whole subtitle and what each was read as.
#[derive(Default)]
pub struct Font {
    samples: Vec<Glyph>,
    pub seen: Vec<usize>,
    votes: Vec<std::collections::HashMap<String, usize>>,
    /// shapes met before, to the pixel: the best match among the first so many samples
    met: std::collections::HashMap<(i32, i32, Vec<bool>), (Option<(usize, usize)>, usize)>,
}

/// What a shape is.
#[derive(Clone, Debug, PartialEq)]
pub enum Label {
    /// read the same way (nearly) every time; more than one letter when they touch in this font ("fi")
    Sure(String),
    /// I, l, | and 1 can look the same in some fonts: the word decides
    Stroke,
    Unknown,
}

impl Font {
    pub fn learn(&mut self, g: &mut Glyph) {
        let (best, compared) = self.met.entry((g.w(), g.drop, g.bits.clone())).or_default();
        for (i, s) in self.samples.iter().enumerate().skip(*compared) {
            if let Some(d) = difference(s, g) {
                *best = Some(best.map_or((d, i), |b| b.min((d, i))));
            }
        }
        *compared = self.samples.len();
        g.shape = best.map(|x| x.1).unwrap_or_else(|| {
            self.samples.push(g.clone());
            self.seen.push(0);
            self.votes.push(Default::default());
            self.samples.len() - 1
        });
        self.seen[g.shape] += 1;
    }

    pub fn vote(&mut self, shape: usize, c: &str) {
        *self.votes[shape].entry(c.to_string()).or_default() += 1;
    }

    pub fn label(&self, shape: usize) -> Label {
        let v = &self.votes[shape];
        let total: usize = v.values().sum();
        if total < 4 {
            return Label::Unknown;
        }
        let (c, n) = v.iter().max_by_key(|(c, n)| (**n, std::cmp::Reverse(*c))).map(|(c, n)| (c.clone(), *n)).unwrap();
        let strokes: usize = ["I", "l", "|", "1"].iter().filter_map(|c| v.get(*c)).sum();
        if n * 100 >= total * 80 && c != "|" {
            Label::Sure(c)
        } else if strokes * 100 >= total * 80 {
            Label::Stroke
        } else {
            Label::Unknown
        }
    }

    /// The engine only reads English, so it makes "ii" or "iu" of "ü". A known letter with two dots or a slanted mark
    /// above it is told by its shape.
    pub fn accented(&self, g: &Glyph) -> Option<char> {
        let row = |y: i32| (0..g.w()).filter(|&x| g.bits[(y * g.w() + x) as usize]).collect::<Vec<i32>>();
        let gap = (1..g.h() - 1).find(|&y| row(y).is_empty())?;
        let body = (gap..g.h()).find(|&y| !row(y).is_empty())?;
        if (g.h() - body) * 2 < g.h() || (body..g.h()).any(|y| row(y).is_empty()) {
            return None;
        }
        let mut under: Vec<i32> = (body..g.h()).flat_map(row).collect();
        under.sort();
        let (l, r) = (under[0], *under.last()?);
        let mut bits = vec![];
        for y in body..g.h() {
            bits.extend((l..=r).map(|x| g.bits[(y * g.w() + x) as usize]));
        }
        let letter = Glyph { left: l, right: r, top: body, bottom: g.h() - 1, rows: packed(&bits, (r - l + 1) as usize), ink: bits.iter().filter(|b| **b).count(), bits, order: 0.0, width_u: 0.0, drop: g.drop, shape: usize::MAX };
        let plain = self.samples.iter().enumerate().filter_map(|(i, s)| Some((difference(s, &letter)?, i))).min()?.1;
        let Label::Sure(c) = self.label(plain) else { return None };
        // the mark: one piece or two side by side?
        let mut cols = vec![false; g.w() as usize];
        (0..gap).flat_map(row).for_each(|x| cols[x as usize] = true);
        let pieces = cols.iter().enumerate().filter(|(i, on)| **on && (*i == 0 || !cols[*i - 1])).count();
        let middle = |y: i32| { let v = row(y); v.iter().sum::<i32>() as f32 / v.len().max(1) as f32 };
        let top = (0..gap).find(|&y| !row(y).is_empty())?;
        let lean = middle(top) - middle(gap - 1);
        let span = |y: i32| { let v = row(y); v.last().copied().unwrap_or(0) - v.first().copied().unwrap_or(0) + 1 };
        let i = match (pieces, lean) { (2, _) => 0, (1, d) if d >= 2.0 => 1, (1, d) if d <= -2.0 => 2, (1, _) if span(top) * 10 < span(gap - 1) * 7 => 3, _ => 4 };
        // č š ž ñ: a mark that opens upwards, or a flat one over an n
        if let Some(k) = "cszrCSZR".find(c.as_str()).filter(|_| c.len() == 1) {
            let hook = pieces == 1 && lean.abs() < 2.0 && span(gap - 1) * 10 < span(top) * 7;
            return Some(if hook { "čšžřČŠŽŘ".chars().nth(k)? } else { '\u{2}' });
        }
        if c == "n" || c == "N" {
            let flat = pieces == 1 && span(top).max(span(gap - 1)) > gap * 3 / 2;
            return Some(if flat { if c == "n" { 'ñ' } else { 'Ñ' } } else { '\u{2}' });
        }
        let made = match c.as_str() {
            "a" => "äáàâ", "e" => "ëéèê", "o" => "öóòô", "u" => "üúùû", "A" => "ÄÁÀÂ", "E" => "ËÉÈÊ", "O" => "ÖÓÒÔ", "U" => "ÜÚÙÛ",
            _ => return None,
        };
        // another mark: \u{2} makes the word doubtful
        Some(made.chars().nth(i).unwrap_or('\u{2}'))
    }

    /// Could this letter be `c` after all? Only if no known shape of `c` exists, or it looks like one.
    pub fn could_be(&self, g: &Glyph, c: &str) -> bool {
        let known: Vec<usize> = (0..self.samples.len()).filter(|&i| i != g.shape && self.label(i) == Label::Sure(c.to_string())).collect();
        known.is_empty() || known.iter().any(|&i| difference(&self.samples[i], g).is_some())
    }

    pub fn alike_in_size(&self, a: usize, b: usize) -> bool {
        let (a, b) = (&self.samples[a], &self.samples[b]);
        (a.w() - b.w()).abs() <= 3 && (a.h() - b.h()).abs() <= 3
    }

    pub fn shapes(&self) -> usize {
        self.samples.len()
    }

    pub fn describe(&self) -> String {
        let mut rows: Vec<String> = (0..self.samples.len()).filter(|&i| self.seen[i] >= 3).map(|i| {
            let mut v: Vec<_> = self.votes[i].iter().collect();
            v.sort_by(|a, b| b.1.cmp(a.1));
            format!("{}x{} seen {} -> {:?} {:?}", self.samples[i].w(), self.samples[i].h(), self.seen[i], self.label(i), &v[..v.len().min(4)])
        }).collect();
        rows.sort();
        rows.join("\n")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn glyph(w: usize, h: usize, drop: i32, bits: Vec<bool>) -> Glyph {
        Glyph { left: 0, right: w as i32 - 1, top: 0, bottom: h as i32 - 1, rows: packed(&bits, w), ink: bits.iter().filter(|b| **b).count(), bits, order: 0.0, width_u: 0.0, drop, shape: usize::MAX }
    }

    /// Comparing by rows gives what comparing by pixels gives, and so does remembering shapes met before.
    #[test]
    fn comparing_shapes_is_exact() {
        let below = |n: usize| rand::random::<u32>() as usize % n;
        let (mut same, mut other) = (0, 0);
        let mut met: Vec<Glyph> = vec![];
        for _ in 0..6000 {
            let (w, h) = (3 + below(30), 3 + below(40));
            // a blob of a letter, and the same with flickering edges, moved or cut by a pixel
            let (cx, cy, r) = (below(w) as i32, below(h) as i32, 2 + below(18) as i32);
            let on = |x: i32, y: i32| (x - cx).pow(2) + (y - cy).pow(2) <= r * r || x == 0 || y == 0;
            let a = glyph(w, h, 0, (0..w * h).map(|i| on((i % w) as i32, (i / w) as i32)).collect());
            let (w2, h2) = (w + below(3) - 1, h + below(3) - 1);
            let (mx, my, noise) = (below(3) as i32 - 1, below(3) as i32 - 1, 5 + below(60));
            let b = glyph(w2, h2, below(4) as i32, (0..w2 * h2).map(|i| on((i % w2) as i32 + mx, (i / w2) as i32 + my) != (below(noise) == 0)).collect());
            let allowed = ((a.ink + b.ink) / 2 * 22 / 100).max(4);
            let slow = if b.drop > 2 { None } else { difference_wide(&a, &b, allowed) };
            assert_eq!(difference(&a, &b), slow);
            if slow.is_some() { same += 1 } else { other += 1 }
            if met.len() < 600 {
                met.extend([a, b]);
            }
        }
        assert!(same > 500 && other > 500, "{same} {other}");
        let mut font = Font::default();
        let mut samples: Vec<Glyph> = vec![];
        for _ in 0..3000 {
            let mut g = met[below(met.len())].clone();
            let plain = samples.iter().enumerate().filter_map(|(i, s)| Some((difference(s, &g)?, i))).min().map(|x| x.1).unwrap_or_else(|| {
                samples.push(g.clone());
                samples.len() - 1
            });
            font.learn(&mut g);
            assert_eq!(g.shape, plain);
        }
    }
}
