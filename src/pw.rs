//! A PipeWire camera client. The connection comes from the camera portal, so only the camera nodes are visible. The
//! first `Video/Source` node is opened; `Cmd::Next` moves to the following one.
//!
//! Buffers: the stream accepts memory files, plain memory and DMA buffers. A DMA buffer is mapped and read between
//! `DMA_BUF_IOCTL_SYNC` calls, which is what the kernel requires for the processor to see what the device wrote.

use super::frames::{self, Source};
use super::Status;
use chebrium::app::Waker;
use chebrium::live::Mailbox;
use pipewire as pw;
use pw::{properties::properties, spa};
use spa::pod::{ChoiceValue, Object, Pod, Property, PropertyFlags, Value};
use spa::utils::{Choice, ChoiceEnum, ChoiceFlags, Fraction, Id, Rectangle};
use std::cell::RefCell;
use std::os::fd::OwnedFd;
use std::rc::Rc;
use std::sync::{Arc, Mutex};

pub enum Cmd {
    Next,
    #[allow(dead_code)]
    Quit,
}

/// What the stream settled on.
#[derive(Clone, Copy, Default)]
struct Negotiated {
    source: Option<Source>,
    w: u32,
    h: u32,
}

struct Active {
    _stream: pw::stream::StreamRc,
    _listener: pw::stream::StreamListener<Negotiated>,
}

struct Shared {
    nodes: Vec<(u32, String)>,
    current: usize,
    active: Option<Active>,
}

struct Out {
    mail: Mailbox,
    waker: Waker,
    status: Arc<Mutex<Status>>,
}

static FIRST: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

fn prop(key: u32, value: Value) -> Property {
    Property { key, flags: PropertyFlags::empty(), value }
}

fn serialize(obj: Object) -> Vec<u8> {
    spa::pod::serialize::PodSerializer::serialize(std::io::Cursor::new(Vec::new()), &Value::Object(obj)).expect("a pod").0.into_inner()
}

/// What we can take, best first: MJPEG (the only way many USB cameras reach 30 fps at 720p), then raw formats.
fn format_pods() -> Vec<Vec<u8>> {
    let common = |subtype: u32, format: Option<Vec<u32>>| {
        let mut p = vec![
            prop(spa::sys::SPA_FORMAT_mediaType, Value::Id(Id(spa::sys::SPA_MEDIA_TYPE_video))),
            prop(spa::sys::SPA_FORMAT_mediaSubtype, Value::Id(Id(subtype))),
        ];
        if let Some(f) = format {
            let alt: Vec<Id> = f.iter().map(|&v| Id(v)).collect();
            p.push(prop(
                spa::sys::SPA_FORMAT_VIDEO_format,
                Value::Choice(ChoiceValue::Id(Choice(ChoiceFlags::empty(), ChoiceEnum::Enum { default: Id(f[0]), alternatives: alt }))),
            ));
        }
        p.push(prop(
            spa::sys::SPA_FORMAT_VIDEO_size,
            Value::Choice(ChoiceValue::Rectangle(Choice(
                ChoiceFlags::empty(),
                ChoiceEnum::Range { default: Rectangle { width: 1280, height: 720 }, min: Rectangle { width: 160, height: 120 }, max: Rectangle { width: 1920, height: 1080 } },
            ))),
        ));
        p.push(prop(
            spa::sys::SPA_FORMAT_VIDEO_framerate,
            Value::Choice(ChoiceValue::Fraction(Choice(
                ChoiceFlags::empty(),
                ChoiceEnum::Range { default: Fraction { num: 30, denom: 1 }, min: Fraction { num: 1, denom: 1 }, max: Fraction { num: 60, denom: 1 } },
            ))),
        ));
        serialize(Object { type_: spa::sys::SPA_TYPE_OBJECT_Format, id: spa::sys::SPA_PARAM_EnumFormat, properties: p })
    };
    vec![
        common(spa::sys::SPA_MEDIA_SUBTYPE_mjpg, None),
        common(spa::sys::SPA_MEDIA_SUBTYPE_raw, Some(vec![spa::sys::SPA_VIDEO_FORMAT_YUY2, spa::sys::SPA_VIDEO_FORMAT_NV12, spa::sys::SPA_VIDEO_FORMAT_BGRx])),
    ]
}

fn buffers_pod() -> Vec<u8> {
    let kinds = [spa::sys::SPA_DATA_MemFd, spa::sys::SPA_DATA_MemPtr, spa::sys::SPA_DATA_DmaBuf].map(|k| 1i32 << k);
    serialize(Object {
        type_: spa::sys::SPA_TYPE_OBJECT_ParamBuffers,
        id: spa::sys::SPA_PARAM_Buffers,
        properties: vec![
            prop(spa::sys::SPA_PARAM_BUFFERS_buffers, Value::Choice(ChoiceValue::Int(Choice(ChoiceFlags::empty(), ChoiceEnum::Range { default: 4, min: 2, max: 8 })))),
            prop(
                spa::sys::SPA_PARAM_BUFFERS_dataType,
                Value::Choice(ChoiceValue::Int(Choice(ChoiceFlags::empty(), ChoiceEnum::Flags { default: kinds[0] | kinds[1] | kinds[2], flags: kinds.to_vec() }))),
            ),
        ],
    })
}

/// The kernel's rule for reading a DMA buffer from the processor: bracket the reads with sync ioctls.
fn dma_sync(fd: i32, end: bool) {
    const DMA_BUF_IOCTL_SYNC: libc::c_ulong = 0x4008_6200;
    const READ: u64 = 1;
    const END: u64 = 4;
    let mut flags: u64 = READ | if end { END } else { 0 };
    // SAFETY: a valid dma-buf fd and a u64 argument, as the ioctl defines
    unsafe { libc::ioctl(fd, DMA_BUF_IOCTL_SYNC as _, &mut flags as *mut u64) };
}

fn connect(core: &pw::core::CoreRc, shared: &Rc<RefCell<Shared>>, out: &Rc<Out>) {
    let (id, name) = {
        let mut s = shared.borrow_mut();
        s.active = None; // the old stream goes first
        match s.nodes.get(s.current) {
            Some(n) => n.clone(),
            None => return,
        }
    };
    let stream = match pw::stream::StreamRc::new(
        core.clone(),
        "Memrium Blink",
        properties! { *pw::keys::MEDIA_TYPE => "Video", *pw::keys::MEDIA_CATEGORY => "Capture", *pw::keys::MEDIA_ROLE => "Camera" },
    ) {
        Ok(s) => s,
        Err(e) => {
            fail(out, format!("{name}: {e}"));
            return;
        }
    };
    let (o_state, o_proc, shared_state) = (out.clone(), out.clone(), shared.clone());
    let label = name.clone();
    let listener = stream
        .add_local_listener_with_user_data(Negotiated::default())
        .state_changed(move |_, _, _, new| {
            if let pw::stream::StreamState::Error(e) = new {
                fail(&o_state, format!("{label}: {e}"));
            }
        })
        .param_changed(move |stream, fmt, id, param| {
            let Some(param) = param else { return };
            if id != spa::sys::SPA_PARAM_Format {
                return;
            }
            let Ok((_, subtype)) = spa::param::format_utils::parse_format(param) else { return };
            if subtype.0 == spa::sys::SPA_MEDIA_SUBTYPE_mjpg {
                *fmt = Negotiated { source: Some(Source::Mjpeg), w: 0, h: 0 };
            } else {
                let mut info = spa::param::video::VideoInfoRaw::new();
                if info.parse(param).is_err() {
                    return;
                }
                let source = match info.format().0 {
                    spa::sys::SPA_VIDEO_FORMAT_YUY2 => Source::Yuyv,
                    spa::sys::SPA_VIDEO_FORMAT_NV12 => Source::Nv12,
                    spa::sys::SPA_VIDEO_FORMAT_BGRx => Source::Bgrx,
                    _ => return,
                };
                let size = info.size();
                *fmt = Negotiated { source: Some(source), w: size.width, h: size.height };
            }
            let bytes = buffers_pod();
            if let Some(pod) = Pod::from_bytes(&bytes) {
                let _ = stream.update_params(&mut [pod]);
            }
            let _ = &shared_state;
        })
        .process(move |stream, fmt| {
            let Some(mut buffer) = stream.dequeue_buffer() else { return };
            let Some(data) = buffer.datas_mut().first_mut() else { return };
            let Some(source) = fmt.source else { return };
            let (size, stride, offset) = {
                let c = data.chunk();
                (c.size() as usize, c.stride().max(0) as usize, c.offset() as usize)
            };
            let (kind, fd) = (data.type_(), data.fd() as i32);
            let dma = kind == spa::buffer::DataType::DmaBuf;
            if dma {
                dma_sync(fd, false);
            }
            let frame = data.data().and_then(|d| {
                let end = (offset + if size == 0 { d.len() } else { size }).min(d.len());
                frames::make(source, fmt.w, fmt.h, stride, d.get(offset..end)?)
            });
            if dma {
                dma_sync(fd, true);
            }
            if let Some(f) = frame {
                if std::env::var_os("BLINK_DEBUG").is_some() && FIRST.swap(false, std::sync::atomic::Ordering::Relaxed) {
                    eprintln!("blink: pipewire gives {:?} {}x{} in a {:?} buffer, stride {stride}", source, f.w, f.h, kind);
                }
                o_proc.mail.put(f);
                o_proc.waker.wake();
            }
        })
        .register();
    let Ok(listener) = listener else { return };

    let pods = format_pods();
    let mut params: Vec<&Pod> = pods.iter().filter_map(|b| Pod::from_bytes(b)).collect();
    match stream.connect(spa::utils::Direction::Input, Some(id), pw::stream::StreamFlags::AUTOCONNECT | pw::stream::StreamFlags::MAP_BUFFERS, &mut params) {
        Ok(()) => {
            let n = shared.borrow().nodes.len();
            *out.status.lock().unwrap() = Status { line: name, failed: false, cameras: n };
            shared.borrow_mut().active = Some(Active { _stream: stream, _listener: listener });
        }
        Err(e) => fail(out, format!("{name}: {e}")),
    }
}

fn fail(out: &Out, line: String) {
    let mut st = out.status.lock().unwrap();
    st.line = line;
    st.failed = true;
    drop(st);
    out.waker.wake();
}

/// Run the PipeWire loop on the calling thread until `Cmd::Quit`.
pub fn run(fd: OwnedFd, rx: pw::channel::Receiver<Cmd>, mail: Mailbox, waker: Waker, status: Arc<Mutex<Status>>) -> Result<(), String> {
    let e = |e: pw::Error| e.to_string();
    pw::init();
    let mainloop = pw::main_loop::MainLoopRc::new(None).map_err(e)?;
    let context = pw::context::ContextRc::new(&mainloop, None).map_err(e)?;
    let core = context.connect_fd_rc(fd, None).map_err(e)?;
    let registry = core.get_registry_rc().map_err(e)?;
    let out = Rc::new(Out { mail, waker, status });
    let shared = Rc::new(RefCell::new(Shared { nodes: Vec::new(), current: 0, active: None }));

    let (c, s, o) = (core.clone(), shared.clone(), out.clone());
    let _registry = registry
        .add_listener_local()
        .global(move |g| {
            if g.type_ != pw::types::ObjectType::Node {
                return;
            }
            let Some(p) = g.props else { return };
            if p.get("media.class") != Some("Video/Source") {
                return;
            }
            let name = p.get("node.description").or(p.get("node.nick")).or(p.get("node.name")).unwrap_or("Camera").to_string();
            let first = {
                let mut sh = s.borrow_mut();
                sh.nodes.push((g.id, name));
                sh.active.is_none() && sh.nodes.len() == 1
            };
            if first {
                connect(&c, &s, &o);
            } else {
                o.status.lock().unwrap().cameras = s.borrow().nodes.len();
            }
        })
        .global_remove({
            let (c, s, o) = (core.clone(), shared.clone(), out.clone());
            move |id| {
                let (gone_current, empty) = {
                    let mut sh = s.borrow_mut();
                    let Some(i) = sh.nodes.iter().position(|n| n.0 == id) else { return };
                    sh.nodes.remove(i);
                    let cur = i == sh.current;
                    if sh.current >= sh.nodes.len() {
                        sh.current = 0;
                    }
                    (cur, sh.nodes.is_empty())
                };
                if gone_current {
                    if empty {
                        s.borrow_mut().active = None;
                        fail(&o, "the camera was unplugged".into());
                    } else {
                        connect(&c, &s, &o);
                    }
                }
            }
        })
        .register();

    let quit = mainloop.clone();
    let (c, s, o) = (core.clone(), shared.clone(), out.clone());
    let _rx = rx.attach(mainloop.loop_(), move |cmd| match cmd {
        Cmd::Next => {
            {
                let mut sh = s.borrow_mut();
                if sh.nodes.len() < 2 {
                    return;
                }
                sh.current = (sh.current + 1) % sh.nodes.len();
            }
            connect(&c, &s, &o);
        }
        Cmd::Quit => quit.quit(),
    });
    mainloop.run();
    Ok(())
}
