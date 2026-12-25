//! Thin JNI bridge for the Android app that watches; sessions are run by `twin_core::viewer`.
#![cfg(target_os = "android")]
use anyhow::Result;
use jni::{JNIEnv, objects::{JClass, JIntArray, JObject, JString}, sys::{jboolean, jbyteArray, jint, jlong, jshortArray, jstring}};
use serde::Serialize;
use std::{collections::VecDeque, path::Path, sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock}, time::{Duration, Instant}};
use tokio::{runtime::Runtime, sync::{mpsc, watch}, task::AbortHandle};
use twin_core::{proto::{Codec, Frame, InputEvent, Msg}, update::{self, Updater}, viewer::{Event, Viewer}};

/// Queue places kept free for everything that must not get lost, such as letting go of a button.
const RESERVE: usize = 256;
/// The host stops long before this many unanswered pictures.
const MAX_FRAMES: usize = 32;
/// 200 ms of sound.
const MAX_SOUND: usize = 10;

#[derive(Default, Clone, Serialize)]
struct Pairing {
    busy: bool,
    number: String,
    paired: Option<String>,
    error: Option<String>,
}

/// What the app shows about a session.
#[derive(Default, Clone, Serialize)]
struct Shown {
    id: u64,
    name: String,
    accepted: bool,
    android: bool,
    control: bool,
    asked: bool,
    paused: bool,
    note: String,
}

struct Session {
    shown: Shown,
    tx: mpsc::Sender<Msg>,
    task: Option<AbortHandle>,
    frames: VecDeque<Frame>,
    /// Pictures were thrown away, so only a complete one is of use.
    need_key: bool,
    sound: VecDeque<Vec<i16>>,
}

#[derive(Default)]
struct State {
    pairing: Pairing,
    session: Option<Session>,
    next_id: u64,
    /// How the last session ended.
    note: String,
}

impl State {
    fn session(&mut self, id: u64) -> Option<&mut Session> {
        self.session.as_mut().filter(|s| s.shown.id == id)
    }
}

struct Core {
    rt: Runtime,
    viewer: Arc<Viewer>,
    updates: Arc<Updater>,
    state: Mutex<State>,
    media: Condvar,
    version: Arc<watch::Sender<u64>>,
    changes: Mutex<watch::Receiver<u64>>,
}
static CORE: OnceLock<Core> = OnceLock::new();

fn text(env: &mut JNIEnv, s: &JString) -> String {
    env.get_string(s).map(Into::into).unwrap_or_default()
}
fn string(env: &JNIEnv, s: &str) -> jstring {
    env.new_string(s).map_or(std::ptr::null_mut(), |s| s.into_raw())
}

impl Core {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
    fn changed(&self) {
        self.version.send_modify(|v| *v += 1);
    }
    fn note(&self, r: Result<()>) {
        self.lock().note = r.err().map(|e| e.to_string()).unwrap_or_default();
        self.changed();
    }

    fn pair(&'static self, code: String) {
        let mut s = self.lock();
        if s.pairing.busy {
            return;
        }
        s.pairing = Pairing { busy: true, ..Default::default() };
        drop(s);
        self.changed();
        self.rt.spawn(async move {
            let show = |n| {
                self.lock().pairing.number = n;
                self.changed();
            };
            let r = self.viewer.pair(&code, None, show).await;
            self.lock().pairing = match r {
                Ok(d) => Pairing { paired: Some(d.name), ..Default::default() },
                Err(e) => Pairing { error: Some(e.to_string()), ..Default::default() },
            };
            self.changed();
        });
    }

    fn connect(&'static self, key: &str, message: String, codecs: Vec<Codec>) {
        let Some(device) = self.viewer.devices().into_iter().find(|d| d.key == key) else { return };
        let mut s = self.lock();
        if s.session.is_some() {
            return;
        }
        let (tx, rx) = mpsc::channel(2 * RESERVE);
        s.next_id += 1;
        let id = s.next_id;
        s.note.clear();
        let shown = Shown { id, name: device.name.clone(), ..Default::default() };
        s.session = Some(Session { shown, tx, task: None, frames: VecDeque::new(), need_key: false, sound: VecDeque::new() });
        // Still under the lock, so the session cannot end before its task is known.
        let task = self.rt.spawn(async move {
            self.viewer.watch(&device, codecs, true, message, None, rx, |e| self.event(id, e)).await;
        });
        s.session.as_mut().unwrap().task = Some(task.abort_handle());
        drop(s);
        self.changed();
    }

    fn event(&self, id: u64, e: Event) {
        let mut state = self.lock();
        let Some(s) = state.session(id) else { return };
        match e {
            Event::Video(f) => {
                s.need_key &= !f.key;
                s.frames.push_back(f);
                if s.need_key || s.shown.paused || s.frames.len() > MAX_FRAMES {
                    s.need_key |= !s.shown.paused;
                    if s.need_key {
                        let _ = s.tx.try_send(Msg::Keyframe);
                    }
                    // Thrown away, but still answered: the host counts on it.
                    for _ in s.frames.drain(..) {
                        let _ = s.tx.try_send(Msg::Ack);
                    }
                }
                self.media.notify_all();
                return;
            }
            Event::Sound(p) => {
                if s.sound.len() >= MAX_SOUND {
                    s.sound.pop_front();
                }
                s.sound.push_back(p);
                self.media.notify_all();
                return;
            }
            Event::Accepted { android, .. } => {
                s.shown.accepted = true;
                s.shown.android = android;
            }
            Event::Control(on) => {
                s.shown.control = on;
                s.shown.asked = false;
                s.shown.note = if on { "You have control" } else { "Control ended" }.into();
            }
            Event::ControlDenied => {
                s.shown.asked = false;
                s.shown.note = "Control was not allowed".into();
            }
            Event::Paused(p) => {
                s.shown.paused = p;
                for _ in s.frames.drain(..) {
                    let _ = s.tx.try_send(Msg::Ack);
                }
                s.sound.clear();
            }
            Event::Ended(r) => {
                state.note = format!("{}: {r}", state.session.take().unwrap().shown.name);
            }
        }
        drop(state);
        self.media.notify_all();
        self.changed();
    }

    /// `note`: why, if it was not simply asked for.
    fn disconnect(&self, note: &str) {
        let mut state = self.lock();
        let Some(s) = state.session.take() else { return };
        state.note = if note.is_empty() { String::new() } else { format!("{}: {note}", s.shown.name) };
        drop(state);
        if let Some(t) = s.task {
            // Dropping the sender says goodbye. Before the answer there may be nobody listening for that yet.
            let wait = Duration::from_secs(if s.shown.accepted { 2 } else { 0 });
            self.rt.spawn(async move {
                tokio::time::sleep(wait).await;
                t.abort();
            });
        }
        self.media.notify_all();
        self.changed();
    }

    /// Takes something out of the session, waiting for it if necessary. `Err`: the session is over.
    fn take<T>(&self, id: u64, ms: jint, get: impl Fn(&mut Session) -> Option<T>) -> Result<Option<T>, ()> {
        let mut s = self.lock();
        let end = Instant::now() + Duration::from_millis(ms.max(0) as u64);
        loop {
            if let Some(v) = get(s.session(id).ok_or(())?) {
                return Ok(Some(v));
            }
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Ok(None);
            }
            s = self.media.wait_timeout(s, left).unwrap_or_else(|e| e.into_inner()).0;
        }
    }
}

/// Returns an error message, or null.
#[unsafe(no_mangle)]
pub extern "system" fn Java_app_twinmanager_server_Core_nInit(mut env: JNIEnv, _: JClass, context: JObject, dir: JString, name: JString) -> jstring {
    if CORE.get().is_some() {
        return std::ptr::null_mut();
    }
    let (dir, name) = (text(&mut env, &dir), text(&mut env, &name));
    let r = (|| {
        // Lets the network code ask Android for its DNS servers. The reference is kept forever.
        let ctx = std::mem::ManuallyDrop::new(env.new_global_ref(&context)?);
        let vm = env.get_java_vm()?.get_java_vm_pointer();
        unsafe { ndk_context::initialize_android_context(vm.cast(), ctx.as_obj().as_raw().cast()) };
        let rt = Runtime::new()?;
        let viewer = Viewer::new(Path::new(&dir), &name, true)?;
        let version = Arc::new(watch::channel(0).0);
        let v = version.clone();
        let updates = Updater::new(rt.handle().clone(), Path::new(&dir), Some(update::ANDROID_SERVER), move || v.send_modify(|v| *v += 1));
        let changes = Mutex::new(version.subscribe());
        let _ = CORE.set(Core { rt, viewer, updates, state: Mutex::default(), media: Condvar::new(), version, changes });
        anyhow::Ok(())
    })();
    match r {
        Ok(()) => std::ptr::null_mut(),
        Err(e) => string(&env, &e.to_string()),
    }
}

/// Everything the app shows, as JSON.
#[unsafe(no_mangle)]
pub extern "system" fn Java_app_twinmanager_server_Core_nState(env: JNIEnv, _: JClass) -> jstring {
    let Some(c) = CORE.get() else { return std::ptr::null_mut() };
    let devices: Vec<_> = c.viewer.devices().into_iter().map(|d| serde_json::json!({ "key": d.key, "name": d.name })).collect();
    let s = c.lock();
    let j = serde_json::json!({
        "devices": devices, "name": c.viewer.name(), "alias": c.viewer.alias(), "note": s.note, "pairing": s.pairing,
        "session": s.session.as_ref().map(|s| &s.shown), "update": c.updates.state(),
    });
    drop(s);
    string(&env, &j.to_string())
}

/// Blocks until something changed or the time is up.
#[unsafe(no_mangle)]
pub extern "system" fn Java_app_twinmanager_server_Core_nWait(_: JNIEnv, _: JClass, ms: jint) {
    let Some(c) = CORE.get() else { return };
    let mut rx = c.changes.lock().unwrap_or_else(|e| e.into_inner());
    let _ = c.rt.block_on(async { tokio::time::timeout(Duration::from_millis(ms as u64), rx.changed()).await });
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_app_twinmanager_server_Core_nDo(mut env: JNIEnv, _: JClass, what: JString, arg: JString) {
    let Some(c) = CORE.get() else { return };
    let (what, arg) = (text(&mut env, &what), text(&mut env, &arg));
    match what.as_str() {
        "pair" => c.pair(arg),
        "remove" => c.note(c.viewer.remove(&arg)),
        "alias" => c.note(c.viewer.set_alias(&arg)),
        "disconnect" => c.disconnect(&arg),
        "check" => c.updates.check_now(),
        "update" => c.updates.download(),
        "update_failed" => c.updates.failed(&arg),
        _ => {}
    }
}

/// `mask`: bit n set means that codec n is decoded in hardware.
#[unsafe(no_mangle)]
pub extern "system" fn Java_app_twinmanager_server_Core_nConnect(mut env: JNIEnv, _: JClass, key: JString, message: JString, mask: jint) {
    let Some(c) = CORE.get() else { return };
    let (key, message) = (text(&mut env, &key), text(&mut env, &message));
    c.connect(&key, message, (1..3).filter(|n| mask >> n & 1 == 1).filter_map(Codec::from_u8).collect());
}

/// Sends a [`Msg`] given as JSON. False: it could not be sent.
#[unsafe(no_mangle)]
pub extern "system" fn Java_app_twinmanager_server_Core_nSend(mut env: JNIEnv, _: JClass, session: jlong, msg: JString) -> jboolean {
    let Some(c) = CORE.get() else { return 0 };
    let Ok(m) = serde_json::from_str::<Msg>(&text(&mut env, &msg)) else { return 0 };
    let mut state = c.lock();
    let Some(s) = state.session(session as u64) else { return 0 };
    let asking = matches!(m, Msg::RequestControl { .. });
    if matches!(m, Msg::Input { e: InputEvent::Move { .. } }) && s.tx.capacity() < RESERVE {
        return 0;
    }
    let ok = s.tx.try_send(m).is_ok();
    if asking && ok {
        s.shown.asked = true;
        s.shown.note.clear();
        drop(state);
        c.changed();
    }
    ok as jboolean
}

/// The next picture, empty if there was none in time, or null once the session is over.
/// Fills `out` with key, codec, width, height.
#[unsafe(no_mangle)]
pub extern "system" fn Java_app_twinmanager_server_Core_nVideo(env: JNIEnv, _: JClass, session: jlong, ms: jint, out: JIntArray) -> jbyteArray {
    let Some(Ok(f)) = CORE.get().map(|c| c.take(session as u64, ms, |s| s.frames.pop_front())) else { return std::ptr::null_mut() };
    if let Some(f) = &f {
        let _ = env.set_int_array_region(&out, 0, &[f.key as jint, f.codec as jint, f.width as jint, f.height as jint]);
    }
    env.byte_array_from_slice(f.as_ref().map_or(&[], |f| &f.data)).map_or(std::ptr::null_mut(), |a| a.into_raw())
}

/// The next piece of sound, like [`Java_app_twinmanager_server_Core_nVideo`].
#[unsafe(no_mangle)]
pub extern "system" fn Java_app_twinmanager_server_Core_nSound(env: JNIEnv, _: JClass, session: jlong, ms: jint) -> jshortArray {
    let Some(Ok(p)) = CORE.get().map(|c| c.take(session as u64, ms, |s| s.sound.pop_front())) else { return std::ptr::null_mut() };
    let p = p.unwrap_or_default();
    let r = env.new_short_array(p.len() as i32).and_then(|a| env.set_short_array_region(&a, 0, &p).map(|_| a));
    r.map_or(std::ptr::null_mut(), |a| a.into_raw())
}
