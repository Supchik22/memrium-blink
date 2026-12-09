//! Checks the merge on a made-up scene: frames moved by a shaking hand, with noise, and a square that moves between
//! frames. Prints how much noise is left, whether the square left a ghost, and how long it took.
//!   cargo run --release --bin blink_bench [width height frames]

use blink_core::merge::{Burst, Develop, Frame};
use std::time::Instant;

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> f32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) as f32 / (1u64 << 53) as f32
    }
    fn gauss(&mut self) -> f32 {
        let (a, b) = (self.next().max(1e-9), self.next());
        (-2.0 * a.ln()).sqrt() * (6.2831853 * b).cos()
    }
}

fn hash(x: i32, y: i32, k: u32) -> f32 {
    let mut v = (x as u32).wrapping_mul(0x8DA6B343) ^ (y as u32).wrapping_mul(0xD8163841) ^ k.wrapping_mul(0xCB1AB31F);
    v ^= v >> 13;
    v = v.wrapping_mul(0x5BD1E995);
    v ^= v >> 15;
    (v & 0xFFFF) as f32 / 65535.0
}

/// Smooth noise at one scale: random values on a grid `s` pixels apart, blended between.
fn layer(x: i32, y: i32, s: i32, k: u32) -> f32 {
    let (gx, gy) = (x.div_euclid(s), y.div_euclid(s));
    let (fx, fy) = (x.rem_euclid(s) as f32 / s as f32, y.rem_euclid(s) as f32 / s as f32);
    let (fx, fy) = (fx * fx * (3.0 - 2.0 * fx), fy * fy * (3.0 - 2.0 * fy));
    let a = hash(gx, gy, k) + (hash(gx + 1, gy, k) - hash(gx, gy, k)) * fx;
    let b = hash(gx, gy + 1, k) + (hash(gx + 1, gy + 1, k) - hash(gx, gy + 1, k)) * fx;
    a + (b - a) * fy
}

/// The scene: texture at every scale, like the world, and sharp-edged marks like letters, nothing repeating.
fn scene(x: i32, y: i32) -> f32 {
    let mut v = 30.0 + 120.0 * layer(x, y, 300, 1) + 50.0 * layer(x, y, 60, 2) + 25.0 * layer(x, y, 12, 3) + 12.0 * layer(x, y, 3, 4);
    if hash(x.div_euclid(19), y.div_euclid(27), 9) > 0.8 && x.rem_euclid(19) < 13 && y.rem_euclid(27) < 18 {
        v -= 60.0;
    }
    v.clamp(0.0, 255.0)
}

fn main() {
    let a: Vec<usize> = std::env::args().skip(1).filter_map(|s| s.parse().ok()).collect();
    let (w, h, n) = (*a.first().unwrap_or(&2048), *a.get(1).unwrap_or(&1536), *a.get(2).unwrap_or(&8));
    let sigma = 8.0;
    let mut rng = Rng(0x9E3779B97F4A7C15);
    let mut shifts = vec![(0i32, 0i32)];
    for _ in 1..n {
        shifts.push(((rng.next() * 30.0 - 15.0) as i32, (rng.next() * 30.0 - 15.0) as i32));
    }
    // the square that moves: 200 px, 40 px further each frame
    let square = |x: i32, y: i32, i: usize| -> bool {
        let sx = w as i32 / 3 + 40 * i as i32;
        x >= sx && x < sx + 200 && y >= h as i32 / 3 && y < h as i32 / 3 + 200
    };
    let mut b = Burst::new(w, h);
    let t0 = Instant::now();
    let mut first_noisy = vec![];
    for (i, &(dx, dy)) in shifts.iter().enumerate() {
        let mut y = vec![0u8; w * h];
        for r in 0..h {
            for c in 0..w {
                // the camera moved by (dx, dy): what it sees at (c, r) is the scene at (c + dx, r + dy)
                let (sx, sy) = (c as i32 + dx, r as i32 + dy);
                let mut v = if square(sx, sy, i) { 20.0 } else { scene(sx, sy) };
                v += sigma * rng.gauss();
                y[r * w + c] = v.round().clamp(0.0, 255.0) as u8;
            }
        }
        if i == 0 {
            first_noisy = y.clone();
        }
        let uv = vec![128u8; w * h / 2];
        b.add(Frame::from_packed(y, uv));
    }
    let made = t0.elapsed();
    let t1 = Instant::now();
    b.finish(&Develop { gain: 1.0, sharpen: 0.0, corners: 0.0, mirror: 0 });
    let took = t1.elapsed();
    let out = b.luma();
    // the error against the clean first frame, apart from the square's path, and inside where the square was in frame 0
    let (mut e_out, mut e_in, mut cnt) = (0f64, 0f64, 0f64);
    let (mut g_out, mut g_cnt) = (0f64, 0f64);
    for r in 20..h - 20 {
        for c in 20..w - 20 {
            let (x, y) = (c as i32, r as i32);
            let clean = if square(x, y, 0) { 20.0 } else { scene(x, y) };
            let on_path = y >= h as i32 / 3 && y < h as i32 / 3 + 200 && x >= w as i32 / 3 && x < w as i32 / 3 + 200 + 40 * n as i32;
            let d = out[r * w + c] as f64 - clean as f64;
            let d0 = first_noisy[r * w + c] as f64 - clean as f64;
            if on_path {
                g_out += d * d;
                g_cnt += 1.0;
            } else {
                e_out += d * d;
                e_in += d0 * d0;
                cnt += 1.0;
            }
        }
    }
    println!("{w}x{h}, {n} frames, moves {:?}", &shifts[1..]);
    println!("{}", b.report);
    println!("noise: one frame {:.2}, merged {:.2} (ideal {:.2})", (e_in / cnt).sqrt(), (e_out / cnt).sqrt(), sigma / (n as f32).sqrt());
    println!("where the square moved: error {:.2} (one frame's noise or less is no ghost)", (g_out / g_cnt).sqrt());
    println!("making frames {:.0} ms, merging after the last frame {:.0} ms", made.as_secs_f32() * 1000.0, took.as_secs_f32() * 1000.0);
}
