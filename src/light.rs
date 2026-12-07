//! Studio light: a soft light on the face of the person in front of the camera, the room behind a little darker. The
//! face is found in the person mask the segmentation already makes (`segment.rs`): the top of the silhouette down to
//! where it widens into the shoulders. No network of its own, so it costs next to nothing; the card does the lighting
//! (`chebrium::live::Light`).

use chebrium::live::{Light, Mask};

/// The face in the mask, if a person is there: [centre x, centre y, half width, half height] in parts of the frame.
/// `aspect` is the frame's width over its height (the mask is square, whatever the frame is).
pub fn find_face(m: &Mask, aspect: f32) -> Option<[f32; 4]> {
    let (w, h) = (m.w as usize, m.h as usize);
    if w < 8 || h < 8 || m.data.len() < w * h {
        return None;
    }
    // per row: how many person pixels, and where they lie
    let rows: Vec<(usize, f32)> = (0..h)
        .map(|y| {
            let row = &m.data[y * w..(y + 1) * w];
            let (mut n, mut sx) = (0usize, 0usize);
            for (x, &v) in row.iter().enumerate() {
                if v >= 128 {
                    n += 1;
                    sx += x;
                }
            }
            (n, if n > 0 { sx as f32 / n as f32 } else { 0.0 })
        })
        .collect();
    let total: usize = rows.iter().map(|r| r.0).sum();
    // nobody, or a speck
    if total < w * h / 60 {
        return None;
    }
    let min_row = (w / 40).max(2);
    let top = rows.iter().position(|r| r.0 >= min_row)?;
    // a row of the mask is this many of its columns tall, in the frame's own pixels
    let row_in_cols = 1.0 / aspect.max(0.1);
    let (mut widest, mut end) = (0usize, h);
    let (mut sum_x, mut n_rows) = (0.0f32, 0.0f32);
    for (y, &(n, cx)) in rows.iter().enumerate().skip(top) {
        let tall = (y - top) as f32 * row_in_cols;
        // the shoulders: the silhouette suddenly much wider than the head was, once there is a head's worth of it;
        // or, with the shoulders out of the picture, a head that would be taller than it can be
        if widest > 0 && ((n as f32 > 1.6 * widest as f32 && tall > 0.8 * widest as f32) || tall > 1.5 * widest as f32 && tall > 0.25 * w as f32) {
            end = y;
            break;
        }
        widest = widest.max(n);
        if n >= min_row {
            sum_x += cx;
            n_rows += 1.0;
        }
    }
    if widest < min_row || n_rows < 2.0 {
        return None;
    }
    let cx = (sum_x / n_rows + 0.5) / w as f32;
    let cy = ((top + end) as f32 * 0.5 + 0.5) / h as f32;
    let rx = widest as f32 / w as f32 * 0.5;
    let ry = (end - top) as f32 / h as f32 * 0.5;
    Some([cx, cy, rx.max(0.02), ry.max(0.02)])
}

/// The light that follows the face: where it is, eased from mask to mask so it does not jump, and faded in and out as
/// a face comes and goes.
pub struct StudioLight {
    pub on: bool,
    /// 0 .. 1: how strong the light and how dark the room
    pub amount: f32,
    face: Option<[f32; 4]>,
    /// 0 .. 1, eases to 1 while a face is seen
    level: f32,
    seen: u64,
}

impl StudioLight {
    pub fn new(on: bool, amount: f32) -> StudioLight {
        StudioLight { on, amount, face: None, level: 0.0, seen: 0 }
    }

    /// Look at a new mask (each one once). Returns true while the light is still changing (more frames are wanted).
    pub fn watch(&mut self, mask: Option<&Mask>, aspect: f32) -> bool {
        let Some(m) = mask.filter(|m| m.id != self.seen) else { return self.level > 0.0 && self.level < 1.0 };
        self.seen = m.id;
        match find_face(m, aspect) {
            Some(f) => {
                self.face = Some(match self.face.filter(|_| self.level > 0.05) {
                    Some(old) => std::array::from_fn(|i| old[i] + (f[i] - old[i]) * 0.35),
                    None => f,
                });
                self.level = (self.level + 0.25).min(1.0);
            }
            None => self.level = (self.level - 0.15).max(0.0),
        }
        self.level > 0.0 && self.level < 1.0
    }

    /// The light for the card now (none while off or nobody is there).
    pub fn light(&self) -> Option<Light> {
        let face = self.face.filter(|_| self.on && self.level > 0.0)?;
        let k = self.level * self.amount.clamp(0.0, 1.0);
        Some(Light { face, strength: 0.25 + 0.75 * k, dim: 0.9 * k })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A square mask with a head (a disc) on shoulders (a wide block below it).
    fn person(side: usize, head: (f32, f32, f32), shoulders_from: f32) -> Mask {
        let mut data = vec![0u8; side * side];
        for y in 0..side {
            for x in 0..side {
                let (fx, fy) = (x as f32 / side as f32, y as f32 / side as f32);
                let in_head = ((fx - head.0) / head.2).powi(2) + ((fy - head.1) / head.2).powi(2) <= 1.0;
                let in_body = fy >= shoulders_from && (fx - head.0).abs() < 0.35;
                if in_head || in_body {
                    data[y * side + x] = 255;
                }
            }
        }
        Mask { id: 1, w: side as u32, h: side as u32, data }
    }

    #[test]
    fn the_head_on_the_shoulders_is_found() {
        // aspect 1 so a disc is a disc: head at (0.45, 0.35), radius 0.12; shoulders from 0.5
        let m = person(192, (0.45, 0.35, 0.12), 0.5);
        let f = find_face(&m, 1.0).unwrap();
        assert!((f[0] - 0.45).abs() < 0.02, "{f:?}");
        assert!((f[1] - 0.35).abs() < 0.06, "{f:?}");
        assert!((f[2] - 0.12).abs() < 0.03, "{f:?}");
        assert!(f[3] > 0.08 && f[3] < 0.2, "{f:?}");
    }

    #[test]
    fn nobody_gives_no_face() {
        let m = Mask { id: 1, w: 192, h: 192, data: vec![0; 192 * 192] };
        assert!(find_face(&m, 16.0 / 9.0).is_none());
    }

    #[test]
    fn the_light_fades_in_and_follows() {
        let mut s = StudioLight::new(true, 1.0);
        assert!(s.light().is_none());
        let mut m = person(192, (0.45, 0.35, 0.12), 0.5);
        for id in 1..=6 {
            m.id = id;
            s.watch(Some(&m), 1.0);
        }
        let l = s.light().unwrap();
        assert!(l.strength > 0.9 && l.dim > 0.8);
        s.on = false;
        assert!(s.light().is_none());
    }
}
