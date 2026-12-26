//! Reads Blu-ray picture subtitles (PGS, as in .sup files or a video's subtitle track) into timed pictures.
//! Each picture is a grayscale image ready for OCR: dark text on a white background.
use anyhow::{bail, Result};
use std::collections::HashMap;

/// One subtitle picture on screen.
#[derive(Clone, Debug)]
pub struct Picture {
    pub start: i64, // ms
    pub end: i64,
    pub y: i64,
    pub width: usize,
    pub height: usize,
    /// frame size, to tell top-of-screen subtitles
    pub frame_height: usize,
    /// 8-bit gray, 255 = background, 0 = text
    pub gray: Vec<u8>,
}

#[derive(Default, Clone)]
struct Object {
    width: usize,
    height: usize,
    data: Vec<u8>, // RLE, possibly gathered from several segments
}

fn be16(b: &[u8], i: usize) -> usize {
    ((b[i] as usize) << 8) | b[i + 1] as usize
}

fn decode_rle(rle: &[u8], w: usize, h: usize) -> Vec<u8> {
    let mut out = vec![0u8; w * h];
    let (mut x, mut y, mut i) = (0usize, 0usize, 0usize);
    while i < rle.len() && y < h {
        let b = rle[i];
        i += 1;
        let (len, color) = if b != 0 {
            (1, b)
        } else {
            let Some(&f) = rle.get(i) else { break };
            i += 1;
            if f == 0 {
                // end of line
                x = 0;
                y += 1;
                continue;
            }
            let long = f & 0x40 != 0;
            let mut len = (f & 0x3F) as usize;
            if long {
                len = (len << 8) | *rle.get(i).unwrap_or(&0) as usize;
                i += 1;
            }
            let color = if f & 0x80 != 0 {
                let c = *rle.get(i).unwrap_or(&0);
                i += 1;
                c
            } else {
                0
            };
            (len, color)
        };
        for _ in 0..len {
            if x < w && y < h {
                out[y * w + x] = color;
            }
            x += 1;
        }
    }
    out
}

/// Parse a PGS stream (.sup bytes).
/// Lettering caught while it fades in or out is one dull shade with a few brighter edge dots, which reads as an outline:
/// how much brighter it has to be to look like any other.
fn fade(light: &[f32], idx: &[u8]) -> f32 {
    let mut count = [0usize; 256];
    idx.iter().for_each(|&c| count[light[c as usize] as usize] += 1);
    let ink: usize = count[12..].iter().sum();
    let bright: usize = count[200..].iter().sum();
    let shade = (12..256).max_by_key(|&v| count[v]).unwrap_or(255);
    if shade < 200 && count[shade] * 2 > ink && bright * 5 < ink { 255.0 / shade as f32 } else { 1.0 }
}

pub fn parse(sup: &[u8]) -> Result<Vec<Picture>> {
    if !sup.starts_with(b"PG") {
        bail!("not a Blu-ray subtitle stream");
    }
    let mut palettes: HashMap<u8, [(u8, u8, u8, u8); 256]> = HashMap::new();
    let mut objects: HashMap<usize, Object> = HashMap::new();
    let mut out: Vec<Picture> = vec![];
    // what the current composition shows: (object id, x, y, palette id, start)
    let mut showing: Vec<(usize, i64, i64, u8, i64)> = vec![];
    let mut pending: Option<(i64, Vec<(usize, i64, i64)>, u8, usize, usize)> = None;
    // what came in since the last change of the screen: the line that is showing was drawn without it
    let (mut new_objects, mut new_palettes): (HashMap<usize, Object>, HashMap<u8, [(u8, u8, u8, u8); 256]>) = Default::default();
    let mut frame = (1920usize, 1080usize);
    let mut i = 0usize;
    let close = |showing: &mut Vec<(usize, i64, i64, u8, i64)>, at: i64, out: &mut Vec<Picture>,
                 objects: &HashMap<usize, Object>, palettes: &HashMap<u8, [(u8, u8, u8, u8); 256]>, frame: (usize, usize)| {
        for (oid, _, y, pal, start) in showing.drain(..) {
            let (Some(o), Some(p)) = (objects.get(&oid), palettes.get(&pal)) else { continue };
            if o.width == 0 || o.height == 0 || at <= start {
                continue;
            }
            let idx = decode_rle(&o.data, o.width, o.height);
            // text = bright and opaque; outline (dark) and transparency become background
            let light: Vec<f32> = p.iter().map(|&(yv, _, _, a)| ((yv as f32 - 16.0).max(0.0) * 255.0 / 219.0 * a as f32 / 255.0).min(255.0)).collect();
            let gain = fade(&light, &idx);
            let gray: Vec<u8> = idx.iter().map(|&c| (255.0 - (light[c as usize] * gain).min(255.0)) as u8).collect();
            out.push(Picture { start, end: at, y, width: o.width, height: o.height, frame_height: frame.1, gray });
        }
    };
    while i + 13 <= sup.len() {
        if &sup[i..i + 2] != b"PG" {
            bail!("damaged subtitle stream at byte {i}");
        }
        let pts = u32::from_be_bytes([sup[i + 2], sup[i + 3], sup[i + 4], sup[i + 5]]) as i64 / 90;
        let typ = sup[i + 10];
        let size = be16(sup, i + 11);
        let s = &sup[i + 13..(i + 13 + size).min(sup.len())];
        i += 13 + size;
        match typ {
            0x16 if s.len() >= 11 => {
                // presentation: which objects to show from now on
                frame = (be16(s, 0), be16(s, 2));
                let palette = s[9];
                let n = s[10] as usize;
                let mut objs = vec![];
                let mut k = 11;
                for _ in 0..n {
                    if k + 8 > s.len() {
                        break;
                    }
                    let oid = be16(s, k);
                    let cropped = s[k + 3] & 0x80 != 0;
                    objs.push((oid, be16(s, k + 4) as i64, be16(s, k + 6) as i64));
                    k += if cropped { 16 } else { 8 };
                }
                pending = Some((pts, objs, palette, frame.0, frame.1));
            }
            0x14 if s.len() >= 2 => {
                let mut pal = new_palettes.get(&s[0]).or(palettes.get(&s[0])).copied().unwrap_or([(16, 128, 128, 0); 256]);
                for e in s[2..].chunks_exact(5) {
                    pal[e[0] as usize] = (e[1], e[2], e[3], e[4]);
                }
                new_palettes.insert(s[0], pal);
            }
            0x15 if s.len() >= 4 => {
                let oid = be16(s, 0);
                let first = s[3] & 0x80 != 0;
                if first && s.len() >= 11 {
                    new_objects.insert(oid, Object { width: be16(s, 7), height: be16(s, 9), data: s[11..].to_vec() });
                } else if let Some(o) = new_objects.get_mut(&oid) {
                    o.data.extend_from_slice(&s[4..]);
                }
            }
            0x80 => {
                // end of display set: apply the presentation
                if let Some((at, objs, pal, _, _)) = pending.take() {
                    // the same picture sent again isn't a new line; another one under the same number is
                    let redrawn = |id: usize| new_objects.get(&id).map(|n| objects.get(&id).map(|o| o.data != n.data || o.width != n.width || o.height != n.height).unwrap_or(true)).unwrap_or(false);
                    let same = objs.len() == showing.len()
                        && objs.iter().zip(&showing).all(|(a, b)| a.0 == b.0 && a.1 == b.1 && a.2 == b.2 && !redrawn(a.0));
                    if same && !objs.is_empty() {
                        // fading out changes only the colors: the brightest ones are the ones to read
                        let light = |p: &[(u8, u8, u8, u8); 256]| p.iter().map(|e| (e.0 as u32).saturating_sub(16) * e.3 as u32).sum::<u32>();
                        let now = showing.first().and_then(|s| palettes.get(&s.3)).map(light).unwrap_or(0);
                        if new_palettes.get(&pal).or(palettes.get(&pal)).map(light).unwrap_or(0) >= now {
                            palettes.extend(new_palettes.drain());
                            showing.iter_mut().for_each(|s| s.3 = pal);
                        }
                        new_palettes.clear();
                        new_objects.clear();
                    }
                    if !same || objs.is_empty() {
                        close(&mut showing, at, &mut out, &objects, &palettes, frame); // as it was on screen
                        objects.extend(new_objects.drain());
                        palettes.extend(new_palettes.drain());
                        for (oid, x, y) in objs {
                            showing.push((oid, x, y, pal, at));
                        }
                    }
                }
            }
            _ => {}
        }
    }
    let last = showing.iter().map(|s| s.4).max().unwrap_or(0).max(out.last().map(|p| p.end).unwrap_or(0)) + 5000;
    close(&mut showing, last, &mut out, &objects, &palettes, frame);
    out.sort_by_key(|p| (p.start, p.y));
    Ok(out)
}

/// White border around the picture and how much it is enlarged for the OCR engine (`variant` 0 or 1: two different
/// looks at the same picture).
pub const BORDER: usize = 24;
pub fn scale(p: &Picture, variant: u8) -> usize {
    let base = if p.height < 220 { 2 } else { 1 };
    base + [0, 1, 2, 1, 2, 0][variant as usize % 6]
}

/// The picture as a PGM file (what the OCR engine reads), smoothly enlarged. Variants 1, 4 and 5 are made pure black and
/// white (at different levels); 3 is thinned a little.
pub fn to_pgm(p: &Picture, variant: u8) -> Vec<u8> {
    let k = scale(p, variant);
    let (w, h) = (p.width * k + 2 * BORDER, p.height * k + 2 * BORDER);
    let mut img = vec![255u8; w * h];
    // between which two picture pixels every enlarged one lies (+1: a white one is put around the picture), and how far
    let between = |n: usize| -> Vec<(usize, f32)> {
        (0..n * k).map(|v| {
            let f = (v as f32 + 0.5) / k as f32 - 0.5;
            ((f.floor() + 1.0) as usize, f - f.floor())
        }).collect()
    };
    let (xs, ys) = (between(p.width), between(p.height));
    // a picture row, stretched sideways (row 0 is the white one above the picture)
    let stretch = |row: usize, out: &mut Vec<f32>| {
        let mut px = vec![255f32; p.width + 2];
        if row > 0 && row <= p.height {
            px[1..=p.width].iter_mut().zip(&p.gray[(row - 1) * p.width..]).for_each(|(a, b)| *a = *b as f32);
        }
        out.clear();
        out.extend(xs.iter().map(|&(x, t)| px[x] * (1.0 - t) + px[x + 1] * t));
    };
    let (mut top, mut bottom, mut have) = (vec![], vec![], usize::MAX);
    for (y, &(row, t)) in ys.iter().enumerate() {
        if have != row {
            if row > 0 && have == row - 1 {
                std::mem::swap(&mut top, &mut bottom);
            } else {
                stretch(row, &mut top);
            }
            stretch(row + 1, &mut bottom);
            have = row;
        }
        let start = (y + BORDER) * w + BORDER;
        let line = img[start..start + xs.len()].iter_mut().zip(top.iter().zip(&bottom).map(|(a, b)| a * (1.0 - t) + b * t));
        let cut = |v: f32, at: f32| if v < at { 0 } else { 255 };
        match variant {
            1 => line.for_each(|(o, v)| *o = cut(v, 128.0)),
            3 => line.for_each(|(o, v)| *o = (v * 1.4).min(255.0) as u8),
            4 => line.for_each(|(o, v)| *o = cut(v, 100.0)),
            5 => line.for_each(|(o, v)| *o = cut(v, 150.0)),
            _ => line.for_each(|(o, v)| *o = v as u8),
        }
    }
    let mut out = format!("P5\n{w} {h}\n255\n").into_bytes();
    out.extend_from_slice(&img);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every pixel worked out by itself: what `to_pgm` has to give, to the bit.
    fn plain(p: &Picture, variant: u8) -> Vec<u8> {
        let k = scale(p, variant);
        let (w, h) = (p.width * k + 2 * BORDER, p.height * k + 2 * BORDER);
        let mut img = vec![255u8; w * h];
        let at = |x: i64, y: i64| -> f32 {
            if x < 0 || y < 0 || x >= p.width as i64 || y >= p.height as i64 { 255.0 } else { p.gray[y as usize * p.width + x as usize] as f32 }
        };
        for y in 0..p.height * k {
            let fy = (y as f32 + 0.5) / k as f32 - 0.5;
            let (y0, ty) = (fy.floor(), fy - fy.floor());
            for x in 0..p.width * k {
                let fx = (x as f32 + 0.5) / k as f32 - 0.5;
                let (x0, tx) = (fx.floor(), fx - fx.floor());
                let (xi, yi) = (x0 as i64, y0 as i64);
                let top = at(xi, yi) * (1.0 - tx) + at(xi + 1, yi) * tx;
                let bottom = at(xi, yi + 1) * (1.0 - tx) + at(xi + 1, yi + 1) * tx;
                let v = top * (1.0 - ty) + bottom * ty;
                img[(y + BORDER) * w + x + BORDER] = match variant {
                    1 => if v < 128.0 { 0 } else { 255 },
                    3 => (v * 1.4).min(255.0) as u8,
                    4 => if v < 100.0 { 0 } else { 255 },
                    5 => if v < 150.0 { 0 } else { 255 },
                    _ => v as u8,
                };
            }
        }
        let mut out = format!("P5\n{w} {h}\n255\n").into_bytes();
        out.extend_from_slice(&img);
        out
    }

    #[test]
    fn fading_letters_are_brought_up() {
        let light: Vec<f32> = (0..256).map(|v| v as f32).collect();
        let picture = |parts: &[(u8, usize)]| parts.iter().flat_map(|&(v, n)| vec![v; n]).collect::<Vec<u8>>();
        assert_eq!(fade(&light, &picture(&[(0, 9000), (100, 3000), (222, 120), (63, 118)])), 2.55); // half faded in
        assert_eq!(fade(&light, &picture(&[(0, 9000), (255, 3000), (120, 400)])), 1.0); // plain white
        assert_eq!(fade(&light, &picture(&[(0, 9000), (255, 1500), (60, 3000)])), 1.0); // white with a gray outline
    }
    #[test]
    fn enlarging_is_exact() {
        for (width, height) in [(1, 1), (2, 1), (1, 3), (37, 21), (64, 219), (53, 220), (400, 97)] {
            let gray: Vec<u8> = (0..width * height).map(|_| match rand::random::<u8>() { v if v % 3 == 0 => 255, v if v % 3 == 1 => 0, _ => rand::random() }).collect();
            let p = Picture { start: 0, end: 1, y: 0, width, height, frame_height: 1080, gray };
            for variant in 0..6 {
                assert!(to_pgm(&p, variant) == plain(&p, variant), "{width}x{height} variant {variant}");
            }
        }
    }
}
