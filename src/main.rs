//! Memrium Blink: a camera app on Chebrium. A capture thread reads the webcam over V4L2 (`v4l2.rs`), frames reach the
//! window through a `Mailbox` and are drawn by the graphics card (YUV -> RGB in the shader); the shutter saves a still
//! to ~/Pictures/Blink.

mod effects;
mod denoise;
mod enhance;
mod frames;
mod gesture;
mod light;
mod portal;
mod pw;
mod segment;
mod service;
mod settings;
mod v4l2;

use chebrium::app::{self, App, Config, Decorations, Host, Waker};
use chebrium::chrome;
use chebrium::draw::Align;
use effects::Effects;
use denoise::Denoise;
use enhance::Enhance;
use gesture::{Gesture, Worker};
use segment::SegWorker;
use light::StudioLight;
use settings::Settings;
use chebrium::input::{Key, KeyMods};
use chebrium::live::{self, Frame, LiveLayer, Mailbox};
use chebrium::picture::Pic;
use chebrium::ui::{Cursor, Ui};
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const GROUND: [f32; 3] = [0.04, 0.04, 0.045];
const K_SHUTTER: u64 = 91_000;
const K_BAR: u64 = 91_010;
const K_FX: u64 = 91_020;
const K_PANEL: u64 = 91_030;
const BAR_H: f32 = 52.0;
const FLASH: Duration = Duration::from_millis(260);
const TOAST: Duration = Duration::from_millis(3000);

enum Cmd {
    Open(usize),
}

/// What the capture thread tells the window.
#[derive(Default)]
pub struct Status {
    pub line: String,
    pub failed: bool,
    /// how many cameras the backend sees (the switch button needs two)
    pub cameras: usize,
}

/// How the window talks to whichever backend is running.
enum Control {
    V4l2(Sender<Cmd>),
    Portal(pipewire::channel::Sender<pw::Cmd>),
}

struct Blink {
    mail: Mailbox,
    frame: Option<Arc<Frame>>,
    cpu_pic: Option<(u64, Arc<Pic>)>,
    devices: Vec<v4l2::Info>,
    current: usize,
    control: Option<Control>,
    status: Arc<Mutex<Status>>,
    mirror: bool,
    /// gesture recognition + the reactions it triggers
    effects_on: bool,
    worker: Option<Worker>,
    reactions: Receiver<(Gesture, [f32; 2])>,
    reactions_tx: Option<Sender<(Gesture, [f32; 2])>>,
    fx: Effects,
    /// the picture improved by what the camera sees (key `i`)
    enhance: Enhance,
    denoise: Denoise,
    /// FSR 1 upscaling of the preview, and how sharp (0 .. 1)
    fsr: bool,
    fsr_amount: f32,
    /// the effects panel is open; the compare button is held (all effects off for now)
    panel: bool,
    compare: bool,
    /// the background behind a person is blurred (`segment.rs` finds the person), and how much (0 .. 1)
    blur: bool,
    blur_amount: f32,
    seg: Option<SegWorker>,
    /// a light on the face, the room behind darker (key `l`); found in the same person mask
    light: StudioLight,
    /// what was last written to the settings file
    prefs: Settings,
    /// draw what the hand detector sees (key `d`, or BLINK_DRAW=1)
    show_hand: bool,
    flash: Option<Instant>,
    toast: Option<(String, Instant)>,
    saved: Receiver<String>,
    save_tx: Sender<String>,
    shown: u32,
    since: Instant,
    fps: f32,
}

fn pictures_dir() -> PathBuf {
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
    home.join("Pictures").join("Blink")
}

/// `Blink 2026-10-30 15.20.01.jpg` in local time.
fn stamp() -> String {
    // SAFETY: localtime_r fills the zeroed struct from a valid time_t
    let t = unsafe {
        let now = libc::time(std::ptr::null_mut());
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&now, &mut tm);
        tm
    };
    format!("Blink {:04}-{:02}-{:02} {:02}.{:02}.{:02}", t.tm_year + 1900, t.tm_mon + 1, t.tm_mday, t.tm_hour, t.tm_min, t.tm_sec)
}

/// Write the frame as a JPEG. The picture comes from `Frame::to_pic`, the same conversion the preview uses.
fn save(frame: &Frame, enhance: &Enhance) -> Result<PathBuf, String> {
    let dir = pictures_dir();
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let pic = frame.to_pic();
    let (px, w, h) = pic.pixels();
    let mut rgb = Vec::with_capacity(w * h * 3);
    for p in px.chunks_exact(4) {
        rgb.extend_from_slice(&[p[2], p[1], p[0]]);
    }
    // the photo gets the correction the preview has
    enhance.apply(&mut rgb, w, h);
    let mut path = dir.join(format!("{}.jpg", stamp()));
    let mut n = 2;
    while path.exists() {
        path = dir.join(format!("{} {n}.jpg", stamp()));
        n += 1;
    }
    let file = std::fs::File::create(&path).map_err(|e| e.to_string())?;
    let mut enc = image::codecs::jpeg::JpegEncoder::new_with_quality(std::io::BufWriter::new(file), 95);
    enc.encode(&rgb, w as u32, h as u32, image::ExtendedColorType::Rgb8).map_err(|e| e.to_string())?;
    Ok(path)
}

/// The capture thread: owns the open device, switches it on request and parks while there is none.
fn capture(devices: Vec<v4l2::Info>, first: usize, rx: Receiver<Cmd>, mail: Mailbox, waker: Waker, status: Arc<Mutex<Status>>) {
    let yuyv = std::env::var_os("BLINK_YUYV").is_some();
    let mut want = Some(first);
    let mut cam: Option<v4l2::Camera> = None;
    loop {
        let cmd = if cam.is_some() { rx.try_recv().ok() } else { rx.recv_timeout(Duration::from_millis(500)).ok() };
        if let Some(Cmd::Open(i)) = cmd {
            want = Some(i);
        }
        if let Some(i) = want.take() {
            cam = None; // close the old one first: most cameras allow a single user
            let Some(info) = devices.get(i) else { continue };
            match v4l2::Camera::open(&info.path, (1280, 720), yuyv) {
                Ok(c) => {
                    *status.lock().unwrap() = Status { line: format!("{}  {}x{} {}", info.name, c.w, c.h, c.format_name()), failed: false, cameras: devices.len() };
                    cam = Some(c);
                }
                Err(e) => {
                    *status.lock().unwrap() = Status { line: format!("{}: {e}", info.name), failed: true, cameras: devices.len() };
                    waker.wake();
                }
            }
            continue;
        }
        if let Some(c) = cam.as_mut() {
            match c.next(200) {
                Ok(Some(f)) => {
                    mail.put(f);
                    waker.wake();
                }
                Ok(None) => {}
                Err(e) => {
                    *status.lock().unwrap() = Status { line: format!("camera lost: {e}"), failed: true, cameras: devices.len() };
                    cam = None;
                    waker.wake();
                }
            }
        }
    }
}

impl Blink {
    fn shutter(&mut self, host: &mut Host) {
        let Some(frame) = self.frame.clone() else { return };
        self.flash = Some(Instant::now());
        host.redraw = true;
        let tx = self.save_tx.clone();
        let enhance = self.enhance.clone();
        std::thread::spawn(move || {
            let _ = tx.send(match save(&frame, &enhance) {
                Ok(p) => format!("Saved {}", p.file_name().and_then(|n| n.to_str()).unwrap_or("photo")),
                Err(e) => format!("Could not save: {e}"),
            });
        });
    }

    /// The detector's skeleton, palm box and search window over the preview (a debugging view).
    fn draw_hand(&self, ui: &mut Ui<'_>, size: [f32; 2]) {
        let (Some(wk), Some(f)) = (&self.worker, &self.frame) else { return };
        let o = wk.overlay.lock().unwrap().clone();
        let area = live::fit(f.w as f32, f.h as f32, [0.0, 0.0, size[0], size[1]]);
        let map = |p: [f32; 2]| [area[0] + (if self.mirror { 1.0 - p[0] } else { p[0] }) * area[2], area[1] + p[1] * area[3]];
        for (a, b, c) in o.lines() {
            let (a, b) = (map(a), map(b));
            let n = (((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2)).sqrt() / 2.5).ceil().max(1.0) as usize;
            for i in 0..=n {
                let t = i as f32 / n as f32;
                ui.fill([a[0] + (b[0] - a[0]) * t - 1.5, a[1] + (b[1] - a[1]) * t - 1.5, 3.0, 3.0], 1.5, c, 0.95);
            }
        }
        for (p, c) in o.points() {
            let p = map(p);
            ui.fill([p[0] - 3.5, p[1] - 3.5, 7.0, 7.0], 3.5, c, 1.0);
        }
        let line = format!("hand conf {:.2}  {:?}", o.conf, o.gesture);
        ui.text_raw(16.0, size[1] - 14.0, &line, 11.0, true, [1.0, 1.0, 1.0], 0.8, Align::Left);
    }

    fn cameras(&self) -> usize {
        match self.control {
            Some(Control::Portal(_)) => self.status.lock().unwrap().cameras,
            _ => self.devices.len(),
        }
    }

    fn set_effects(&mut self, on: bool) {
        self.effects_on = on;
        if let Some(w) = &self.worker {
            w.on.store(on, std::sync::atomic::Ordering::Relaxed);
        }
    }

    fn switch(&mut self) {
        if self.cameras() < 2 {
            return;
        }
        self.frame = None;
        match &self.control {
            Some(Control::Portal(tx)) => {
                let _ = tx.send(pw::Cmd::Next);
            }
            Some(Control::V4l2(tx)) => {
                self.current = (self.current + 1) % self.devices.len();
                let _ = tx.send(Cmd::Open(self.current));
            }
            None => {}
        }
    }
}

impl App for Blink {
    fn start(&mut self, waker: Waker) {
        let (devices, mail, status) = (self.devices.clone(), self.mail.clone(), self.status.clone());
        let first = self.current;
        if let Some(tx) = self.reactions_tx.take() {
            self.worker = Some(Worker::spawn(self.effects_on, waker.clone(), tx));
        }
        self.seg = Some(SegWorker::spawn(self.blur, waker.clone()));
        let direct = std::env::var_os("BLINK_V4L2").is_some();
        // the portal first: it is the sanctioned way to a camera. If it is missing or refuses, read the device directly
        let fd = if direct { Err("BLINK_V4L2 is set".to_string()) } else { portal::open() };
        match fd {
            Ok(fd) => {
                let (tx, rx) = pipewire::channel::channel();
                self.control = Some(Control::Portal(tx));
                std::thread::spawn(move || {
                    if let Err(e) = pw::run(fd, rx, mail, waker.clone(), status.clone()) {
                        *status.lock().unwrap() = Status { line: e, failed: true, cameras: 0 };
                        waker.wake();
                    }
                });
            }
            Err(why) => {
                eprintln!("blink: no portal camera ({why}); reading the device directly");
                let (tx, rx) = channel();
                self.control = Some(Control::V4l2(tx));
                std::thread::spawn(move || capture(devices, first, rx, mail, waker, status));
            }
        }
    }

    fn key(&mut self, key: Key, _: KeyMods, host: &mut Host) {
        match key {
            Key::Char(' ') | Key::Enter => self.shutter(host),
            Key::Char('m') => self.mirror = !self.mirror,
            Key::Char('c') => self.switch(),
            Key::Char('p') => self.panel = !self.panel,
            Key::Char('b') => {
                self.blur = !self.blur;
                self.toast = Some((if self.blur { "Background blur on" } else { "Background blur off" }.to_string(), Instant::now()));
                host.redraw = true;
            }
            Key::Esc if self.panel => self.panel = false,
            Key::Char('l') => {
                self.light.on = !self.light.on;
                self.toast = Some((if self.light.on { "Studio light on" } else { "Studio light off" }.to_string(), Instant::now()));
                host.redraw = true;
            }
            Key::Char('d') => self.show_hand = !self.show_hand,
            Key::Char('i') => {
                self.enhance.on = !self.enhance.on;
                self.toast = Some((if self.enhance.on { "Picture improvement on" } else { "Picture improvement off" }.to_string(), Instant::now()));
                host.redraw = true;
            }
            Key::Char('f') => {
                self.fsr = !self.fsr;
                self.toast = Some((if self.fsr { "FSR upscaling on" } else { "FSR upscaling off" }.to_string(), Instant::now()));
                host.redraw = true;
            }
            Key::Char('n') => {
                self.denoise.on = !self.denoise.on;
                self.toast = Some((if self.denoise.on { "Noise reduction on" } else { "Noise reduction off" }.to_string(), Instant::now()));
                host.redraw = true;
            }
            Key::Char('e') => self.set_effects(!self.effects_on),
            // try the reactions without a hand in view
            Key::Char('1') => self.fx.trigger(Gesture::Like, [0.5, 0.6]),
            Key::Char('2') => self.fx.trigger(Gesture::Dislike, [0.5, 0.6]),
            Key::Char('3') => self.fx.trigger(Gesture::Peace, [0.5, 0.6]),
            Key::Esc => host.quit = true,
            _ => {}
        }
    }

    fn draw(&mut self, ui: &mut Ui<'_>, size: [f32; 2], host: &mut Host) {
        chrome::resize_borders(ui, host, size);
        let [w, h] = size;

        if let Some(f) = self.mail.take() {
            self.denoise.bypass = self.compare;
            let f = self.denoise.apply(&f);
            if let Some(wk) = self.worker.as_ref().filter(|_| self.effects_on) {
                *wk.slot.lock().unwrap() = Some(f.clone());
            }
            if let Some(sg) = self.seg.as_ref().filter(|_| (self.blur || self.light.on) && !self.compare) {
                *sg.slot.lock().unwrap() = Some(f.clone());
            }
            self.frame = Some(f);
            self.shown += 1;
        }
        while let Ok((g, at)) = self.reactions.try_recv() {
            self.fx.trigger(g, at);
        }
        if let Ok(msg) = self.saved.try_recv() {
            self.toast = Some((msg, Instant::now()));
        }
        if self.since.elapsed() >= Duration::from_secs(1) {
            self.fps = self.shown as f32 / self.since.elapsed().as_secs_f32();
            if std::env::var_os("BLINK_DEBUG").is_some() {
                eprintln!("blink: {:.1} fps shown, {} dropped, {}", self.fps, self.mail.dropped(), self.status.lock().unwrap().line);
            }
            (self.shown, self.since) = (0, Instant::now());
        }

        // the picture: the card draws it under the window, the processor path blits it
        match &self.frame {
            Some(f) => {
                self.enhance.watch(f);
                self.enhance.bypass = self.compare;
                let blurring = self.blur && !self.compare;
                let lighting = self.light.on && !self.compare;
                if let Some(sg) = &self.seg {
                    sg.on.store(blurring || lighting, std::sync::atomic::Ordering::Relaxed);
                }
                let mask = self.seg.as_ref().filter(|_| blurring || lighting).and_then(|sg| sg.out.lock().unwrap().clone());
                if lighting {
                    host.redraw |= self.light.watch(mask.as_deref(), f.w as f32 / f.h.max(1) as f32);
                }
                let light = self.light.light().filter(|_| lighting);
                // the radius in texels of the frame: a 720p picture takes 4 .. 32
                let radius = (4.0 + 28.0 * self.blur_amount) * f.w as f32 / 1280.0;
                let layer = LiveLayer::fitted(f.clone(), [0.0, 0.0, w, h], GROUND)
                    .mirrored(self.mirror)
                    .graded(self.enhance.grade())
                    .upscaled(self.fsr && !self.compare)
                    .fsr_sharpness(2.0 * (1.0 - self.fsr_amount))
                    .background_blur(mask.clone().filter(|_| blurring), radius)
                    .studio_light(mask, light);
                if host.gpu_layer {
                    host.live = Some(layer);
                } else {
                    if self.cpu_pic.as_ref().map(|(id, _)| *id) != Some(f.id) {
                        self.cpu_pic = Some((f.id, Arc::new(f.to_pic())));
                    }
                    ui.fill([0.0, 0.0, w, h], 0.0, GROUND, 1.0);
                    if let Some((_, pic)) = &self.cpu_pic {
                        ui.picture(layer.dest, pic, layer.src, 1.0);
                    }
                }
                host.redraw = true;
            }
            None => {
                host.live = None;
                ui.fill([0.0, 0.0, w, h], 0.0, GROUND, 1.0);
                let st = self.status.lock().unwrap();
                let (line, failed) = (st.line.clone(), st.failed);
                drop(st);
                let msg = if self.devices.is_empty() && !matches!(self.control, Some(Control::Portal(_))) {
                    "No camera found".to_string()
                } else if line.is_empty() {
                    "Starting the camera".to_string()
                } else {
                    line
                };
                ui.glyph(w / 2.0, h / 2.0 - 26.0, 44.0, "camera", [1.0, 1.0, 1.0], 0.35);
                let tone = if failed { [1.0, 0.55, 0.5] } else { [1.0, 1.0, 1.0] };
                ui.text_raw(w / 2.0, h / 2.0 + 24.0, &msg, 13.0, false, tone, 0.7, Align::Center);
            }
        }

        // controls: a glass pill at the bottom that fades in on movement over the window
        let near = ui.mouse[1] > h - 150.0 && ui.mouse[1] < h && ui.mouse[0] >= 0.0;
        let show = self.frame.is_none() || near || self.panel;
        let bar = ui.ease(K_BAR, if show { 1.0 } else { 0.0 }, 10.0);
        let mut used = false;
        if bar > 0.01 {
            let pill = [(w - 360.0) / 2.0, h - 104.0 + (1.0 - bar) * 16.0, 360.0, 72.0];
            // real glass over the picture (the card blurs and bends it); dark, as the white controls on it want
            let was = std::mem::replace(&mut ui.dark, true);
            ui.glass(pill, 36.0, bar);
            ui.dark = was;

            // shutter
            let (cx, cy) = (pill[0] + pill[2] / 2.0, pill[1] + 36.0);
            let r = [cx - 29.0, cy - 29.0, 58.0, 58.0];
            let hot = ui.hit(r);
            let grow = ui.ease(K_SHUTTER, if hot && ui.held { 0.0 } else if hot { 1.0 } else { 0.5 }, 22.0);
            ui.fill(r, 29.0, [1.0, 1.0, 1.0], 0.9 * bar);
            ui.fill([cx - 25.0, cy - 25.0, 50.0, 50.0], 25.0, [0.04, 0.04, 0.045], 0.9 * bar);
            let d = 42.0 + grow * 4.0 - if hot && ui.held { 4.0 } else { 0.0 };
            ui.fill([cx - d / 2.0, cy - d / 2.0, d, d], d / 2.0, [1.0, 1.0, 1.0], bar);
            if hot {
                ui.want_cursor(Cursor::Pointer);
                if ui.click {
                    used = true;
                    self.shutter(host);
                }
            }

            // mirror (left) and camera switch (right)
            let side = |ui: &mut Ui<'_>, x: f32, glyph: &str, on: bool, key: u64| -> bool {
                let r = [x - 20.0, cy - 20.0, 40.0, 40.0];
                let hot = ui.hit(r);
                let wash = ui.ease(key, if on { 0.28 } else if hot { 0.16 } else { 0.0 }, 22.0);
                ui.fill(r, 20.0, [1.0, 1.0, 1.0], wash * bar);
                ui.glyph(x, cy, 18.0, glyph, [1.0, 1.0, 1.0], 0.95 * bar);
                if hot {
                    ui.want_cursor(Cursor::Pointer);
                }
                hot && ui.click
            };
            if side(ui, pill[0] + 46.0, "flip-horizontal-2", self.mirror, K_BAR + 1) {
                used = true;
                self.mirror = !self.mirror;
            }
            if side(ui, pill[0] + 98.0, "sparkles", self.effects_on, K_FX) {
                used = true;
                self.set_effects(!self.effects_on);
            }
            if side(ui, pill[0] + pill[2] - 98.0, "sliders-horizontal", self.panel, K_PANEL + 1) {
                used = true;
                self.panel = !self.panel;
            }
            if self.cameras() > 1 && side(ui, pill[0] + pill[2] - 46.0, "refresh-cw", false, K_BAR + 2) {
                used = true;
                self.switch();
            }
        }

        used |= self.effects_panel(ui, size, host);

        // status in the corner and the toast
        if self.frame.is_some() {
            let st = self.status.lock().unwrap().line.clone();
            let line = format!("{st}  {:.0} fps{}", self.fps, if host.gpu_layer { "" } else { "  (cpu)" });
            let a = 0.55 * ui.ease(K_BAR + 3, if near { 1.0 } else { 0.0 }, 10.0);
            ui.text_raw(w - 16.0, h - 14.0, &line, 11.0, false, [1.0, 1.0, 1.0], a, Align::Right);
        }
        if let Some((msg, at)) = &self.toast {
            let age = at.elapsed();
            if age > TOAST {
                self.toast = None;
            } else {
                let a = (1.0 - (age.as_secs_f32() - 2.5).max(0.0) * 2.0).clamp(0.0, 1.0);
                let tw = ui.measure_raw(msg, 13.0, true) + 32.0;
                let slide = (1.0 - (age.as_secs_f32() * 6.0).min(1.0)) * 10.0;
                let r = [(w - tw) / 2.0, 64.0 - slide, tw, 34.0];
                let was = std::mem::replace(&mut ui.dark, true);
                ui.glass(r, 17.0, a);
                ui.dark = was;
                ui.text_raw(w / 2.0, r[1] + 22.0, msg, 13.0, true, [1.0, 1.0, 1.0], a, Align::Center);
                host.redraw = true;
            }
        }
        if self.show_hand && self.effects_on {
            self.draw_hand(ui, size);
        }
        self.fx.draw(ui, size, host, self.mirror);
        if let Some(at) = self.flash {
            let t = at.elapsed().as_secs_f32() / FLASH.as_secs_f32();
            if t >= 1.0 {
                self.flash = None;
            } else {
                ui.fill([0.0, 0.0, w, h], 0.0, [1.0, 1.0, 1.0], 0.75 * (1.0 - t) * (1.0 - t));
                host.redraw = true;
            }
        }

        // keep what was chosen (not while a slider is being dragged)
        if !ui.held {
            let now = Settings {
                mirror: self.mirror,
                reactions: self.effects_on,
                enhance: self.enhance.on,
                enhance_amount: self.enhance.amount,
                denoise: self.denoise.on,
                denoise_amount: self.denoise.amount,
                fsr: self.fsr,
                fsr_amount: self.fsr_amount,
                blur: self.blur,
                blur_amount: self.blur_amount,
                light: self.light.on,
                light_amount: self.light.amount,
            };
            if now != self.prefs {
                now.save();
                self.prefs = now;
            }
        }
        chrome::integrated(ui, host, size, BAR_H, used);
    }
}

/// One row of the effects panel: a name, a switch, and under it a slider for how much. Returns the row's height.
fn effect_row(ui: &mut Ui<'_>, px: f32, pw: f32, y: f32, a: f32, label: &str, on: &mut bool, amount: Option<&mut f32>) -> f32 {
    ui.text_raw(px + 18.0, y + 16.0, label, 13.0, true, [1.0; 3], 0.92 * a, Align::Left);
    ui.toggle(px + pw - 18.0 - 44.0, y + 2.0, on);
    match amount {
        Some(v) => {
            ui.slider_bare([px + 18.0, y + 38.0, pw - 36.0, 14.0], v, 0.0, 1.0);
            60.0
        }
        None => 38.0,
    }
}

impl Blink {
    /// The effects: a glass panel from the right with every effect's switch and strength, three presets and a button
    /// that shows the picture without them while it is held. Returns true when it took the click.
    fn effects_panel(&mut self, ui: &mut Ui<'_>, size: [f32; 2], host: &mut Host) -> bool {
        let [w, _h] = size;
        let was_cmp = self.compare;
        self.compare = false;
        let t = ui.ease(K_PANEL, if self.panel { 1.0 } else { 0.0 }, 12.0);
        if t < 0.01 {
            return false;
        }
        host.redraw |= t < 0.99;
        let pw = 296.0;
        let ph = 18.0 + 28.0 + 42.0 + 44.0 + 5.0 * 60.0 + 2.0 * 38.0 + 22.0;
        let panel = [w - pw - 14.0 + (1.0 - t) * 34.0, 64.0, pw, ph];
        let (ink, dark) = (ui.ink, ui.dark);
        ui.ink = [1.0; 3];
        ui.dark = true;
        ui.glass(panel, 26.0, t);
        let px = panel[0];
        let mut y = panel[1] + 18.0;
        ui.text_raw(px + 18.0, y + 14.0, "Effects", 15.0, true, [1.0; 3], 0.95 * t, Align::Left);
        y += 28.0;
        // presets
        let bw = (pw - 36.0 - 16.0) / 3.0;
        for (i, name) in ["Off", "Soft", "Strong"].iter().enumerate() {
            if ui.button([px + 18.0 + i as f32 * (bw + 8.0), y, bw, 30.0], name, false) {
                self.preset(i);
            }
        }
        y += 42.0;
        // hold to see the picture as the camera sends it
        let r = [px + 18.0, y, pw - 36.0, 32.0];
        let hot = ui.hit(r);
        if hot {
            ui.want_cursor(Cursor::Pointer);
        }
        let holding = hot && ui.held;
        ui.fill(r, 12.0, [1.0; 3], if holding { 0.30 } else if hot { 0.16 } else { 0.09 });
        ui.text_raw(r[0] + r[2] / 2.0, r[1] + 20.5, if holding { "Without effects" } else { "Hold to compare" }, 12.5, true, [1.0; 3], 0.9, Align::Center);
        self.compare = holding;
        y += 44.0;
        y += effect_row(ui, px, pw, y, t, "Noise reduction", &mut self.denoise.on, Some(&mut self.denoise.amount));
        y += effect_row(ui, px, pw, y, t, "Picture improvement", &mut self.enhance.on, Some(&mut self.enhance.amount));
        y += effect_row(ui, px, pw, y, t, "FSR upscaling", &mut self.fsr, Some(&mut self.fsr_amount));
        y += effect_row(ui, px, pw, y, t, "Background blur", &mut self.blur, Some(&mut self.blur_amount));
        y += effect_row(ui, px, pw, y, t, "Studio light", &mut self.light.on, Some(&mut self.light.amount));
        y += effect_row(ui, px, pw, y, t, "Mirror", &mut self.mirror, None);
        let mut reactions = self.effects_on;
        effect_row(ui, px, pw, y, t, "Reactions to gestures", &mut reactions, None);
        if reactions != self.effects_on {
            self.set_effects(reactions);
        }
        ui.ink = ink;
        ui.dark = dark;
        if was_cmp != self.compare {
            host.redraw = true;
        }
        ui.click && ui.hit(panel)
    }

    /// 0 turns the picture effects off, 1 and 2 turn them on, softly or strongly.
    fn preset(&mut self, i: usize) {
        let (on, dn, en, fs) = match i {
            0 => (false, 0.0, 0.0, 0.0),
            1 => (true, 0.4, 0.5, 0.6),
            _ => (true, 0.9, 1.0, 1.0),
        };
        // the background blur and the studio light change the picture the most: only the strong preset turns them on
        self.blur = i == 2;
        self.light.on = i == 2;
        if i == 2 {
            self.blur_amount = 0.6;
            self.light.amount = 0.5;
        }
        self.denoise.on = on;
        self.enhance.on = on;
        self.fsr = on;
        if on {
            (self.denoise.amount, self.enhance.amount, self.fsr_amount) = (dn, en, fs);
        }
        let _ = (dn, en, fs);
    }
}

fn main() {
    let devices = v4l2::list();
    if std::env::args().any(|a| a == "--list") {
        for d in &devices {
            println!("{}  {}", d.path, d.name);
        }
        return;
    }
    // no window: look for gestures for the desktop (Settings -> Privacy)
    if std::env::args().any(|a| a == "--gestures") {
        service::run(devices);
        return;
    }
    let (save_tx, saved) = channel();
    let (reactions_tx, reactions) = channel();
    let prefs = Settings::load();
    let blink = Blink {
        mail: Mailbox::new(),
        frame: None,
        cpu_pic: None,
        devices,
        current: 0,
        control: None,
        status: Arc::new(Mutex::new(Status::default())),
        mirror: prefs.mirror,
        effects_on: prefs.reactions && std::env::var_os("BLINK_NO_EFFECTS").is_none(),
        worker: None,
        reactions,
        reactions_tx: Some(reactions_tx),
        fx: Effects::default(),
        enhance: {
            let mut e = Enhance::new(prefs.enhance && std::env::var_os("BLINK_NO_ENHANCE").is_none());
            e.amount = prefs.enhance_amount;
            e
        },
        fsr: prefs.fsr && std::env::var_os("BLINK_NO_FSR").is_none(),
        fsr_amount: prefs.fsr_amount,
        panel: false,
        compare: false,
        blur: prefs.blur && std::env::var_os("BLINK_NO_BLUR").is_none(),
        blur_amount: prefs.blur_amount,
        seg: None,
        light: StudioLight::new(prefs.light && std::env::var_os("BLINK_NO_LIGHT").is_none(), prefs.light_amount),
        prefs,
        denoise: {
            let mut d = Denoise::new(prefs.denoise && std::env::var_os("BLINK_NO_DENOISE").is_none());
            d.amount = prefs.denoise_amount;
            d
        },
        show_hand: std::env::var_os("BLINK_DRAW").is_some(),
        flash: None,
        toast: None,
        saved,
        save_tx,
        shown: 0,
        since: Instant::now(),
        fps: 0.0,
    };
    app::run(Config::new("Memrium Blink", "memrium-blink").size(960, 600).min_size(420, 320).decorations(Decorations::Client), blink);
}
