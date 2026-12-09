//! Blink's photo core on the phone (see `merge`), and its door for Java: `ua.memrium.blink.Merge`.

pub mod merge;

use jni::objects::{JByteBuffer, JClass};
use jni::sys::{jboolean, jfloat, jint, jlong, jstring, JNI_FALSE, JNI_TRUE};
use jni::JNIEnv;
use merge::{Burst, Develop, Planes};
use std::panic::{catch_unwind, AssertUnwindSafe};

fn buffer(env: &JNIEnv, b: &JByteBuffer) -> Option<(*mut u8, usize)> {
    let p = env.get_direct_buffer_address(b).ok()?;
    let n = env.get_direct_buffer_capacity(b).ok()?;
    if p.is_null() {
        None
    } else {
        Some((p, n))
    }
}

fn burst<'a>(handle: jlong) -> Option<&'a mut Burst> {
    if handle == 0 {
        None
    } else {
        // SAFETY: the handle is a Box made by `begin` and not yet given to `free`
        Some(unsafe { &mut *(handle as *mut Burst) })
    }
}

fn truth(b: bool) -> jboolean {
    if b {
        JNI_TRUE
    } else {
        JNI_FALSE
    }
}

#[no_mangle]
pub extern "system" fn Java_ua_memrium_blink_Merge_begin(_env: JNIEnv, _c: JClass, w: jint, h: jint) -> jlong {
    catch_unwind(|| Box::into_raw(Box::new(Burst::new(w as usize, h as usize))) as jlong).unwrap_or(0)
}

/// One frame of the burst, from an `Image`'s planes; it is copied before this returns, so the image may be closed.
#[no_mangle]
pub extern "system" fn Java_ua_memrium_blink_Merge_add(
    env: JNIEnv, _c: JClass, handle: jlong, y: JByteBuffer, y_stride: jint, u: JByteBuffer, v: JByteBuffer, uv_stride: jint, uv_pixel: jint,
) -> jboolean {
    let Some(b) = burst(handle) else { return JNI_FALSE };
    let (Some(py), Some(pu), Some(pv)) = (buffer(&env, &y), buffer(&env, &u), buffer(&env, &v)) else { return JNI_FALSE };
    let (w, h) = b.size();
    let (ys, uvs, uvp) = (y_stride as usize, uv_stride as usize, uv_pixel as usize);
    // the planes must hold the picture
    if py.1 < (h - 1) * ys + w || pu.1 < (h / 2 - 1) * uvs + (w / 2 - 1) * uvp + 1 || pv.1 < (h / 2 - 1) * uvs + (w / 2 - 1) * uvp + 1 {
        return JNI_FALSE;
    }
    let ok = catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: direct buffers of the sizes checked above, alive for this call
        let p = unsafe {
            Planes {
                y: std::slice::from_raw_parts(py.0, py.1),
                y_stride: ys,
                u: std::slice::from_raw_parts(pu.0, pu.1),
                v: std::slice::from_raw_parts(pv.0, pv.1),
                uv_stride: uvs,
                uv_pixel: uvp,
            }
        };
        b.add_planes(&p);
    }));
    truth(ok.is_ok())
}

/// Waits for the merge, then develops the picture; false when there is nothing to develop.
#[no_mangle]
pub extern "system" fn Java_ua_memrium_blink_Merge_finish(
    _env: JNIEnv, _c: JClass, handle: jlong, gain: jfloat, sharpen: jfloat, corners: jfloat, mirror: jint,
) -> jboolean {
    let Some(b) = burst(handle) else { return JNI_FALSE };
    let d = Develop { gain, sharpen, corners, mirror: mirror.clamp(0, 2) as u8 };
    truth(catch_unwind(AssertUnwindSafe(|| b.finish(&d))).unwrap_or(false))
}

/// The developed picture into an encoder's input image (or any planes of the same layout).
#[no_mangle]
pub extern "system" fn Java_ua_memrium_blink_Merge_write(
    env: JNIEnv, _c: JClass, handle: jlong, y: JByteBuffer, y_stride: jint, u: JByteBuffer, v: JByteBuffer, uv_stride: jint, uv_pixel: jint,
) -> jboolean {
    let Some(b) = burst(handle) else { return JNI_FALSE };
    let (Some(py), Some(pu), Some(pv)) = (buffer(&env, &y), buffer(&env, &u), buffer(&env, &v)) else { return JNI_FALSE };
    let (w, h) = b.size();
    let (ys, uvs, uvp) = (y_stride as usize, uv_stride as usize, uv_pixel as usize);
    if py.1 < (h - 1) * ys + w || pu.1 < (h / 2 - 1) * uvs + (w / 2 - 1) * uvp + 1 || pv.1 < (h / 2 - 1) * uvs + (w / 2 - 1) * uvp + 1 {
        return JNI_FALSE;
    }
    // SAFETY: sizes checked above
    unsafe { b.write(py.0, ys, pu.0, pv.0, uvs, uvp) };
    JNI_TRUE
}

/// What the merge did, for the log.
#[no_mangle]
pub extern "system" fn Java_ua_memrium_blink_Merge_report(env: JNIEnv, _c: JClass, handle: jlong) -> jstring {
    let text = burst(handle).map(|b| b.report.clone()).unwrap_or_default();
    env.new_string(text).map(|s| s.into_raw()).unwrap_or(std::ptr::null_mut())
}

#[no_mangle]
pub extern "system" fn Java_ua_memrium_blink_Merge_free(_env: JNIEnv, _c: JClass, handle: jlong) {
    if handle != 0 {
        // SAFETY: made by `begin`, freed once
        drop(unsafe { Box::from_raw(handle as *mut Burst) });
    }
}
