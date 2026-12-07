//! Reactions drawn over the preview when a gesture is recognised: a big icon that pops in, with small icons or confetti
//! drifting away from the hand. Everything is a function of the reaction's age, so there is no state to step.

use super::gesture::Gesture;
use chebrium::app::Host;
use chebrium::ui::Ui;
use std::time::{Duration, Instant};

const LIFE: f32 = 2.6;

struct Burst {
    gesture: Gesture,
    start: Instant,
    /// where the hand was, 0..1 of the window
    at: [f32; 2],
    seed: u32,
}

#[derive(Default)]
pub struct Effects {
    bursts: Vec<Burst>,
    count: u32,
}

/// A cheap deterministic 0..1 sequence per (burst, particle, channel).
fn rnd(seed: u32, i: u32, k: u32) -> f32 {
    let mut x = seed.wrapping_mul(0x9E37_79B1) ^ i.wrapping_mul(0x85EB_CA6B) ^ k.wrapping_mul(0xC2B2_AE35);
    x ^= x >> 15;
    x = x.wrapping_mul(0x2C1B_3C6D);
    x ^= x >> 12;
    x = x.wrapping_mul(0x297A_2D39);
    x ^= x >> 15;
    (x & 0xFFFF) as f32 / 65535.0
}

const CONFETTI: [[f32; 3]; 6] = [[1.0, 0.36, 0.4], [1.0, 0.78, 0.2], [0.3, 0.8, 0.5], [0.3, 0.6, 1.0], [0.7, 0.45, 1.0], [1.0, 0.55, 0.25]];

impl Effects {
    pub fn trigger(&mut self, gesture: Gesture, at: [f32; 2]) {
        self.count += 1;
        self.bursts.push(Burst { gesture, start: Instant::now(), at, seed: self.count * 7919 });
    }

    pub fn draw(&mut self, ui: &mut Ui<'_>, size: [f32; 2], host: &mut Host, mirrored: bool) {
        let [w, h] = size;
        self.bursts.retain(|b| b.start.elapsed() < Duration::from_secs_f32(LIFE));
        for b in &self.bursts {
            let t = b.start.elapsed().as_secs_f32();
            let fade = (1.0 - (t - (LIFE - 0.8)).max(0.0) / 0.8).clamp(0.0, 1.0);
            let (icon, tint) = match b.gesture {
                Gesture::Like => ("thumbs-up", [0.35, 0.65, 1.0]),
                Gesture::Dislike => ("thumbs-down", [1.0, 0.45, 0.42]),
                Gesture::Peace => ("party-popper", [1.0, 0.8, 0.3]),
            };
            // the hand is where the camera saw it; a mirrored preview flips that
            let hx = if mirrored { 1.0 - b.at[0] } else { b.at[0] };
            let origin = [hx * w, b.at[1] * h];

            // a damped spring towards 1: pops past the size and settles
            let pop = 1.0 - (-7.0 * t).exp() * (16.0 * t).cos();
            let big = 150.0 * pop.max(0.0);
            let disc = big * 1.05;
            ui.fill([w / 2.0 - disc / 2.0, h * 0.42 - disc / 2.0, disc, disc], disc / 2.0, [0.0, 0.0, 0.0], 0.28 * fade * pop.clamp(0.0, 1.0));
            ui.glyph(w / 2.0, h * 0.42, big * 0.62, icon, tint, fade);

            match b.gesture {
                Gesture::Peace => {
                    for i in 0..46 {
                        let x = rnd(b.seed, i, 0) * w + (t * (2.0 + rnd(b.seed, i, 1) * 3.0) + i as f32).sin() * 22.0;
                        let y = -30.0 + (t - rnd(b.seed, i, 2) * 0.5).max(0.0) * (160.0 + rnd(b.seed, i, 3) * 220.0);
                        let c = CONFETTI[(rnd(b.seed, i, 4) * 6.0) as usize % 6];
                        let (cw, ch) = (6.0 + rnd(b.seed, i, 5) * 6.0, 9.0 + rnd(b.seed, i, 6) * 7.0);
                        // flutter: the piece seems to turn by changing its width
                        let flip = (t * 6.0 + i as f32 * 1.7).cos().abs().max(0.25);
                        ui.fill([x - cw * flip / 2.0, y, cw * flip, ch], 1.5, c, fade);
                    }
                }
                g => {
                    let up = g == Gesture::Like;
                    for i in 0..16 {
                        let delay = rnd(b.seed, i, 0) * 0.5;
                        let a = (t - delay).max(0.0);
                        if a <= 0.0 {
                            continue;
                        }
                        let speed = 110.0 + rnd(b.seed, i, 1) * 150.0;
                        let drift = (rnd(b.seed, i, 2) - 0.5) * 160.0;
                        let x = origin[0] + drift * a + (a * 4.0 + i as f32).sin() * 12.0;
                        let y = origin[1] + if up { -speed * a } else { speed * a * 0.8 };
                        let s = 18.0 + rnd(b.seed, i, 3) * 20.0;
                        let life = (1.0 - a / (LIFE - 0.3)).clamp(0.0, 1.0);
                        let (icon, c) = if i % 3 == 0 { ("heart", [1.0, 0.4, 0.5]) } else { (icon, tint) };
                        ui.glyph(x, y, s, icon, c, life * fade);
                    }
                }
            }
            host.redraw = true;
        }
    }
}
