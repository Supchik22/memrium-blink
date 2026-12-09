//! A burst of frames made into one photo, after the way of HDR+: every frame is aligned to the first in tiles (coarse
//! to fine over a pyramid), then averaged into it block by block, each block weighed by how well it agrees with the
//! first frame, so whatever moved is taken from the first frame alone and leaves no ghost. Noise falls with the number
//! of frames without any smearing; what is left is developed: brightness (for frames taken darker on purpose), colour
//! noise, and sharpness that grows towards the corners, where the lens is weakest.
//!
//! Frames are YUV 4:2:0 as the camera gives them; the width and height must be multiples of 4.

use std::sync::mpsc::{channel, Sender};
use std::thread::{self, JoinHandle};
use std::time::Instant;

/// The planes of a YUV 4:2:0 picture as Android's `Image` hands them out (U and V may share memory).
pub struct Planes<'a> {
    pub y: &'a [u8],
    pub y_stride: usize,
    pub u: &'a [u8],
    pub v: &'a [u8],
    pub uv_stride: usize,
    pub uv_pixel: usize,
}

/// One frame, packed: Y, then U and V interleaved at half the size each way.
pub struct Frame {
    y: Vec<u8>,
    uv: Vec<u8>,
}

impl Frame {
    pub fn copy(w: usize, h: usize, p: &Planes) -> Frame {
        let mut y = vec![0u8; w * h];
        for r in 0..h {
            y[r * w..r * w + w].copy_from_slice(&p.y[r * p.y_stride..r * p.y_stride + w]);
        }
        let (cw, ch) = (w / 2, h / 2);
        let mut uv = vec![0u8; cw * ch * 2];
        for r in 0..ch {
            let row = &mut uv[r * w..r * w + w];
            let base = r * p.uv_stride;
            for c in 0..cw {
                let at = base + c * p.uv_pixel;
                row[2 * c] = p.u[at];
                row[2 * c + 1] = p.v[at];
            }
        }
        Frame { y, uv }
    }

    /// A frame from packed planes (for tests and the bench).
    pub fn from_packed(y: Vec<u8>, uv: Vec<u8>) -> Frame {
        Frame { y, uv }
    }
}

/// How the merged picture is developed.
#[derive(Clone, Copy)]
pub struct Develop {
    /// Brightness to give back, for frames taken darker than the light called for (1 = none).
    pub gain: f32,
    /// Sharpening in the middle of the picture, and how much more in the corners (0.6 and 1.0 are good).
    pub sharpen: f32,
    pub corners: f32,
    /// Saved as a mirror shows it (the front camera's own way): 0 not, 1 its columns turned round, 2 its rows (for a
    /// picture that stands on its side until it is shown, as the camera's sensor gives it).
    pub mirror: u8,
}

/// A frame's pyramid: the luma at a quarter, a sixteenth and a sixty-fourth of the size each way.
struct Pyramid {
    levels: Vec<(Vec<u8>, usize, usize)>,
}

fn down4(src: &[u8], w: usize, h: usize) -> (Vec<u8>, usize, usize) {
    let (dw, dh) = (w / 4, h / 4);
    let mut out = vec![0u8; dw * dh];
    for y in 0..dh {
        for x in 0..dw {
            let mut s = 0u32;
            for j in 0..4 {
                let row = &src[(4 * y + j) * w + 4 * x..(4 * y + j) * w + 4 * x + 4];
                s += row[0] as u32 + row[1] as u32 + row[2] as u32 + row[3] as u32;
            }
            out[y * dw + x] = ((s + 8) / 16) as u8;
        }
    }
    (out, dw, dh)
}

impl Pyramid {
    fn of(y: &[u8], w: usize, h: usize) -> Pyramid {
        let l1 = down4(y, w, h);
        let l2 = down4(&l1.0, l1.1, l1.2);
        let l3 = down4(&l2.0, l2.1, l2.2);
        Pyramid { levels: vec![l1, l2, l3] }
    }
}

/// The sum of absolute differences of a tile and the same tile of `b` moved by (dx, dy), on every `step`-th row (the
/// rows whole, so the phone compares sixteen pixels at once).
fn sad(a: &[u8], b: &[u8], w: usize, h: usize, x0: i32, y0: i32, t: i32, dx: i32, dy: i32, step: usize) -> u32 {
    let (wi, hi) = (w as i32, h as i32);
    // the part of the tile whose moved twin lies in the picture
    let xs = x0.max(0).max(-dx);
    let xe = (x0 + t).min(wi).min(wi - dx);
    let ys = y0.max(0).max(-dy);
    let ye = (y0 + t).min(hi).min(hi - dy);
    if xe - xs < 4 || ye - ys < 1 {
        return u32::MAX / 4;
    }
    let mut s = 0u32;
    let mut n = 0u32;
    let mut y = ys;
    while y < ye {
        let ra = &a[y as usize * w + xs as usize..y as usize * w + xe as usize];
        let ob = (y + dy) as usize * w;
        let rb = &b[ob + (xs + dx) as usize..ob + (xe + dx) as usize];
        s += ra.iter().zip(rb).map(|(p, q)| p.abs_diff(*q) as u32).sum::<u32>();
        n += (xe - xs) as u32;
        y += step as i32;
    }
    // as if the whole tile had been compared, so a move that leaves part of it out gains nothing by it
    let full = ((t as u32) * (t as u32) / step as u32).max(1);
    (s as u64 * full as u64 / n.max(1) as u64) as u32
}

/// The best move of one tile within `r` of a guess; ties and near ties go to the smaller move.
fn search(a: &[u8], b: &[u8], w: usize, h: usize, x0: i32, y0: i32, t: i32, guess: (i32, i32), r: i32, step: usize) -> (i32, i32) {
    let mut best = guess;
    let mut least = u32::MAX;
    for dy in -r..=r {
        for dx in -r..=r {
            let (mx, my) = (guess.0 + dx, guess.1 + dy);
            let s = sad(a, b, w, h, x0, y0, t, mx, my, step) + (dx.unsigned_abs() + dy.unsigned_abs()) * 2;
            if s < least {
                least = s;
                best = (mx, my);
            }
        }
    }
    best
}

fn threads() -> usize {
    thread::available_parallelism().map(|n| n.get()).unwrap_or(4).clamp(1, 8)
}

/// Runs `f(first, rows)` over `rows` split into bands, one band a thread, each with its own part of `out`
/// (`per` items of `out` a row).
fn bands<T: Send, F: Fn(usize, &mut [T]) + Sync>(out: &mut [T], rows: usize, per: usize, f: F) {
    let n = threads();
    let band = rows.div_ceil(n).max(1);
    thread::scope(|s| {
        for (i, part) in out.chunks_mut(band * per).enumerate() {
            let f = &f;
            s.spawn(move || f(i * band, part));
        }
    });
}

/// Tile size for alignment at full size, and the number of tiles each way.
const TILE: usize = 64;

/// The move of every 64-pixel tile of `frame` that lays it best over `reference`.
fn align(rp: &Pyramid, ry: &[u8], fp: &Pyramid, fy: &[u8], w: usize, h: usize) -> (Vec<(i32, i32)>, usize, usize) {
    // the smallest level: one move for the whole picture
    let (a3, w3, h3) = (&rp.levels[2].0, rp.levels[2].1, rp.levels[2].2);
    let b3 = &fp.levels[2].0;
    let mut global = (0, 0);
    let mut least = u64::MAX;
    for dy in -4i32..=4 {
        for dx in -4i32..=4 {
            // the whole picture but a margin the move may leave empty
            let mut sum = 0u64;
            for y in 4..h3 - 4 {
                let (ra, rb) = (&a3[y * w3..], &b3[(y as i32 + dy) as usize * w3..]);
                for x in 4..w3 - 4 {
                    sum += (ra[x] as i32 - rb[(x as i32 + dx) as usize] as i32).unsigned_abs() as u64;
                }
            }
            let sum = sum + (dx.unsigned_abs() + dy.unsigned_abs()) as u64 * 8;
            if sum < least {
                least = sum;
                global = (dx, dy);
            }
        }
    }
    // level 2: tiles of 16, then level 1: tiles of 16 (64 at full size), then full size
    let (a2, w2, h2) = (&rp.levels[1].0, rp.levels[1].1, rp.levels[1].2);
    let b2 = &fp.levels[1].0;
    let (gw2, gh2) = (w2.div_ceil(16), h2.div_ceil(16));
    let mut off2 = vec![(0i32, 0i32); gw2 * gh2];
    bands(&mut off2, gh2, gw2, |first, part| {
        for (i, o) in part.iter_mut().enumerate() {
            let (tx, ty) = ((i % gw2) as i32, (first + i / gw2) as i32);
            *o = search(a2, b2, w2, h2, tx * 16, ty * 16, 16, (global.0 * 4, global.1 * 4), 4, 1);
        }
    });
    let (a1, w1, h1) = (&rp.levels[0].0, rp.levels[0].1, rp.levels[0].2);
    let b1 = &fp.levels[0].0;
    let (gw, gh) = (w.div_ceil(TILE), h.div_ceil(TILE));
    let mut off1 = vec![(0i32, 0i32); gw * gh];
    bands(&mut off1, gh, gw, |first, part| {
        for (i, o) in part.iter_mut().enumerate() {
            let (tx, ty) = (i % gw, first + i / gw);
            // the level-2 tile under this one's middle
            let (cx, cy) = ((tx * 16 + 8) / 4 / 16, (ty * 16 + 8) / 4 / 16);
            let g = off2[cy.min(gh2 - 1) * gw2 + cx.min(gw2 - 1)];
            *o = search(a1, b1, w1, h1, (tx * 16) as i32, (ty * 16) as i32, 16, (g.0 * 4, g.1 * 4), 4, 1);
        }
    });
    let mut off0 = vec![(0i32, 0i32); gw * gh];
    bands(&mut off0, gh, gw, |first, part| {
        for (i, o) in part.iter_mut().enumerate() {
            let (tx, ty) = (i % gw, first + i / gw);
            let g = off1[ty * gw + tx];
            *o = search(ry, fy, w, h, (tx * TILE) as i32, (ty * TILE) as i32, TILE as i32, (g.0 * 4, g.1 * 4), 2, 4);
        }
    });
    (off0, gw, gh)
}

/// The noise of a picture's luma, as one standard deviation (from the median of a second difference).
fn noise(y: &[u8], w: usize, h: usize) -> f32 {
    let mut hist = [0u32; 1024];
    let mut n = 0u32;
    for r in (8..h - 8).step_by(8) {
        let row = &y[r * w..r * w + w];
        for x in (2..w - 2).step_by(2) {
            let e = (2 * row[x] as i32 - row[x - 1] as i32 - row[x + 1] as i32).unsigned_abs() as usize;
            hist[e.min(1023)] += 1;
            n += 1;
        }
    }
    let mut seen = 0;
    for (e, c) in hist.iter().enumerate() {
        seen += c;
        if seen * 2 >= n {
            // the median of |2a - b - c| for white noise is 0.6745 * sqrt(6) sigma
            return (e as f32 + 0.5) / 1.652;
        }
    }
    1.0
}

struct State {
    w: usize,
    h: usize,
    reference: Option<(Frame, Pyramid)>,
    acc_y: Vec<f32>,
    acc_uv: Vec<f32>,
    /// One weight a 4x4 block (2x2 of each chroma plane).
    weight: Vec<f32>,
    sigma: f32,
    frames: usize,
    align_ms: f32,
    merge_ms: f32,
}

impl State {
    fn take(&mut self, f: Frame) {
        let (w, h) = (self.w, self.h);
        if self.reference.is_none() {
            self.acc_y = f.y.iter().map(|&v| v as f32).collect();
            self.acc_uv = f.uv.iter().map(|&v| v as f32).collect();
            self.weight = vec![1.0; (w / 4) * (h / 4)];
            self.sigma = noise(&f.y, w, h);
            let p = Pyramid::of(&f.y, w, h);
            self.reference = Some((f, p));
            self.frames = 1;
            return;
        }
        let t0 = Instant::now();
        let (r, rp) = self.reference.as_ref().unwrap();
        let fp = Pyramid::of(&f.y, w, h);
        let (off, gw, _) = align(rp, &r.y, &fp, &f.y, w, h);
        if std::env::var_os("BLINK_DEBUG").is_some() {
            let mut seen: Vec<((i32, i32), usize)> = vec![];
            for o in &off {
                match seen.iter_mut().find(|e| e.0 == *o) {
                    Some(e) => e.1 += 1,
                    None => seen.push((*o, 1)),
                }
            }
            seen.sort_by(|a, b| b.1.cmp(&a.1));
            eprintln!("frame {}: moves {:?}", self.frames, &seen[..seen.len().min(5)]);
        }
        let t1 = Instant::now();

        // the difference of two block means of pure noise has this spread
        let sd = 0.36 * self.sigma + 0.6;
        let (lo, hi) = (2.0 * sd, 5.0 * sd + 2.0);
        let (bw, bh) = (w / 4, h / 4);
        let ry = &r.y;
        let (fy, fuv) = (&f.y, &f.uv);
        let off = &off;
        // each band of block rows owns its rows of the sums, the chroma and the weights
        let n = threads();
        let band = bh.div_ceil(n).max(1);
        let (wi, hi_) = (w as i32, h as i32);
        let (cw, ch) = ((w / 2) as i32, (h / 2) as i32);
        thread::scope(|s| {
            let ys = self.acc_y.chunks_mut(band * 4 * w);
            let uvs = self.acc_uv.chunks_mut(band * 2 * w);
            let ws = self.weight.chunks_mut(band * bw);
            for (i, ((ay, auv), wt)) in ys.zip(uvs).zip(ws).enumerate() {
                s.spawn(move || {
                    let first = i * band;
                    let rows = wt.len() / bw;
                    for j in 0..rows {
                        let by = first + j;
                        for bx in 0..bw {
                            let (dx, dy) = off[(by * 4 / TILE) * gw + bx * 4 / TILE];
                            let (x0, y0) = ((bx * 4) as i32, (by * 4) as i32);
                            let inside = x0 + dx >= 0 && x0 + dx + 4 <= wi && y0 + dy >= 0 && y0 + dy + 4 <= hi_;
                            let at = |x: i32, y: i32| -> u8 {
                                if inside {
                                    fy[(y + dy) as usize * w + (x + dx) as usize]
                                } else {
                                    fy[(y + dy).clamp(0, hi_ - 1) as usize * w + (x + dx).clamp(0, wi - 1) as usize]
                                }
                            };
                            let mut d = 0i32;
                            for yy in 0..4 {
                                for xx in 0..4 {
                                    let (x, y) = (x0 + xx, y0 + yy);
                                    d += at(x, y) as i32 - ry[y as usize * w + x as usize] as i32;
                                }
                            }
                            let d = d.unsigned_abs() as f32 / 16.0;
                            let k = ((hi - d) / (hi - lo)).clamp(0.0, 1.0);
                            if k <= 0.0 {
                                continue;
                            }
                            wt[j * bw + bx] += k;
                            for yy in 0..4 {
                                let row = (j * 4 + yy as usize) * w;
                                for xx in 0..4 {
                                    ay[row + bx * 4 + xx as usize] += k * at(x0 + xx, y0 + yy) as f32;
                                }
                            }
                            // chroma at half the size moves half as far
                            let (cdx, cdy) = (dx.div_euclid(2), dy.div_euclid(2));
                            for yy in 0..2 {
                                let cy = (by * 2 + yy) as i32;
                                let sy = (cy + cdy).clamp(0, ch - 1) as usize;
                                let row = (j * 2 + yy) * w;
                                for xx in 0..2 {
                                    let cx = (bx * 2 + xx) as i32;
                                    let sx = (cx + cdx).clamp(0, cw - 1) as usize;
                                    auv[row + 2 * cx as usize] += k * fuv[sy * w + 2 * sx] as f32;
                                    auv[row + 2 * cx as usize + 1] += k * fuv[sy * w + 2 * sx + 1] as f32;
                                }
                            }
                        }
                    }
                });
            }
        });
        self.frames += 1;
        self.align_ms += (t1 - t0).as_secs_f32() * 1000.0;
        self.merge_ms += t1.elapsed().as_secs_f32() * 1000.0;
    }
}

/// A burst being merged: frames go to a thread of their own as they come, so the camera never waits.
pub struct Burst {
    w: usize,
    h: usize,
    tx: Option<Sender<Frame>>,
    worker: Option<JoinHandle<State>>,
    out_y: Vec<u8>,
    out_uv: Vec<u8>,
    mirror: u8,
    pub report: String,
}

impl Burst {
    pub fn new(w: usize, h: usize) -> Burst {
        assert!(w % 4 == 0 && h % 4 == 0 && w >= 64 && h >= 64, "the size must be a multiple of 4");
        let (tx, rx) = channel::<Frame>();
        let worker = thread::spawn(move || {
            let mut s = State { w, h, reference: None, acc_y: vec![], acc_uv: vec![], weight: vec![], sigma: 1.0, frames: 0, align_ms: 0.0, merge_ms: 0.0 };
            for f in rx {
                s.take(f);
            }
            s
        });
        Burst { w, h, tx: Some(tx), worker: Some(worker), out_y: vec![], out_uv: vec![], mirror: 0, report: String::new() }
    }

    pub fn size(&self) -> (usize, usize) {
        (self.w, self.h)
    }

    pub fn add(&self, f: Frame) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(f);
        }
    }

    pub fn add_planes(&self, p: &Planes) {
        self.add(Frame::copy(self.w, self.h, p));
    }

    /// Waits for the last frame to be merged, then develops the picture. False when no frame came at all.
    pub fn finish(&mut self, d: &Develop) -> bool {
        self.tx = None;
        let Some(worker) = self.worker.take() else { return !self.out_y.is_empty() };
        let Ok(mut s) = worker.join() else { return false };
        if s.frames == 0 {
            return false;
        }
        let t0 = Instant::now();
        develop(&mut s, d, &mut self.out_y, &mut self.out_uv);
        self.mirror = d.mirror;
        let mean = s.weight.iter().sum::<f32>() / s.weight.len().max(1) as f32;
        self.report = format!(
            "{} frames ({:.1} on average), noise {:.2}, align {:.0} ms, merge {:.0} ms, develop {:.0} ms",
            s.frames, mean, s.sigma, s.align_ms, s.merge_ms, t0.elapsed().as_secs_f32() * 1000.0
        );
        true
    }

    /// The developed picture into planes laid out like `Planes` (an encoder's input, a JPEG's NV21).
    ///
    /// # Safety
    /// The pointers must address planes big enough for the size and strides given; U and V may overlap.
    pub unsafe fn write(&self, y: *mut u8, y_stride: usize, u: *mut u8, v: *mut u8, uv_stride: usize, uv_pixel: usize) {
        let (w, h) = (self.w, self.h);
        if self.out_y.len() < w * h {
            return;
        }
        for r in 0..h {
            let from = if self.mirror == 2 { h - 1 - r } else { r };
            let src = &self.out_y[from * w..from * w + w];
            let dst = y.add(r * y_stride);
            if self.mirror == 1 {
                for x in 0..w {
                    *dst.add(x) = src[w - 1 - x];
                }
            } else {
                std::ptr::copy_nonoverlapping(src.as_ptr(), dst, w);
            }
        }
        let cw = w / 2;
        for r in 0..h / 2 {
            let from = if self.mirror == 2 { h / 2 - 1 - r } else { r };
            let src = &self.out_uv[from * w..from * w + w];
            for c in 0..cw {
                let sc = if self.mirror == 1 { cw - 1 - c } else { c };
                *u.add(r * uv_stride + c * uv_pixel) = src[2 * sc];
                *v.add(r * uv_stride + c * uv_pixel) = src[2 * sc + 1];
            }
        }
    }

    pub fn luma(&self) -> &[u8] {
        &self.out_y
    }

    pub fn chroma(&self) -> &[u8] {
        &self.out_uv
    }
}

/// Brightness from `y` (0..255, as stored) with `gain` given back in linear light, the highlights rolled off softly
/// so nothing that was not white before turns white.
fn tone_table(gain: f32) -> Vec<f32> {
    let to_lin = |v: f32| if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) };
    let to_srgb = |v: f32| if v <= 0.0031308 { v * 12.92 } else { 1.055 * v.powf(1.0 / 2.4) - 0.055 };
    let k = 0.55f32;
    // the shoulder: f(k) = k, f'(k) = 1, f(gain) = 1
    let c = if gain > 1.0 { ((gain - k) / (1.0 - k) - 1.0) / (gain - k) } else { 0.0 };
    (0..=4096)
        .map(|i| {
            let x = to_lin(i as f32 / 4096.0) * gain;
            let o = if x <= k { x } else { k + (x - k) / (1.0 + (x - k) * c) };
            to_srgb(o.min(1.0)) * 255.0
        })
        .collect()
}

fn develop(s: &mut State, d: &Develop, out_y: &mut Vec<u8>, out_uv: &mut Vec<u8>) {
    let (w, h) = (s.w, s.h);
    let bw = w / 4;
    // the average of the frames
    {
        let weight = &s.weight;
        bands(&mut s.acc_y, h, w, |first, part| {
            for (j, row) in part.chunks_mut(w).enumerate() {
                let wr = &weight[((first + j) / 4) * bw..];
                for (x, v) in row.iter_mut().enumerate() {
                    *v /= wr[x / 4];
                }
            }
        });
        bands(&mut s.acc_uv, h / 2, w, |first, part| {
            for (j, row) in part.chunks_mut(w).enumerate() {
                let wr = &weight[((first + j) / 2) * bw..];
                for (x, v) in row.iter_mut().enumerate() {
                    *v /= wr[x / 4];
                }
            }
        });
    }
    let mean = s.weight.iter().sum::<f32>() / s.weight.len().max(1) as f32;
    // the noise left after merging, in the developed picture
    let left = s.sigma / mean.max(1.0).sqrt() * d.gain.max(1.0).powf(0.45);

    let table = tone_table(d.gain);
    let tone = |v: f32| -> f32 {
        let i = (v * 16.0).clamp(0.0, 4095.0);
        let a = i as usize;
        let f = i - a as f32;
        table[a] + (table[a + 1] - table[a]) * f
    };
    let brighten = d.gain > 1.001;

    // chroma: as much more colour as the brightness gained (the same saturation), then its noise smoothed away
    let (cw, ch) = (w / 2, h / 2);
    let mut uv = vec![0f32; cw * ch * 2];
    {
        let ay = &s.acc_y;
        let auv = &s.acc_uv;
        let tone = &tone;
        bands(&mut uv, ch, w, |first, part| {
            for (j, row) in part.chunks_mut(w).enumerate() {
                let cy = first + j;
                let src = &auv[cy * w..cy * w + w];
                for cx in 0..cw {
                    let mut ratio = 1.0;
                    if brighten {
                        let (x, y) = (2 * cx, 2 * cy);
                        let m = (ay[y * w + x] + ay[y * w + x + 1] + ay[(y + 1) * w + x] + ay[(y + 1) * w + x + 1]) / 4.0;
                        ratio = (tone(m) / m.max(1.0)).clamp(0.6, 3.0);
                    }
                    row[2 * cx] = 128.0 + (src[2 * cx] - 128.0) * ratio;
                    row[2 * cx + 1] = 128.0 + (src[2 * cx + 1] - 128.0) * ratio;
                }
            }
        });
    }
    // colour noise: a box over the half-size chroma, wider where there is more noise
    let r = if left > 3.0 { 2 } else { 1 };
    let mut tmp = vec![0f32; uv.len()];
    {
        let src = &uv;
        bands(&mut tmp, ch, w, |first, part| {
            for (j, row) in part.chunks_mut(w).enumerate() {
                let line = &src[(first + j) * w..(first + j) * w + w];
                for cx in 0..cw {
                    let (a, b) = (cx.saturating_sub(r), (cx + r).min(cw - 1));
                    let (mut su, mut sv) = (0.0, 0.0);
                    for k in a..=b {
                        su += line[2 * k];
                        sv += line[2 * k + 1];
                    }
                    let n = (b - a + 1) as f32;
                    row[2 * cx] = su / n;
                    row[2 * cx + 1] = sv / n;
                }
            }
        });
    }
    out_uv.resize(uv.len(), 0);
    {
        let src = &tmp;
        bands(out_uv, ch, w, |first, part| {
            for (j, row) in part.chunks_mut(w).enumerate() {
                let cy = first + j;
                let (a, b) = (cy.saturating_sub(r), (cy + r).min(ch - 1));
                let n = (b - a + 1) as f32;
                for i in 0..w {
                    let mut s = 0.0;
                    for k in a..=b {
                        s += src[k * w + i];
                    }
                    row[i] = (s / n).round().clamp(0.0, 255.0) as u8;
                }
            }
        });
    }
    drop(tmp);
    drop(uv);

    // luma: the tone, then sharpness, more towards the corners and none for what is only noise
    if brighten {
        let tone = &tone;
        bands(&mut s.acc_y, h, w, |_, part| {
            for v in part.iter_mut() {
                *v = tone(*v);
            }
        });
    }
    out_y.resize(w * h, 0);
    let src = &s.acc_y;
    let core = 1.5 * left + 0.5;
    let (mx, my) = (w as f32 / 2.0, h as f32 / 2.0);
    let far = mx * mx + my * my;
    bands(out_y, h, w, |first, part| {
        for (j, row) in part.chunks_mut(w).enumerate() {
            let y = first + j;
            let (up, down) = (y.saturating_sub(1), (y + 1).min(h - 1));
            let (ru, rc, rd) = (&src[up * w..up * w + w], &src[y * w..y * w + w], &src[down * w..down * w + w]);
            let dy = y as f32 - my;
            for x in 0..w {
                let (l, r) = (x.saturating_sub(1), (x + 1).min(w - 1));
                let blur = (ru[l] + 2.0 * ru[x] + ru[r] + 2.0 * (rc[l] + 2.0 * rc[x] + rc[r]) + rd[l] + 2.0 * rd[x] + rd[r]) / 16.0;
                let detail = rc[x] - blur;
                let cored = if detail > core { detail - core } else if detail < -core { detail + core } else { 0.0 };
                let dx = x as f32 - mx;
                let amount = d.sharpen * (1.0 + d.corners * (dx * dx + dy * dy) / far);
                row[x] = (rc[x] + amount * cored).round().clamp(0.0, 255.0) as u8;
            }
        }
    });
}
