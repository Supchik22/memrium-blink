//! Hand gestures from the camera: MediaPipe's palm detector finds a hand, its landmark model gives 21 points, and a few
//! rules on those points decide between a thumbs-up, thumbs-down and a peace sign. Both models are ONNX files run by
//! `tract` (pure Rust) on a worker thread at a few frames per second, so the preview never waits for them.
//!
//! The models come from the OpenCV Zoo (`palm_detection_mediapipe_2023feb`, `handpose_estimation_mediapipe_2023feb`,
//! Apache-2.0) and are embedded in the binary.

use chebrium::app::Waker;
use chebrium::live::{Frame, PixelFormat};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tract_onnx::prelude::*;

const PALM_MODEL: &[u8] = include_bytes!("../assets/blink/palm_detection_mediapipe_2023feb.onnx");
const HAND_MODEL: &[u8] = include_bytes!("../assets/blink/handpose_estimation_mediapipe_2023feb.onnx");
const PALM_IN: usize = 192;
const HAND_IN: usize = 224;
/// width of the picture the models see; a hand is large in a webcam frame, so this is plenty
const SMALL_W: u32 = 320;

type Plan = TypedSimplePlan<TypedModel>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Gesture {
    Like,
    Dislike,
    Peace,
}

/// A small RGB picture (what the models are fed from).
pub struct Rgb {
    pub w: usize,
    pub h: usize,
    pub px: Vec<u8>,
}

/// One analysed frame: where the hand is (0..1 of the frame) and what it shows.
#[derive(Debug)]
pub struct Seen {
    pub gesture: Option<Gesture>,
    pub center: [f32; 2],
}

/// A square window onto the picture: centre, side and the angle that makes the hand upright.
#[derive(Clone, Copy, Debug)]
struct Roi {
    cx: f32,
    cy: f32,
    side: f32,
    angle: f32,
}

impl Roi {
    /// Where a point of the cropped square (`0..1` each way) lies in the picture.
    fn to_image(&self, u: f32, v: f32) -> [f32; 2] {
        let (lx, ly) = ((u - 0.5) * self.side, (v - 0.5) * self.side);
        let (s, c) = self.angle.sin_cos();
        [self.cx + lx * c - ly * s, self.cy + lx * s + ly * c]
    }
}

/// What the detector looked at and found in the last analysed picture, in 0..1 of that picture (for the debug view).
#[derive(Clone, Default)]
pub struct Overlay {
    pub palm: Vec<[f32; 2]>,
    pub palm_box: Option<[[f32; 2]; 4]>,
    pub roi: Option<[[f32; 2]; 4]>,
    pub hand: Option<[[f32; 2]; 21]>,
    pub conf: f32,
    pub gesture: Option<Gesture>,
}

const BONES: [&[usize]; 6] = [&[0, 1, 2, 3, 4], &[0, 5, 6, 7, 8], &[9, 10, 11, 12], &[13, 14, 15, 16], &[0, 17, 18, 19, 20], &[5, 9, 13, 17]];

impl Overlay {
    /// Every line to draw, as (from, to, colour).
    pub fn lines(&self) -> Vec<([f32; 2], [f32; 2], [f32; 3])> {
        let mut out = Vec::new();
        let mut ring = |q: &[[f32; 2]; 4], c: [f32; 3]| {
            for i in 0..4 {
                out.push((q[i], q[(i + 1) % 4], c));
            }
        };
        if let Some(q) = &self.palm_box {
            ring(q, [1.0, 0.85, 0.2]);
        }
        if let Some(q) = &self.roi {
            ring(q, [0.3, 0.9, 1.0]);
        }
        if let Some(h) = &self.hand {
            let c = if self.conf > 0.6 { [0.3, 1.0, 0.4] } else { [1.0, 0.4, 0.35] };
            for bone in BONES {
                for w in bone.windows(2) {
                    out.push((h[w[0]], h[w[1]], c));
                }
            }
        }
        out
    }

    /// Every point to mark.
    pub fn points(&self) -> Vec<([f32; 2], [f32; 3])> {
        let mut out: Vec<_> = self.palm.iter().map(|p| (*p, [1.0, 0.85, 0.2])).collect();
        if let Some(h) = &self.hand {
            out.extend(h.iter().map(|p| (*p, [1.0, 1.0, 1.0])));
        }
        out
    }
}

impl Roi {
    fn corners(&self, w: f32, h: f32) -> [[f32; 2]; 4] {
        [(0.0, 0.0), (1.0, 0.0), (1.0, 1.0), (0.0, 1.0)].map(|(u, v)| {
            let p = self.to_image(u, v);
            [p[0] / w, p[1] / h]
        })
    }
}

pub struct Detector {
    pub overlay: Overlay,
    palm: Plan,
    hand: Plan,
    anchors: Vec<[f32; 2]>,
    track: Option<Roi>,
}

/// tf2onnx wrote `Resize` with an empty `scales` input next to real `sizes`; tract reads the empty scales first and
/// then does not scale at all (and writes past the output). Dropping the empty input makes it use `sizes`.
fn load(bytes: &[u8]) -> Result<Plan, String> {
    let e = |e: TractError| e.to_string();
    let mut src = bytes;
    let mut proto = tract_onnx::onnx().proto_model_for_read(&mut src).map_err(e)?;
    if let Some(g) = proto.graph.as_mut() {
        for n in g.node.iter_mut().filter(|n| n.op_type == "Resize" && n.input.len() >= 4) {
            n.input[2] = String::new();
        }
    }
    let model = tract_onnx::onnx().model_for_proto_model(&proto).map_err(e)?.into_optimized().map_err(e)?;
    model.into_runnable().map_err(e)
}

/// The palm detector's anchor centres (SSD, 192 px input, strides 8/16/16/16, offset 0.5), as fractions of the input.
fn anchors() -> Vec<[f32; 2]> {
    let mut out = Vec::with_capacity(2016);
    // consecutive layers with the same stride share one grid, with 2 anchors per cell each
    for (stride, per_cell) in [(8usize, 2usize), (16, 6)] {
        let n = PALM_IN / stride;
        for y in 0..n {
            for x in 0..n {
                for _ in 0..per_cell {
                    out.push([(x as f32 + 0.5) / n as f32, (y as f32 + 0.5) / n as f32]);
                }
            }
        }
    }
    out
}

fn sample(img: &Rgb, x: f32, y: f32, c: usize) -> f32 {
    let (x0, y0) = (x.floor(), y.floor());
    let (fx, fy) = (x - x0, y - y0);
    let at = |xi: f32, yi: f32| -> f32 {
        if xi < 0.0 || yi < 0.0 || xi >= img.w as f32 || yi >= img.h as f32 {
            0.0
        } else {
            img.px[(yi as usize * img.w + xi as usize) * 3 + c] as f32
        }
    };
    let top = at(x0, y0) * (1.0 - fx) + at(x0 + 1.0, y0) * fx;
    let bot = at(x0, y0 + 1.0) * (1.0 - fx) + at(x0 + 1.0, y0 + 1.0) * fx;
    top * (1.0 - fy) + bot * fy
}

/// The `roi` of `img` resampled to `n` x `n`, as the models want it (NHWC, 0..1; `signed` gives -1..1).
fn crop(img: &Rgb, roi: &Roi, n: usize, signed: bool) -> Tensor {
    let mut data = Vec::with_capacity(n * n * 3);
    for j in 0..n {
        for i in 0..n {
            let p = roi.to_image((i as f32 + 0.5) / n as f32, (j as f32 + 0.5) / n as f32);
            for c in 0..3 {
                let v = sample(img, p[0] - 0.5, p[1] - 0.5, c) / 255.0;
                data.push(if signed { v * 2.0 - 1.0 } else { v });
            }
        }
    }
    tract_ndarray::Array4::from_shape_vec((1, n, n, 3), data).expect("shape").into()
}

struct Palm {
    cx: f32,
    cy: f32,
    size: f32,
    /// wrist and middle-finger base, in picture pixels
    wrist: [f32; 2],
    middle: [f32; 2],
    kps: Vec<[f32; 2]>,
}

fn dist(a: [f32; 2], b: [f32; 2]) -> f32 {
    ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2)).sqrt()
}

impl Detector {
    pub fn new() -> Result<Detector, String> {
        Ok(Detector { palm: load(PALM_MODEL)?, hand: load(HAND_MODEL)?, anchors: anchors(), track: None, overlay: Overlay::default() })
    }

    fn find_palm(&self, img: &Rgb) -> Option<Palm> {
        let side = img.w.max(img.h) as f32;
        let square = Roi { cx: img.w as f32 / 2.0, cy: img.h as f32 / 2.0, side, angle: 0.0 };
        let out = self.palm.run(tvec!(crop(img, &square, PALM_IN, false).into())).ok()?;
        let boxes = out[0].to_array_view::<f32>().ok()?;
        let scores = out[1].to_array_view::<f32>().ok()?;
        let (mut best, mut best_i) = (0.0f32, None);
        for i in 0..self.anchors.len() {
            let s = 1.0 / (1.0 + (-scores[[0, i, 0]].clamp(-100.0, 100.0)).exp());
            if s > best {
                (best, best_i) = (s, Some(i));
            }
        }
        if std::env::var_os("BLINK_DEBUG").is_some() {
            eprintln!("blink: palm score {best:.3}");
        }
        if best < 0.6 {
            return None;
        }
        let i = best_i?;
        let (a, k) = (self.anchors[i], PALM_IN as f32);
        let b = |j: usize| boxes[[0, i, j]];
        let to_px = |nx: f32, ny: f32| [square.cx - side / 2.0 + nx * side, square.cy - side / 2.0 + ny * side];
        let c = to_px(a[0] + b(0) / k, a[1] + b(1) / k);
        let size = (b(2) / k).max(b(3) / k) * side;
        let kps: Vec<[f32; 2]> = (0..7).map(|j| to_px(a[0] + b(4 + 2 * j) / k, a[1] + b(5 + 2 * j) / k)).collect();
        Some(Palm { cx: c[0], cy: c[1], size, wrist: kps[0], middle: kps[2], kps })
    }

    /// 21 landmarks in picture pixels and the model's confidence for the hand in `roi`.
    fn landmarks(&self, img: &Rgb, roi: &Roi) -> Option<([[f32; 2]; 21], f32)> {
        let out = self.hand.run(tvec!(crop(img, roi, HAND_IN, false).into())).ok()?;
        let lm = out[0].to_array_view::<f32>().ok()?;
        let conf = *out[1].to_array_view::<f32>().ok()?.iter().next()?;
        if std::env::var_os("BLINK_DEBUG").is_some() {
            eprintln!("blink: hand conf {conf:.3}, first landmark raw {:?}", [lm[[0, 0]], lm[[0, 1]], lm[[0, 2]]]);
        }
        let mut pts = [[0.0f32; 2]; 21];
        let n = HAND_IN as f32;
        for (i, p) in pts.iter_mut().enumerate() {
            *p = roi.to_image(lm[[0, i * 3]] / n, lm[[0, i * 3 + 1]] / n);
        }
        Some((pts, conf))
    }

    /// Look for a hand in `img`. A hand found once is followed from its own landmarks, which skips the palm detector.
    pub fn analyse(&mut self, img: &Rgb) -> Option<Seen> {
        let (fw, fh) = (img.w as f32, img.h as f32);
        let norm = |p: &[f32; 2]| [p[0] / fw, p[1] / fh];
        self.overlay = Overlay::default();
        let mut found = None;
        if let Some(roi) = self.track {
            let r = self.landmarks(img, &roi);
            self.overlay.roi = Some(roi.corners(fw, fh));
            if let Some((pts, c)) = &r {
                self.overlay.hand = Some(pts.map(|p| norm(&p)));
                self.overlay.conf = *c;
            }
            found = r.filter(|(_, c)| *c > 0.6);
        }
        if found.is_none() {
            self.track = None;
            let Some(palm) = self.find_palm(img) else { return None };
            self.overlay.palm = palm.kps.iter().map(norm).collect();
            self.overlay.palm_box = Some([(-0.5, -0.5), (0.5, -0.5), (0.5, 0.5), (-0.5, 0.5)].map(|(x, y)| norm(&[palm.cx + x * palm.size, palm.cy + y * palm.size])));
            let a = [palm.middle[0] - palm.wrist[0], palm.middle[1] - palm.wrist[1]];
            let angle = a[0].atan2(-a[1]);
            // MediaPipe's palm -> hand rectangle: shifted a half palm towards the fingers and 2.6 times as big
            let (s, c) = angle.sin_cos();
            let roi = Roi { cx: palm.cx + s * 0.5 * palm.size, cy: palm.cy - c * 0.5 * palm.size, side: 2.6 * palm.size, angle };
            let r = self.landmarks(img, &roi);
            self.overlay.roi = Some(roi.corners(fw, fh));
            if let Some((pts, c)) = &r {
                self.overlay.hand = Some(pts.map(|p| norm(&p)));
                self.overlay.conf = *c;
            }
            found = r.filter(|(_, c)| *c > 0.6);
        }
        let (pts, _) = found?;
        // the next window comes from these landmarks
        let a = [pts[9][0] - pts[0][0], pts[9][1] - pts[0][1]];
        let angle = a[0].atan2(-a[1]);
        let (min, max) = pts.iter().fold(([f32::MAX; 2], [f32::MIN; 2]), |(lo, hi), p| ([lo[0].min(p[0]), lo[1].min(p[1])], [hi[0].max(p[0]), hi[1].max(p[1])]));
        let size = (max[0] - min[0]).max(max[1] - min[1]);
        let (s, c) = angle.sin_cos();
        let (cx, cy) = ((min[0] + max[0]) / 2.0, (min[1] + max[1]) / 2.0);
        self.track = Some(Roi { cx: cx + s * 0.1 * size, cy: cy - c * 0.1 * size, side: 1.25 * size * 1.7, angle });
        let gesture = classify(&pts);
        self.overlay.gesture = gesture;
        Some(Seen { gesture, center: [cx / img.w as f32, cy / img.h as f32] })
    }
}

/// Rules on the landmarks (MediaPipe numbering: 0 wrist, 1-4 thumb, 5-8 index, 9-12 middle, 13-16 ring, 17-20 pinky).
/// Distances are taken from the wrist so a tilted hand reads the same as an upright one.
fn classify(p: &[[f32; 2]; 21]) -> Option<Gesture> {
    let w = p[0];
    let palm = dist(w, p[9]).max(1.0);
    let ratio = |tip: usize, base: usize| dist(p[tip], w) / dist(p[base], w).max(1.0);
    let curled = |tip: usize, base: usize| ratio(tip, base) < 1.3;
    let straight = |tip: usize, base: usize| ratio(tip, base) > 1.6;
    let fists = curled(8, 5) && curled(12, 9) && curled(16, 13) && curled(20, 17);
    let thumb_out = dist(p[4], p[5]) > 0.8 * palm && dist(p[4], w) > dist(p[3], w);
    let t = [p[4][0] - p[2][0], p[4][1] - p[2][1]];
    let len = (t[0] * t[0] + t[1] * t[1]).sqrt().max(1.0);
    if fists && thumb_out {
        if -t[1] / len > 0.6 {
            return Some(Gesture::Like);
        }
        if t[1] / len > 0.6 {
            return Some(Gesture::Dislike);
        }
    }
    if straight(8, 5) && straight(12, 9) && curled(16, 13) && curled(20, 17) && dist(p[8], p[12]) > 0.35 * palm {
        return Some(Gesture::Peace);
    }
    None
}

/// A frame as a small RGB picture, sampled (not averaged): the models do not mind, and it costs a few thousand pixels.
pub fn small(frame: &Frame) -> Rgb {
    let step = (frame.w / SMALL_W).max(1) as usize;
    let (w, h) = (frame.w as usize / step, frame.h as usize / step);
    let mut px = Vec::with_capacity(w * h * 3);
    let clamp = |v: f32| v.clamp(0.0, 255.0) as u8;
    let fw = frame.w as usize;
    for j in 0..h {
        for i in 0..w {
            let (x, y) = (i * step, j * step);
            let yuv = |yy: u8, u: u8, v: u8| {
                let (y, u, v) = ((yy as f32 - 16.0) * 1.164, u as f32 - 128.0, v as f32 - 128.0);
                [clamp(y + 1.596 * v), clamp(y - 0.392 * u - 0.813 * v), clamp(y + 2.017 * u)]
            };
            let rgb = match frame.format {
                PixelFormat::Bgra => {
                    let o = (y * fw + x) * 4;
                    [frame.data[o + 2], frame.data[o + 1], frame.data[o]]
                }
                PixelFormat::Yuyv => {
                    let o = (y * fw + (x & !1)) * 2;
                    yuv(frame.data[(y * fw + x) * 2], frame.data[o + 1], frame.data[o + 3])
                }
                PixelFormat::Nv12 => {
                    let o = fw * frame.h as usize + (y / 2) * fw + (x & !1);
                    yuv(frame.data[y * fw + x], frame.data[o], frame.data[o + 1])
                }
            };
            px.extend_from_slice(&rgb);
        }
    }
    Rgb { w, h, px }
}

/// Draw a line into a picture (debug dump only).
fn stroke(img: &mut Rgb, a: [f32; 2], b: [f32; 2], c: [f32; 3]) {
    let (a, b) = ([a[0] * img.w as f32, a[1] * img.h as f32], [b[0] * img.w as f32, b[1] * img.h as f32]);
    let n = dist(a, b).ceil().max(1.0) as usize;
    for i in 0..=n {
        let t = i as f32 / n as f32;
        let (x, y) = ((a[0] + (b[0] - a[0]) * t) as i64, (a[1] + (b[1] - a[1]) * t) as i64);
        if x >= 0 && y >= 0 && (x as usize) < img.w && (y as usize) < img.h {
            let o = (y as usize * img.w + x as usize) * 3;
            img.px[o..o + 3].copy_from_slice(&c.map(|v| (v * 255.0) as u8));
        }
    }
}

/// The worker: takes the newest frame from `slot`, looks for a gesture and sends a reaction once it has been steady.
pub struct Worker {
    pub slot: Arc<Mutex<Option<Arc<Frame>>>>,
    /// the detector's last view, for the debug overlay
    pub overlay: Arc<Mutex<Overlay>>,
    pub on: Arc<AtomicBool>,
}

const STEADY: u32 = 3;
const COOLDOWN: Duration = Duration::from_millis(2500);

impl Worker {
    pub fn spawn(on: bool, waker: Waker, tx: Sender<(Gesture, [f32; 2])>) -> Worker {
        let worker = Worker { slot: Arc::new(Mutex::new(None)), overlay: Arc::new(Mutex::new(Overlay::default())), on: Arc::new(AtomicBool::new(on)) };
        let (slot, on, shared_overlay) = (worker.slot.clone(), worker.on.clone(), worker.overlay.clone());
        std::thread::spawn(move || {
            let mut det = match Detector::new() {
                Ok(d) => d,
                Err(e) => {
                    eprintln!("blink: gestures are off ({e})");
                    return;
                }
            };
            let debug = std::env::var_os("BLINK_DEBUG").is_some();
            let (mut last_id, mut run, mut prev, mut fired) = (0u64, 0u32, None::<Gesture>, Instant::now() - COOLDOWN);
            let mut idle = 0u32;
            loop {
                // a hand in view is followed quickly; with none in view the (dearer) palm search runs less often
                let pause = if !on.load(Ordering::Relaxed) { 500 } else if idle > 6 { 330 } else { 130 };
                std::thread::sleep(Duration::from_millis(pause));
                if !on.load(Ordering::Relaxed) {
                    continue;
                }
                let Some(frame) = slot.lock().unwrap().clone().filter(|f| f.id != last_id) else { continue };
                last_id = frame.id;
                let t = Instant::now();
                let mut img = small(&frame);
                let seen = det.analyse(&img);
                *shared_overlay.lock().unwrap() = det.overlay.clone();
                if let Some(path) = std::env::var_os("BLINK_DUMP") {
                    // the picture the models saw, with what they found drawn on it
                    for (a, b, c) in det.overlay.lines() {
                        stroke(&mut img, a, b, c);
                    }
                    let _ = image::save_buffer(path, &img.px, img.w as u32, img.h as u32, image::ExtendedColorType::Rgb8);
                }
                if debug {
                    eprintln!("blink: gesture {:?} in {:?}", seen.as_ref().map(|s| (s.gesture, s.center)), t.elapsed());
                }
                idle = if seen.is_some() { 0 } else { idle + 1 };
                let g = seen.as_ref().and_then(|s| s.gesture);
                run = if g.is_some() && g == prev { run + 1 } else { 1 };
                prev = g;
                if let (Some(g), Some(s)) = (g, seen) {
                    if run >= STEADY && fired.elapsed() > COOLDOWN {
                        fired = Instant::now();
                        let _ = tx.send((g, s.center));
                        waker.wake();
                    }
                }
            }
        });
        worker
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A hand drawn as landmarks: wrist at the bottom, fingers up, `thumb` the thumb tip's offset from its base.
    fn hand(curl: [bool; 4], thumb: [f32; 2]) -> [[f32; 2]; 21] {
        let mut p = [[0.0f32; 2]; 21];
        p[0] = [100.0, 200.0];
        for (f, base) in [5usize, 9, 13, 17].iter().enumerate() {
            let x = 80.0 + f as f32 * 14.0;
            p[*base] = [x, 130.0];
            let (pip, dip, tip) = if curl[f] { ([x, 120.0], [x, 135.0], [x, 150.0]) } else { ([x, 100.0], [x, 75.0], [x, 55.0]) };
            p[base + 1] = pip;
            p[base + 2] = dip;
            p[base + 3] = tip;
        }
        p[1] = [90.0, 185.0];
        p[2] = [80.0, 165.0];
        p[3] = [80.0 + thumb[0] * 0.5, 165.0 + thumb[1] * 0.5];
        p[4] = [80.0 + thumb[0], 165.0 + thumb[1]];
        p
    }

    #[test]
    fn thumbs_and_peace() {
        assert_eq!(classify(&hand([true; 4], [-6.0, -110.0])), Some(Gesture::Like));
        assert_eq!(classify(&hand([true; 4], [-6.0, 110.0])), Some(Gesture::Dislike));
        assert_eq!(classify(&hand([true; 4], [-10.0, -8.0])), None, "a thumb tucked in is a fist");
        assert_eq!(classify(&hand([false; 4], [-6.0, -110.0])), None, "an open hand is not a like");
        // a V: the two raised fingertips spread apart
        let mut v = hand([false, false, true, true], [-8.0, 10.0]);
        (v[8], v[12]) = ([62.0, 60.0], [112.0, 60.0]);
        assert_eq!(classify(&v), Some(Gesture::Peace));
        let mut together = hand([false, false, true, true], [-8.0, 10.0]);
        together[12] = [82.0, 55.0];
        assert_eq!(classify(&together), None, "two fingers pressed together are not a peace sign");
    }

    #[test]
    fn anchors_match_the_model() {
        assert_eq!(anchors().len(), 2016);
    }

    #[test]
    fn models_run_and_find_nothing_in_a_blank_picture() {
        let mut d = Detector::new().expect("models");
        let img = Rgb { w: 320, h: 180, px: vec![90; 320 * 180 * 3] };
        assert!(d.analyse(&img).is_none());
    }
}
