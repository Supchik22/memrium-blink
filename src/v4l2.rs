//! Minimal V4L2 capture over `libc`: open a device, pick a format, mmap the driver's buffers and hand out frames.
//! Only what a webcam preview needs (single-planar video capture, memory-mapped streaming).

use super::frames::{self, Source};
use chebrium::live::Frame;
use std::ffi::CString;
use std::os::raw::{c_int, c_ulong, c_void};

const CAPTURE: u32 = 1;
const MMAP: u32 = 1;
const CAP_VIDEO_CAPTURE: u32 = 0x1;
const CAP_STREAMING: u32 = 0x0400_0000;
const CAP_DEVICE_CAPS: u32 = 0x8000_0000;

const fn fourcc(s: &[u8; 4]) -> u32 {
    s[0] as u32 | (s[1] as u32) << 8 | (s[2] as u32) << 16 | (s[3] as u32) << 24
}
const YUYV: u32 = fourcc(b"YUYV");
const NV12: u32 = fourcc(b"NV12");
const MJPG: u32 = fourcc(b"MJPG");

#[repr(C)]
struct Capability {
    driver: [u8; 16],
    card: [u8; 32],
    bus_info: [u8; 32],
    version: u32,
    capabilities: u32,
    device_caps: u32,
    reserved: [u32; 3],
}

#[repr(C)]
struct FmtDesc {
    index: u32,
    kind: u32,
    flags: u32,
    description: [u8; 32],
    pixelformat: u32,
    mbus_code: u32,
    reserved: [u32; 3],
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct PixFormat {
    width: u32,
    height: u32,
    pixelformat: u32,
    field: u32,
    bytesperline: u32,
    sizeimage: u32,
    colorspace: u32,
    private: u32,
    flags: u32,
    ycbcr_enc: u32,
    quantization: u32,
    xfer_func: u32,
}

#[repr(C)]
struct Format {
    kind: u32,
    // the kernel's union is 8-aligned (it holds pointers), so it starts at offset 8
    _align: u32,
    pix: PixFormat,
    // the union is 200 bytes; the pix member takes 48 of them
    rest: [u8; 152],
}

#[repr(C)]
struct RequestBuffers {
    count: u32,
    kind: u32,
    memory: u32,
    capabilities: u32,
    flags: u8,
    reserved: [u8; 3],
}

#[repr(C)]
struct Buffer {
    index: u32,
    kind: u32,
    bytesused: u32,
    flags: u32,
    field: u32,
    timestamp: [i64; 2],
    timecode: [u32; 4],
    sequence: u32,
    memory: u32,
    offset: u64,
    length: u32,
    reserved2: u32,
    request_fd: i32,
}

const fn ioc(dir: c_ulong, nr: c_ulong, size: usize) -> c_ulong {
    dir << 30 | (size as c_ulong) << 16 | (b'V' as c_ulong) << 8 | nr
}
const READ: c_ulong = 2;
const WRITE: c_ulong = 1;
const VIDIOC_QUERYCAP: c_ulong = ioc(READ, 0, std::mem::size_of::<Capability>());
const VIDIOC_ENUM_FMT: c_ulong = ioc(READ | WRITE, 2, std::mem::size_of::<FmtDesc>());
const VIDIOC_S_FMT: c_ulong = ioc(READ | WRITE, 5, std::mem::size_of::<Format>());
const VIDIOC_REQBUFS: c_ulong = ioc(READ | WRITE, 8, std::mem::size_of::<RequestBuffers>());
const VIDIOC_QUERYBUF: c_ulong = ioc(READ | WRITE, 9, std::mem::size_of::<Buffer>());
const VIDIOC_QBUF: c_ulong = ioc(READ | WRITE, 15, std::mem::size_of::<Buffer>());
const VIDIOC_DQBUF: c_ulong = ioc(READ | WRITE, 17, std::mem::size_of::<Buffer>());
const VIDIOC_STREAMON: c_ulong = ioc(WRITE, 18, 4);
const VIDIOC_STREAMOFF: c_ulong = ioc(WRITE, 19, 4);

fn ioctl<T>(fd: c_int, req: c_ulong, arg: &mut T) -> std::io::Result<()> {
    loop {
        // SAFETY: `arg` is a live, correctly sized `repr(C)` struct for this request
        let r = unsafe { libc::ioctl(fd, req as _, arg as *mut T as *mut c_void) };
        if r >= 0 {
            return Ok(());
        }
        let e = std::io::Error::last_os_error();
        if e.kind() != std::io::ErrorKind::Interrupted {
            return Err(e);
        }
    }
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(&b[..b.iter().position(|&c| c == 0).unwrap_or(b.len())]).into_owned()
}

/// A capture device found on the machine.
#[derive(Clone, Debug)]
pub struct Info {
    pub path: String,
    pub name: String,
}

/// Every `/dev/video*` node that can capture video (the metadata nodes of a camera are left out).
pub fn list() -> Vec<Info> {
    let mut out = Vec::new();
    let Ok(dir) = std::fs::read_dir("/dev") else { return out };
    let mut paths: Vec<String> = dir.flatten().map(|e| e.path().to_string_lossy().into_owned()).filter(|p| p.starts_with("/dev/video")).collect();
    paths.sort_by_key(|p| p.trim_start_matches("/dev/video").parse::<u32>().unwrap_or(u32::MAX));
    for path in paths {
        let Ok(c) = CString::new(path.clone()) else { continue };
        // SAFETY: a valid NUL-terminated path
        let fd = unsafe { libc::open(c.as_ptr(), libc::O_RDWR | libc::O_CLOEXEC) };
        if fd < 0 {
            continue;
        }
        let mut cap: Capability = unsafe { std::mem::zeroed() };
        if ioctl(fd, VIDIOC_QUERYCAP, &mut cap).is_ok() {
            let caps = if cap.capabilities & CAP_DEVICE_CAPS != 0 { cap.device_caps } else { cap.capabilities };
            if caps & CAP_VIDEO_CAPTURE != 0 && caps & CAP_STREAMING != 0 {
                out.push(Info { path, name: text(&cap.card) });
            }
        }
        // SAFETY: fd was opened above
        unsafe { libc::close(fd) };
    }
    out
}

struct Mapped {
    ptr: *mut c_void,
    len: usize,
}

/// An open, streaming device.
pub struct Camera {
    fd: c_int,
    maps: Vec<Mapped>,
    pub w: u32,
    pub h: u32,
    pixelformat: u32,
    stride: usize,
}

impl Camera {
    /// Open `path` and start streaming. `prefer_yuyv` skips MJPEG (no decoding, but USB cameras often drop to a few fps).
    pub fn open(path: &str, want: (u32, u32), prefer_yuyv: bool) -> std::io::Result<Camera> {
        let c = CString::new(path).map_err(|_| std::io::Error::other("bad path"))?;
        // SAFETY: a valid NUL-terminated path
        let fd = unsafe { libc::open(c.as_ptr(), libc::O_RDWR | libc::O_CLOEXEC) };
        if fd < 0 {
            return Err(std::io::Error::last_os_error());
        }
        let mut cam = Camera { fd, maps: Vec::new(), w: 0, h: 0, pixelformat: 0, stride: 0 };
        let mut offered = Vec::new();
        for index in 0.. {
            let mut d: FmtDesc = unsafe { std::mem::zeroed() };
            d.index = index;
            d.kind = CAPTURE;
            if ioctl(fd, VIDIOC_ENUM_FMT, &mut d).is_err() {
                break;
            }
            offered.push(d.pixelformat);
        }
        let order: &[u32] = if prefer_yuyv { &[YUYV, NV12, MJPG] } else { &[MJPG, YUYV, NV12] };
        let pick = order.iter().copied().find(|f| offered.contains(f)).ok_or_else(|| std::io::Error::other("no usable pixel format"))?;
        let mut f: Format = unsafe { std::mem::zeroed() };
        f.kind = CAPTURE;
        f.pix.width = want.0;
        f.pix.height = want.1;
        f.pix.pixelformat = pick;
        f.pix.field = 1; // progressive
        ioctl(fd, VIDIOC_S_FMT, &mut f)?;
        (cam.w, cam.h, cam.pixelformat, cam.stride) = (f.pix.width, f.pix.height, f.pix.pixelformat, f.pix.bytesperline as usize);

        let mut req = RequestBuffers { count: 4, kind: CAPTURE, memory: MMAP, capabilities: 0, flags: 0, reserved: [0; 3] };
        ioctl(fd, VIDIOC_REQBUFS, &mut req)?;
        for index in 0..req.count {
            let mut b: Buffer = unsafe { std::mem::zeroed() };
            (b.index, b.kind, b.memory) = (index, CAPTURE, MMAP);
            ioctl(fd, VIDIOC_QUERYBUF, &mut b)?;
            // SAFETY: mapping the driver's buffer at the offset it reported
            let ptr = unsafe { libc::mmap(std::ptr::null_mut(), b.length as usize, libc::PROT_READ, libc::MAP_SHARED, fd, b.offset as libc::off_t) };
            if ptr == libc::MAP_FAILED {
                return Err(std::io::Error::last_os_error());
            }
            cam.maps.push(Mapped { ptr, len: b.length as usize });
            ioctl(fd, VIDIOC_QBUF, &mut b)?;
        }
        let mut kind = CAPTURE;
        ioctl(fd, VIDIOC_STREAMON, &mut kind)?;
        Ok(cam)
    }

    pub fn format_name(&self) -> &'static str {
        match self.pixelformat {
            MJPG => "MJPEG",
            YUYV => "YUYV",
            _ => "NV12",
        }
    }

    /// Wait up to `timeout_ms` for the next frame; `Ok(None)` on a timeout or a frame that could not be used.
    pub fn next(&mut self, timeout_ms: i32) -> std::io::Result<Option<Frame>> {
        let mut p = libc::pollfd { fd: self.fd, events: libc::POLLIN, revents: 0 };
        // SAFETY: one valid pollfd
        let n = unsafe { libc::poll(&mut p, 1, timeout_ms) };
        if n < 0 {
            let e = std::io::Error::last_os_error();
            return if e.kind() == std::io::ErrorKind::Interrupted { Ok(None) } else { Err(e) };
        }
        if n == 0 {
            return Ok(None);
        }
        let mut b: Buffer = unsafe { std::mem::zeroed() };
        (b.kind, b.memory) = (CAPTURE, MMAP);
        ioctl(self.fd, VIDIOC_DQBUF, &mut b)?;
        let m = &self.maps[b.index as usize];
        // SAFETY: the mapping lives as long as `self` and the driver wrote `bytesused` bytes into it
        let data = unsafe { std::slice::from_raw_parts(m.ptr as *const u8, (b.bytesused as usize).min(m.len)) };
        let frame = self.convert(data);
        ioctl(self.fd, VIDIOC_QBUF, &mut b)?;
        Ok(frame)
    }

    fn convert(&self, data: &[u8]) -> Option<Frame> {
        let src = match self.pixelformat {
            YUYV => Source::Yuyv,
            NV12 => Source::Nv12,
            _ => Source::Mjpeg,
        };
        frames::make(src, self.w, self.h, self.stride, data)
    }
}

impl Drop for Camera {
    fn drop(&mut self) {
        let mut kind = CAPTURE;
        let _ = ioctl(self.fd, VIDIOC_STREAMOFF, &mut kind);
        for m in &self.maps {
            // SAFETY: each mapping came from mmap with this length
            unsafe { libc::munmap(m.ptr, m.len) };
        }
        // SAFETY: fd was opened in `open`
        unsafe { libc::close(self.fd) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn struct_sizes_match_the_kernel() {
        assert_eq!(std::mem::size_of::<Capability>(), 104);
        assert_eq!(std::mem::size_of::<FmtDesc>(), 64);
        assert_eq!(std::mem::size_of::<Format>(), 208);
        assert_eq!(std::mem::size_of::<RequestBuffers>(), 20);
        assert_eq!(std::mem::size_of::<Buffer>(), 88);
        assert_eq!(VIDIOC_QUERYCAP, 0x80685600);
        assert_eq!(VIDIOC_S_FMT, 0xc0d05605);
        assert_eq!(VIDIOC_DQBUF, 0xc0585611);
    }
}
