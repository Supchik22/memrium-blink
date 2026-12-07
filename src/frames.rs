//! Turning the bytes a camera delivers into live frames, whichever way they arrived (V4L2 buffer or PipeWire buffer).

use chebrium::live::{Color, Frame, PixelFormat};

/// How the bytes are laid out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    Yuyv,
    Nv12,
    /// 4 bytes per pixel, blue first, last byte unused
    Bgrx,
    Mjpeg,
}

/// Build a frame from `data` with rows `stride` bytes apart (0 = tightly packed). `None` for a short or broken buffer.
pub fn make(src: Source, w: u32, h: u32, stride: usize, data: &[u8]) -> Option<Frame> {
    let (wu, hu) = (w as usize, h as usize);
    match src {
        Source::Yuyv => {
            let row = wu * 2;
            Frame::new(w, h, PixelFormat::Yuyv, Color::default(), rows(data, stride, row, hu)?)
        }
        Source::Bgrx => {
            let row = wu * 4;
            Frame::new(w, h, PixelFormat::Bgra, Color::default(), rows(data, stride, row, hu)?)
        }
        Source::Nv12 => {
            let s = if stride == 0 { wu } else { stride };
            let mut out = Vec::with_capacity(wu * hu * 3 / 2);
            for y in 0..hu {
                out.extend_from_slice(data.get(y * s..y * s + wu)?);
            }
            let base = s * hu;
            for y in 0..hu / 2 {
                out.extend_from_slice(data.get(base + y * s..base + y * s + wu)?);
            }
            Frame::new(w, h, PixelFormat::Nv12, Color::default(), out)
        }
        Source::Mjpeg => {
            // a dropped USB packet makes a truncated JPEG: skip that frame instead of showing garbage
            let img = image::load_from_memory_with_format(data, image::ImageFormat::Jpeg).ok()?.into_rgba8();
            let (iw, ih) = img.dimensions();
            let mut px = img.into_raw();
            for p in px.chunks_exact_mut(4) {
                p.swap(0, 2);
            }
            Frame::new(iw, ih, PixelFormat::Bgra, Color::default(), px)
        }
    }
}

/// `h` rows of `row` bytes out of a buffer whose rows are `stride` apart.
fn rows(data: &[u8], stride: usize, row: usize, h: usize) -> Option<Vec<u8>> {
    if stride == 0 || stride == row {
        return data.get(..row * h).map(<[u8]>::to_vec);
    }
    let mut out = Vec::with_capacity(row * h);
    for y in 0..h {
        out.extend_from_slice(data.get(y * stride..y * stride + row)?);
    }
    Some(out)
}
