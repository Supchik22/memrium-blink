//! A better picture from a small laptop camera, without a switch to turn: every fraction of a second the frame is looked
//! at (a few thousand pixels of it) and a correction worked out for what the camera sees, which the card applies as it
//! draws: white balance (a warm room under a lamp does not stay yellow), levels (a grey, washed-out frame gets its
//! blacks and whites back), a lift of the middle tones (a dim room is brightened, a bright one left alone), a little
//! more colour and an unsharp mask. The numbers move slowly towards what is wanted, so the picture never pumps.
//! A saved photo gets the same correction.

use super::gesture::small;
use chebrium::live::{Frame, Grade};
use std::time::{Duration, Instant};

/// How often the frame is looked at.
const EVERY: Duration = Duration::from_millis(200);
/// How far each look moves the correction towards what is wanted (about 1.5 s to settle).
const FOLLOW: f32 = 0.13;
const SHARPEN: f32 = 0.5;
const SATURATION: f32 = 1.10;

#[derive(Clone)]
pub struct Enhance {
    pub on: bool,
    /// how much of the correction is applied: 0 (none) .. 1 (all of it)
    pub amount: f32,
    /// show the picture as the camera sends it for now
    pub bypass: bool,
    grade: Option<Grade>,
    last: Instant,
}

impl Enhance {
    pub fn new(on: bool) -> Enhance {
        Enhance { on, amount: 1.0, bypass: false, grade: None, last: Instant::now() - EVERY }
    }

    /// The correction to draw with now (none while it is off or before the first look).
    pub fn grade(&self) -> Option<Grade> {
        if self.on && !self.bypass { self.grade.map(|g| scaled(g, self.amount)) } else { None }
    }

    /// Look at `f` when it is time; true when the correction moved (the picture should be drawn again).
    pub fn watch(&mut self, f: &Frame) -> bool {
        if !self.on || self.last.elapsed() < EVERY {
            return false;
        }
        self.last = Instant::now();
        let img = small(f);
        let want = wanted(&img.px);
        self.grade = Some(match self.grade {
            None => want,
            Some(g) => blend(g, want, FOLLOW),
        });
        true
    }

    /// The same correction on a picture of straight RGB bytes (a photo that is saved).
    pub fn apply(&self, rgb: &mut [u8], w: usize, h: usize) {
        let Some(g) = self.grade() else { return };
        // a table per channel: the gain, the levels and the lift
        let table = |gain: f32| -> [u8; 256] {
            let mut t = [0u8; 256];
            for (i, o) in t.iter_mut().enumerate() {
                let x = (i as f32 / 255.0 * gain - g.black) / (g.white - g.black).max(0.05);
                *o = (x.clamp(0.0, 1.0).powf(g.gamma.max(0.05)) * 255.0 + 0.5) as u8;
            }
            t
        };
        let (tr, tg, tb) = (table(g.gain[0]), table(g.gain[1]), table(g.gain[2]));
        for p in rgb.chunks_exact_mut(3) {
            let (r, gg, b) = (tr[p[0] as usize] as f32, tg[p[1] as usize] as f32, tb[p[2] as usize] as f32);
            let l = 0.299 * r + 0.587 * gg + 0.114 * b;
            p[0] = (l + (r - l) * g.saturation).clamp(0.0, 255.0) as u8;
            p[1] = (l + (gg - l) * g.saturation).clamp(0.0, 255.0) as u8;
            p[2] = (l + (b - l) * g.saturation).clamp(0.0, 255.0) as u8;
        }
        if g.sharpen > 0.0 && w > 2 && h > 2 {
            let src = rgb.to_vec();
            for y in 1..h - 1 {
                for x in 1..w - 1 {
                    for k in 0..3 {
                        let at = |xx: usize, yy: usize| src[(yy * w + xx) * 3 + k] as f32;
                        let blur = (at(x - 1, y) + at(x + 1, y) + at(x, y - 1) + at(x, y + 1)) * 0.25;
                        let c = at(x, y);
                        rgb[(y * w + x) * 3 + k] = (c + (c - blur) * g.sharpen).clamp(0.0, 255.0) as u8;
                    }
                }
            }
        }
    }
}

/// The correction a picture (straight RGB bytes) needs.
fn wanted(px: &[u8]) -> Grade {
    let n = (px.len() / 3).max(1) as f32;
    let mut hist = [0u32; 256];
    let mut sum = [0f32; 3];
    for p in px.chunks_exact(3) {
        let l = (0.299 * p[0] as f32 + 0.587 * p[1] as f32 + 0.114 * p[2] as f32) as usize;
        hist[l.min(255)] += 1;
        for k in 0..3 {
            sum[k] += p[k] as f32;
        }
    }
    let percentile = |q: f32| -> f32 {
        let target = (n * q) as u32;
        let mut seen = 0;
        for (i, c) in hist.iter().enumerate() {
            seen += c;
            if seen >= target {
                return i as f32 / 255.0;
            }
        }
        1.0
    };
    let mean = [sum[0] / n / 255.0 + 1e-4, sum[1] / n / 255.0 + 1e-4, sum[2] / n / 255.0 + 1e-4];
    // levels: a little of the darkest and the brightest end is cut off, so a grey frame gets its contrast back
    let black = (percentile(0.01) * 0.9).clamp(0.0, 0.10);
    let white = percentile(0.995).clamp(0.80, 1.0);
    // white balance by the grey world, anchored on green and only part of the way (a warm evening should stay warm)
    let pull = |m: f32| 1.0 + ((mean[1] / m).clamp(0.80, 1.25) - 1.0) * 0.6;
    let gain = [pull(mean[0]), 1.0, pull(mean[2])];
    // the middle tones: after the above, a dim picture is lifted towards a mean of 0.42; a bright one is left alone
    let mean_l = 0.299 * mean[0] * gain[0] + 0.587 * mean[1] + 0.114 * mean[2] * gain[2];
    let m = ((mean_l - black) / (white - black).max(0.05)).clamp(0.02, 0.98);
    let gamma = if m < 0.42 { (0.42f32.ln() / m.ln()).clamp(0.55, 1.0) } else { 1.0 };
    Grade { gain, gamma, black, white, sharpen: SHARPEN, saturation: SATURATION }
}

/// The correction `g` taken `t` of the way from "no correction".
fn scaled(g: Grade, t: f32) -> Grade {
    let t = t.clamp(0.0, 1.0);
    let m = |x: f32, id: f32| id + (x - id) * t;
    Grade { gain: [m(g.gain[0], 1.0), m(g.gain[1], 1.0), m(g.gain[2], 1.0)], gamma: m(g.gamma, 1.0), black: m(g.black, 0.0), white: m(g.white, 1.0), sharpen: m(g.sharpen, 0.0), saturation: m(g.saturation, 1.0) }
}

fn blend(a: Grade, b: Grade, t: f32) -> Grade {
    let m = |x: f32, y: f32| x + (y - x) * t;
    Grade { gain: [m(a.gain[0], b.gain[0]), m(a.gain[1], b.gain[1]), m(a.gain[2], b.gain[2])], gamma: m(a.gamma, b.gamma), black: m(a.black, b.black), white: m(a.white, b.white), sharpen: b.sharpen, saturation: b.saturation }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn flat(rgb: [u8; 3]) -> Vec<u8> {
        (0..64 * 36).flat_map(|_| rgb).collect()
    }

    #[test]
    fn a_dim_picture_is_brightened_and_a_bright_one_left_alone() {
        assert!(wanted(&flat([40, 40, 40])).gamma < 0.8);
        assert_eq!(wanted(&flat([200, 200, 200])).gamma, 1.0);
    }

    #[test]
    fn a_yellow_cast_is_pulled_back_a_little() {
        let g = wanted(&flat([180, 150, 90]));
        assert!(g.gain[0] < 1.0 && g.gain[2] > 1.0, "{:?}", g.gain);
        // partly: not all the way to grey
        assert!(g.gain[2] < 1.25);
    }

    #[test]
    fn the_saved_photo_gets_the_correction_too() {
        let mut e = Enhance::new(true);
        e.grade = Some(wanted(&flat([40, 40, 40])));
        let mut px = flat([40, 40, 40]);
        e.apply(&mut px, 64, 36);
        assert!(px[0] > 40, "{}", px[0]);
        e.on = false;
        let mut same = flat([40, 40, 40]);
        e.apply(&mut same, 64, 36);
        assert_eq!(same[0], 40);
    }
}
