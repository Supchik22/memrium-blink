//! Who is in front of the camera: a person-segmentation network (PP-HumanSeg from the OpenCV Zoo, Apache-2.0, embedded)
//! run by `tract` on a worker thread about ten times a second. It gives a soft mask (255 = a person) that the card uses
//! to keep the person sharp and blur what is behind. The mask is smoothed over time so its edge does not flicker.

use super::gesture::{small, Rgb};
use chebrium::app::Waker;
use chebrium::live::{Frame, Mask};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tract_onnx::prelude::*;
use tract_onnx::tract_hir::infer::Factoid;

const MODEL: &[u8] = include_bytes!("../assets/blink/human_segmentation_pphumanseg_2023mar.onnx");
const SIDE: usize = 192;

pub struct Segmenter {
    plan: TypedSimplePlan<TypedModel>,
}

impl Segmenter {
    pub fn new() -> Result<Segmenter, String> {
        let e = |e: TractError| e.to_string();
        let fact = || f32::fact([1, 3, SIDE, SIDE]);
        let mut src = MODEL;
        let mut proto = tract_onnx::onnx().proto_model_for_read(&mut src).map_err(e)?;
        // The converter wrote every Resize with an empty `scales` next to its `sizes`; tract's shape analysis follows
        // `sizes` but its evaluation takes the empty `scales` and does not resize at all. So the sizes are worked out
        // by the analysis once (for this input size) and written back as real scales.
        let mut first = tract_onnx::onnx().model_for_proto_model(&proto).map_err(e)?.with_input_fact(0, fact().into()).map_err(e)?;
        first.analyse(false).map_err(e)?;
        let mut scales = Vec::new();
        for n in proto.graph.as_ref().map(|g| g.node.iter()).into_iter().flatten().filter(|n| n.op_type == "Resize" && n.input.len() >= 4) {
            let node = first.node_by_name(&n.name).map_err(e)?;
            let inp = first.outlet_fact(node.inputs[0]).map_err(e)?.shape.concretize();
            let out = first.outlet_fact(OutletId::new(node.id, 0)).map_err(e)?.shape.concretize();
            let (Some(i), Some(o)) = (inp, out) else { return Err(format!("the size of {} is not known", n.name)) };
            let dim = |t: &TVec<TDim>, k: usize| t[k].to_i64().unwrap_or(1) as f32;
            scales.push((n.name.clone(), [1.0, 1.0, dim(&o, 2) / dim(&i, 2), dim(&o, 3) / dim(&i, 3)]));
        }
        if let Some(g) = proto.graph.as_mut() {
            for (name, sc) in scales {
                let tname = format!("{name}.scales");
                g.initializer.push(tract_onnx::pb::TensorProto { name: tname.clone(), dims: vec![4], data_type: 1, float_data: sc.to_vec(), ..Default::default() });
                if let Some(n) = g.node.iter_mut().find(|n| n.name == name) {
                    n.input[2] = tname;
                    n.input.truncate(3);
                }
            }
        }
        let model = tract_onnx::onnx().model_for_proto_model(&proto).map_err(e)?.with_input_fact(0, fact().into()).map_err(e)?.into_optimized().map_err(e)?;
        Ok(Segmenter { plan: model.into_runnable().map_err(e)? })
    }

    /// The person mask (SIDE x SIDE, 0..255) for a small RGB picture, which is squeezed to the network's square.
    pub fn mask(&self, img: &Rgb) -> Result<Vec<u8>, String> {
        let e = |e: TractError| e.to_string();
        let mut input = tract_ndarray::Array4::<f32>::zeros((1, 3, SIDE, SIDE));
        for y in 0..SIDE {
            // bilinear from the small picture
            let sy = ((y as f32 + 0.5) * img.h as f32 / SIDE as f32 - 0.5).clamp(0.0, img.h as f32 - 1.0);
            let (y0, fy) = (sy as usize, sy - sy.floor());
            let y1 = (y0 + 1).min(img.h - 1);
            for x in 0..SIDE {
                let sx = ((x as f32 + 0.5) * img.w as f32 / SIDE as f32 - 0.5).clamp(0.0, img.w as f32 - 1.0);
                let (x0, fx) = (sx as usize, sx - sx.floor());
                let x1 = (x0 + 1).min(img.w - 1);
                for c in 0..3 {
                    let at = |xx: usize, yy: usize| img.px[(yy * img.w + xx) * 3 + c] as f32;
                    let v = (at(x0, y0) * (1.0 - fx) + at(x1, y0) * fx) * (1.0 - fy) + (at(x0, y1) * (1.0 - fx) + at(x1, y1) * fx) * fy;
                    // (v / 255 - 0.5) / 0.5
                    input[[0, c, y, x]] = v / 127.5 - 1.0;
                }
            }
        }
        let out = self.plan.run(tvec!(Tensor::from(input).into())).map_err(e)?;
        let t = out[0].to_array_view::<f32>().map_err(e)?;
        let s = t.shape().to_vec();
        if s.len() != 4 || s[1] != 2 || s[2] * s[3] != SIDE * SIDE {
            return Err(format!("unexpected output shape {s:?}"));
        }
        let mut mask = Vec::with_capacity(SIDE * SIDE);
        for y in 0..SIDE {
            for x in 0..SIDE {
                // the person's share of the two scores (softmax); scores that are already probabilities pass the same way
                let (b, p) = (t[[0, 0, y, x]], t[[0, 1, y, x]]);
                let d = (p - b).clamp(-12.0, 12.0);
                mask.push((255.0 / (1.0 + (-d).exp())) as u8);
            }
        }
        Ok(mask)
    }
}

/// The worker: takes the newest frame from `slot`, makes a mask, smooths it with the last one and leaves it in `out`.
pub struct SegWorker {
    pub slot: Arc<Mutex<Option<Arc<Frame>>>>,
    pub out: Arc<Mutex<Option<Arc<Mask>>>>,
    pub on: Arc<AtomicBool>,
}

static NEXT: AtomicU64 = AtomicU64::new(1);

impl SegWorker {
    pub fn spawn(on: bool, waker: Waker) -> SegWorker {
        let w = SegWorker { slot: Arc::new(Mutex::new(None)), out: Arc::new(Mutex::new(None)), on: Arc::new(AtomicBool::new(on)) };
        let (slot, out, on) = (w.slot.clone(), w.out.clone(), w.on.clone());
        std::thread::spawn(move || {
            let seg = match Segmenter::new() {
                Ok(s) => s,
                Err(e) => {
                    eprintln!("blink: background blur is off ({e})");
                    return;
                }
            };
            let debug = std::env::var_os("BLINK_DEBUG").is_some();
            let (mut last_id, mut prev) = (0u64, Vec::<u8>::new());
            loop {
                std::thread::sleep(Duration::from_millis(if on.load(Ordering::Relaxed) { 60 } else { 400 }));
                if !on.load(Ordering::Relaxed) {
                    prev.clear();
                    continue;
                }
                let Some(frame) = slot.lock().unwrap().clone().filter(|f| f.id != last_id) else { continue };
                last_id = frame.id;
                let t = Instant::now();
                let img = small(&frame);
                match seg.mask(&img) {
                    Ok(mut m) => {
                        // half of the last mask stays: the edge does not shimmer from one look to the next
                        if prev.len() == m.len() {
                            for (a, b) in m.iter_mut().zip(&prev) {
                                *a = ((*a as u32 + *b as u32 + 1) / 2) as u8;
                            }
                        }
                        prev = m.clone();
                        *out.lock().unwrap() = Some(Arc::new(Mask { id: NEXT.fetch_add(1, Ordering::Relaxed), w: SIDE as u32, h: SIDE as u32, data: m }));
                        waker.wake();
                        if debug {
                            eprintln!("blink: mask in {:?}", t.elapsed());
                        }
                    }
                    Err(e) => eprintln!("blink: mask failed: {e}"),
                }
            }
        });
        w
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `BLINK_SEG_IMG=photo.jpg BLINK_SEG_OUT=mask.png cargo test segment_photo -- --ignored`: the mask of a photo
    #[test]
    #[ignore]
    fn segment_photo() {
        let (Some(path), Some(out)) = (std::env::var_os("BLINK_SEG_IMG"), std::env::var_os("BLINK_SEG_OUT")) else { return };
        let img = image::open(path).unwrap().to_rgb8();
        let small = image::imageops::resize(&img, 320, (320 * img.height() / img.width()).max(1), image::imageops::FilterType::Triangle);
        let rgb = Rgb { w: small.width() as usize, h: small.height() as usize, px: small.into_raw() };
        let m = Segmenter::new().unwrap().mask(&rgb).unwrap();
        // the photo on the left, the mask on the right, side by side
        let side = SIDE as u32;
        let left = image::imageops::resize(&img, side, side, image::imageops::FilterType::Triangle);
        let mut o = image::RgbImage::new(side * 2, side);
        for y in 0..side {
            for x in 0..side {
                o.put_pixel(x, y, *left.get_pixel(x, y));
                let v = m[(y * side + x) as usize];
                o.put_pixel(side + x, y, image::Rgb([v, v, v]));
            }
        }
        o.save(out).unwrap();
    }

    #[test]
    fn the_model_runs_and_a_blank_wall_has_no_person() {
        let seg = Segmenter::new().expect("model loads");
        let img = Rgb { w: 320, h: 180, px: vec![120; 320 * 180 * 3] };
        let m = seg.mask(&img).expect("runs");
        assert_eq!(m.len(), SIDE * SIDE);
        let avg = m.iter().map(|&v| v as u32).sum::<u32>() / m.len() as u32;
        eprintln!("blank wall: average person share {avg}/255");
        assert!(avg < 128, "a grey wall should not look like a person ({avg})");
    }
}
