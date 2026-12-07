//! The camera portal (`org.freedesktop.portal.Camera`): ask for access, then get a PipeWire connection that can see the
//! cameras and nothing else.

use std::collections::HashMap;
use std::os::fd::OwnedFd;
use zbus::blocking::{Connection, Proxy};
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};

const DEST: &str = "org.freedesktop.portal.Desktop";
const PATH: &str = "/org/freedesktop/portal/desktop";
const CAMERA: &str = "org.freedesktop.portal.Camera";

/// Ask for camera access and open the PipeWire remote. Blocks until the user (or a stored permission) answers.
pub fn open() -> Result<OwnedFd, String> {
    let err = |e: zbus::Error| e.to_string();
    let conn = Connection::session().map_err(err)?;
    let cam = Proxy::new(&conn, DEST, PATH, CAMERA).map_err(err)?;
    if let Ok(false) = cam.get_property::<bool>("IsCameraPresent") {
        return Err("the portal sees no camera".into());
    }

    // the answer arrives as a signal on a request object whose path we can compute, so listen before asking
    let sender = conn.unique_name().map(|n| n.trim_start_matches(':').replace('.', "_")).ok_or("no bus name")?;
    let token = format!("blink{}", std::process::id());
    let request = Proxy::new(&conn, DEST, format!("{PATH}/request/{sender}/{token}"), "org.freedesktop.portal.Request").map_err(err)?;
    let mut responses = request.receive_signal("Response").map_err(err)?;

    let options: HashMap<&str, Value> = HashMap::from([("handle_token", Value::from(token.as_str()))]);
    let _: OwnedObjectPath = cam.call("AccessCamera", &(options,)).map_err(err)?;
    let reply = responses.next().ok_or("the portal closed the request")?;
    let (code, _): (u32, HashMap<String, OwnedValue>) = reply.body().deserialize().map_err(err)?;
    match code {
        0 => {}
        1 => return Err("camera access was denied".into()),
        _ => return Err("the camera request was cancelled".into()),
    }

    let none: HashMap<&str, Value> = HashMap::new();
    let fd: zbus::zvariant::OwnedFd = cam.call("OpenPipeWireRemote", &(none,)).map_err(err)?;
    Ok(fd.into())
}
