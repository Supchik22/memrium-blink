//! The gesture service: `memrium_blink --gestures`. No window: it opens the camera (through the portal, else the device),
//! looks for hand gestures and tells the desktop on standard output, one line each:
//!
//!   `status <text>`        what it is doing (asking for the camera, which camera)
//!   `error <text>`         it cannot go on (permission refused, no camera, models missing)
//!   `camera on`            the first picture arrived: the camera is in use
//!   `gesture like 0.52 0.40`  a steady gesture and where the hand was in the picture (0..1)
//!
//! The desktop starts it when Settings -> Privacy turns gestures on and stops it when they are turned off, which is what
//! closes the camera. It also ends by itself when the desktop is gone (its standard input closes): the camera must never
//! stay on without the program that asked for it.

use super::gesture::Worker;
use super::{capture, portal, pw, v4l2, Status};
use chebrium::app::Waker;
use chebrium::live::Mailbox;
use std::io::Read;
use std::sync::mpsc::{channel, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::time::Duration;

fn say(line: &str) {
    println!("{line}");
}

pub fn run(devices: Vec<v4l2::Info>) {
    // SAFETY: a plain prctl with a constant signal; if the parent thread dies this process is told to end
    unsafe {
        libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
    }
    std::thread::spawn(|| {
        let mut buf = [0u8; 64];
        while matches!(std::io::stdin().read(&mut buf), Ok(n) if n > 0) {}
        std::process::exit(0);
    });

    let (tx, rx) = channel();
    let (mail, waker, status) = (Mailbox::new(), Waker::detached(), Arc::new(Mutex::new(Status::default())));
    let worker = Worker::spawn(true, waker.clone(), tx);

    say("status asking for the camera");
    let direct = std::env::var_os("BLINK_V4L2").is_some();
    match if direct { Err("BLINK_V4L2 is set".to_string()) } else { portal::open() } {
        Ok(fd) => {
            let (tx, prx) = pipewire::channel::channel();
            let (mail, waker, status) = (mail.clone(), waker.clone(), status.clone());
            std::thread::spawn(move || {
                // (the sender stays alive in this thread so the loop is not told to stop)
                let _keep = tx;
                if let Err(e) = pw::run(fd, prx, mail, waker.clone(), status.clone()) {
                    *status.lock().unwrap() = Status { line: e, failed: true, cameras: 0 };
                }
            });
        }
        Err(why) if why.contains("denied") || why.contains("cancelled") => {
            say(&format!("error {why}"));
            return;
        }
        Err(why) => {
            eprintln!("blink: no portal camera ({why}); reading the device directly");
            if devices.is_empty() {
                say("error no camera found");
                return;
            }
            let (mail, waker, status) = (mail.clone(), waker.clone(), status.clone());
            let (tx, crx) = channel();
            std::thread::spawn(move || {
                let _keep = tx;
                capture(devices, 0, crx, mail, waker, status)
            });
        }
    }

    let (mut last, mut on) = (String::new(), false);
    loop {
        if let Some(frame) = mail.take() {
            if !on {
                on = true;
                say("camera on");
            }
            *worker.slot.lock().unwrap() = Some(frame);
        }
        {
            let s = status.lock().unwrap();
            if s.line != last {
                last = s.line.clone();
                if !last.is_empty() {
                    say(&format!("{} {}", if s.failed { "error" } else { "status" }, last));
                }
                if s.failed {
                    on = false;
                }
            }
        }
        match rx.recv_timeout(Duration::from_millis(50)) {
            Ok((g, at)) => say(&format!("gesture {} {:.3} {:.3}", format!("{g:?}").to_lowercase(), at[0], at[1])),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => {
                say("error the gesture models did not load");
                return;
            }
        }
    }
}
