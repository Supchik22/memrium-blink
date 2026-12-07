//! Temporal noise reduction for the camera picture: each pixel is blended with what it was in the frames before, the
//! more so the less it changed. Sensor noise (small, random from frame to frame) averages out over several frames;
//! real movement (a big change) passes at once, so there is no ghosting. Works on the bytes of the frame as they are
//! (YUYV, NV12 or BGRA: luma and chroma are both bytes that fluctuate), so no conversion costs anything.

use chebrium::live::Frame;
use std::sync::Arc;

pub struct Denoise {
    pub on: bool,
    /// 0 (light: about two frames averaged) .. 1 (strong: about eight)
    pub amount: f32,
    /// show the frame as it is for now (the panel's "hold to compare")
    pub bypass: bool,
    prev: Vec<u8>,
    key: (u32, u32, u8),
}

/// The weight of the new frame for a byte that changed by `d`: a fifth for noise-sized changes, all of it for real ones.
#[inline]
fn weight(d: u8, noise: u32) -> u32 {
    // 256 = take the new byte as it is. below 5 steps: the noise floor; above 26: movement; smooth in between
    const LO: u32 = 5;
    const HI: u32 = 26;
    let d = d as u32;
    if d <= LO {
        noise
    } else if d >= HI {
        256
    } else {
        noise + (256 - noise) * (d - LO) / (HI - LO)
    }
}

impl Denoise {
    pub fn new(on: bool) -> Denoise {
        Denoise { on, amount: 0.75, bypass: false, prev: Vec::new(), key: (0, 0, 0) }
    }

    /// The frame to show: smoothed against the previous one (which becomes the smoothed result), or `f` as it is.
    pub fn apply(&mut self, f: &Arc<Frame>) -> Arc<Frame> {
        let key = (f.w, f.h, f.format as u8);
        if !self.on || self.bypass {
            self.prev.clear();
            return f.clone();
        }
        if key != self.key || self.prev.len() != f.data.len() {
            self.key = key;
            self.prev = f.data.clone();
            return f.clone();
        }
        // the weight of the new frame for noise: 0.55 (light) .. 0.12 (strong)
        let noise = (256.0 * (0.55 - 0.43 * self.amount.clamp(0.0, 1.0))) as u32;
        let mut data = Vec::with_capacity(f.data.len());
        data.extend(f.data.iter().zip(self.prev.iter()).map(|(&c, &p)| {
            let w = weight(c.abs_diff(p), noise);
            ((p as u32 * (256 - w) + c as u32 * w + 128) >> 8) as u8
        }));
        self.prev.clear();
        self.prev.extend_from_slice(&data);
        Arc::new(Frame { id: f.id, w: f.w, h: f.h, format: f.format, color: f.color, data })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chebrium::live::{Color, PixelFormat};

    fn frame(id: u64, v: u8) -> Arc<Frame> {
        Arc::new(Frame { id, w: 2, h: 2, format: PixelFormat::Bgra, color: Color::default(), data: vec![v; 16] })
    }

    #[test]
    fn noise_is_averaged_and_movement_passes() {
        let mut d = Denoise::new(true);
        d.apply(&frame(1, 100));
        // a small flicker is pulled back towards what the pixel was
        let a = d.apply(&frame(2, 104));
        assert!(a.data[0] > 100 && a.data[0] < 104);
        // a real change shows at once
        let b = d.apply(&frame(3, 200));
        assert_eq!(b.data[0], 200);
    }

    #[test]
    fn off_changes_nothing() {
        let mut d = Denoise::new(false);
        let f = frame(1, 90);
        assert!(Arc::ptr_eq(&d.apply(&f), &f));
    }
}
