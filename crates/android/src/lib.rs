//! Thin JNI bridge; all decisions are made in `twin_core::host`.
#![cfg(target_os = "android")]
use jni::{JNIEnv, objects::{JByteArray, JClass, JIntArray, JObject, JShortArray, JString}, sys::{jboolean, jint, jlong, jstring}};
use std::{cell::RefCell, path::Path, sync::{Arc, Mutex, OnceLock}, time::Duration};
use tokio::{runtime::Runtime, sync::watch};
use twin_core::{host::Host, proto::{Codec, Frame}, update::{self, Updater}};

struct Core {
    rt: Runtime,
    host: Arc<Host>,
    updates: Arc<Updater>,
    changes: Mutex<watch::Receiver<u64>>,
}
static CORE: OnceLock<Core> = OnceLock::new();

fn text(env: &mut JNIEnv, s: &JString) -> String {
    env.get_string(s).map(Into::into).unwrap_or_default()
}
fn string(env: &JNIEnv, s: &str) -> jstring {
    env.new_string(s).map_or(std::ptr::null_mut(), |s| s.into_raw())
}

/// `boot` stays the same until the phone restarts. Returns an error message, or null.
#[unsafe(no_mangle)]
pub extern "system" fn Java_app_twinmanager_Core_nInit(mut env: JNIEnv, _: JClass, context: JObject, dir: JString, name: JString, boot: JString) -> jstring {
    if CORE.get().is_some() {
        return std::ptr::null_mut();
    }
    let (dir, name, boot) = (text(&mut env, &dir), text(&mut env, &name), text(&mut env, &boot));
    let r = (|| {
        // Lets the network code ask Android for its DNS servers. The reference is kept forever.
        let ctx = std::mem::ManuallyDrop::new(env.new_global_ref(&context)?);
        let vm = env.get_java_vm()?.get_java_vm_pointer();
        unsafe { ndk_context::initialize_android_context(vm.cast(), ctx.as_obj().as_raw().cast()) };
        let rt = Runtime::new()?;
        let host = Host::new(rt.handle().clone(), Path::new(&dir), &name, true, true, &boot)?;
        let changes = Mutex::new(host.subscribe());
        let h = host.clone();
        let updates = Updater::new(rt.handle().clone(), Path::new(&dir), update::FILE, move || h.changed());
        let _ = CORE.set(Core { rt, host, updates, changes });
        anyhow::Ok(())
    })();
    match r {
        Ok(()) => std::ptr::null_mut(),
        Err(e) => string(&env, &e.to_string()),
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_app_twinmanager_Core_nStatus(env: JNIEnv, _: JClass) -> jstring {
    let Some(c) = CORE.get() else { return std::ptr::null_mut() };
    string(&env, &serde_json::to_string(&c.host.status()).unwrap_or_default())
}

/// What is known about a newer version, as JSON.
#[unsafe(no_mangle)]
pub extern "system" fn Java_app_twinmanager_Core_nUpdate(env: JNIEnv, _: JClass) -> jstring {
    let Some(c) = CORE.get() else { return std::ptr::null_mut() };
    string(&env, &serde_json::to_string(&c.updates.state()).unwrap_or_default())
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_app_twinmanager_Core_nVersion(env: JNIEnv, _: JClass) -> jstring {
    string(&env, update::CURRENT)
}

/// Blocks until something changed or the time is up.
#[unsafe(no_mangle)]
pub extern "system" fn Java_app_twinmanager_Core_nWait(_: JNIEnv, _: JClass, ms: jint) {
    let Some(c) = CORE.get() else { return };
    let mut rx = c.changes.lock().unwrap_or_else(|e| e.into_inner());
    let _ = c.rt.block_on(async { tokio::time::timeout(Duration::from_millis(ms as u64), rx.changed()).await });
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_app_twinmanager_Core_nDo(mut env: JNIEnv, _: JClass, what: JString, arg: JString) {
    let Some(Core { host: h, updates, .. }) = CORE.get() else { return };
    let (what, arg) = (text(&mut env, &what), text(&mut env, &arg));
    let on = arg == "true";
    match what.as_str() {
        "enabled" => h.set_enabled(on),
        "can_control" => h.set_can_control(on),
        "allow_control" => h.set_allow_control(on),
        "autostart" => h.set_autostart(on),
        "auto_accept" => h.set_auto_accept(on),
        "share_sound" => h.set_share_sound(on),
        "local_input" => h.local_input(),
        "paused" => h.set_paused(on),
        "stop" => h.stop(),
        "check_update" => updates.check_now(),
        "update" => updates.download(),
        "update_failed" => updates.failed(&arg),
        "fail" => h.fail(&arg),
        "revoke" => h.revoke_control(),
        "pair" => h.start_pairing(),
        "cancel_pair" => h.cancel_pairing(),
        "remove" => h.remove_device(&arg),
        "yes" | "no" => if let Ok(id) = arg.parse() { h.answer(id, what == "yes") },
        _ => {}
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_app_twinmanager_Core_nFrame(env: JNIEnv, _: JClass, session: jlong, codec: jint, key: jboolean, w: jint, h: jint, data: JByteArray) -> jboolean {
    let (Some(c), Some(codec)) = (CORE.get(), Codec::from_u8(codec as u8)) else { return 0 };
    let Ok(data) = env.convert_byte_array(&data) else { return 0 };
    c.host.push_frame(session as u64, Frame { key: key != 0, codec, width: w as u16, height: h as u16, data }) as jboolean
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_app_twinmanager_Core_nWantsSound(_: JNIEnv, _: JClass, session: jlong) -> jboolean {
    CORE.get().is_some_and(|c| c.host.wants_sound(session as u64)) as jboolean
}

/// The first `n` samples of `pcm`. False: do not capture sound (any more).
#[unsafe(no_mangle)]
pub extern "system" fn Java_app_twinmanager_Core_nSound(env: JNIEnv, _: JClass, session: jlong, pcm: JShortArray, n: jint) -> jboolean {
    // Called fifty times a second, always from the same thread.
    thread_local!(static PCM: RefCell<Vec<i16>> = const { RefCell::new(vec![]) });
    let Some(c) = CORE.get() else { return 0 };
    PCM.with_borrow_mut(|b| {
        b.resize(n.max(0) as usize, 0);
        env.get_short_array_region(&pcm, 0, b).is_ok() && c.host.push_sound(session as u64, b)
    }) as jboolean
}

/// Fills `out` with ready, paused, key, codec, bps, percent, fps. False: the session is over.
#[unsafe(no_mangle)]
pub extern "system" fn Java_app_twinmanager_Core_nPlan(env: JNIEnv, _: JClass, session: jlong, wait: jint, out: JIntArray) -> jboolean {
    let Some(p) = CORE.get().and_then(|c| c.host.plan(session as u64, Duration::from_millis(wait as u64))) else { return 0 };
    let v = [p.ready as jint, p.paused as jint, p.key as jint, p.codec as jint, p.bps as jint, p.percent as jint, p.fps as jint];
    env.set_int_array_region(&out, 0, &v).is_ok() as jboolean
}

/// Bit n set: codec n is encoded in hardware.
#[unsafe(no_mangle)]
pub extern "system" fn Java_app_twinmanager_Core_nEncoders(_: JNIEnv, _: JClass, mask: jint) {
    if let Some(c) = CORE.get() {
        c.host.set_encoders((0..3).filter(|n| mask >> n & 1 == 1).filter_map(Codec::from_u8).collect());
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_app_twinmanager_Core_nCodecFailed(_: JNIEnv, _: JClass, session: jlong, codec: jint) -> jboolean {
    let (Some(c), Some(codec)) = (CORE.get(), Codec::from_u8(codec as u8)) else { return 0 };
    c.host.codec_failed(session as u64, codec) as jboolean
}

/// Next permitted input event as JSON, or null after the wait.
#[unsafe(no_mangle)]
pub extern "system" fn Java_app_twinmanager_Core_nInput(env: JNIEnv, _: JClass, ms: jint) -> jstring {
    match CORE.get().and_then(|c| c.host.next_input(Duration::from_millis(ms as u64))) {
        Some(e) => string(&env, &serde_json::to_string(&e).unwrap_or_default()),
        None => std::ptr::null_mut(),
    }
}
