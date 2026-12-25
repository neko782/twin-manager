//! The device being shared. Every permission check happens here, against local state, so the
//! switches take effect immediately whatever the network or the viewer is doing.
use crate::{clean_message, clean_name, proto::*, rate::Rate, shell, sound, secure::{self, Intro, PairCode}, store::{Device, Store}, tunnel::{self, Relay}};
use anyhow::{Result, bail, ensure};
use iroh::{Endpoint, EndpointAddr, endpoint::{Connection, ConnectionError}};
use serde::Serialize;
use std::{
    collections::{HashMap, VecDeque},
    path::{Path, PathBuf},
    sync::{Arc, Condvar, Mutex, MutexGuard},
    time::{Duration, Instant},
};
use tokio::sync::{Semaphore, mpsc, oneshot, watch};
use tokio_util::task::AbortOnDropHandle;

const PAIR_TTL: Duration = Duration::from_secs(10 * 60);
const PROMPT_TTL: Duration = Duration::from_secs(45);
/// After a "no" the same device cannot ask again for this long, so prompts cannot be used to nag.
const COOLDOWN: Duration = Duration::from_secs(30);
/// After somebody used the device's own mouse or screen, remote input is ignored for this long.
/// Between two camera pictures.
const CAMERA_GAP: Duration = Duration::from_millis(80);
const LOCAL: Duration = Duration::from_millis(500);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Ask {
    Pair,
    View,
    Control,
    Microphone,
    Camera,
    Shell,
}

impl From<Extra> for Ask {
    fn from(x: Extra) -> Self {
        match x {
            Extra::Microphone => Ask::Microphone,
            Extra::Camera => Ask::Camera,
            Extra::Shell => Ask::Shell,
        }
    }
}

impl Ask {
    /// `sound`: it would be shared as well.
    pub fn title(self, sound: bool) -> &'static str {
        match self {
            Ask::View if sound => "Share your screen and sound?",
            Ask::Pair => "Pair this device?",
            Ask::View => "Share your screen?",
            Ask::Control => "Allow control?",
            Ask::Microphone => "Share your microphone?",
            Ask::Camera => "Share your camera?",
            Ask::Shell => "Allow commands?",
        }
    }
    /// `message` is what the other person typed. The title and buttons always say what is really asked.
    pub fn text(self, peer: &str, number: &str, message: &str, sound: bool) -> String {
        match self {
            Ask::View | Ask::Control | Ask::Microphone | Ask::Camera | Ask::Shell if !message.is_empty() => format!("\"{peer}\" says: {message}"),
            // Without a number: another device vouches, and `message` is its name.
            Ask::Pair if number.is_empty() => format!("\"{peer}\" was added by \"{message}\", which is paired with this device. Only pair if you know about this."),
            Ask::Pair => format!("\"{peer}\" used your pairing code. Only pair if its screen shows this same number:\n\n{number}"),
            Ask::View if sound => format!("\"{peer}\" wants to see everything on your screen and hear what this device plays. You can pause or stop at any time."),
            Ask::View => format!("\"{peer}\" wants to see everything on your screen. You can pause or stop at any time."),
            Ask::Control => format!("\"{peer}\" wants to use this device: tap, click and type. You can take control back at any time."),
            Ask::Microphone => format!("\"{peer}\" wants to hear your microphone: you and everything around this device. You can stop at any time."),
            Ask::Camera => format!("\"{peer}\" wants to see your camera: you and everything around this device. You can stop at any time."),
            Ask::Shell => format!("\"{peer}\" wants to run commands on this device. Commands can read, change and delete your files. You can stop at any time."),
        }
    }
    pub fn yes(self) -> &'static str {
        match self {
            Ask::Pair => "Pair",
            Ask::View => "Share screen",
            Ask::Control => "Allow control",
            Ask::Microphone => "Share microphone",
            Ask::Camera => "Share camera",
            Ask::Shell => "Allow commands",
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Prompt {
    pub id: u64,
    pub ask: Ask,
    pub peer: String,
    pub title: String,
    pub text: String,
    pub yes: String,
    pub seconds_left: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct Live {
    pub id: u64,
    pub peer: String,
    pub control: bool,
    pub paused: bool,
    /// Sound is being shared too.
    pub sound: bool,
    /// In use now.
    pub extras: Vec<Extra>,
    /// The same as text: "microphone and camera". Empty: nothing.
    pub uses: String,
    /// The last command that was run, shortened.
    pub command: String,
}

/// What the capture code should do right now.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Plan {
    /// Capture a picture now. Otherwise the link is behind or sharing is paused.
    pub ready: bool,
    pub paused: bool,
    /// The next picture must be self-contained.
    pub key: bool,
    pub codec: Codec,
    pub bps: u32,
    /// Picture size relative to full.
    pub percent: u32,
    pub fps: u32,
}

/// Everything a user interface needs to draw.
#[derive(Debug, Clone, Serialize)]
pub struct Status {
    pub enabled: bool,
    pub online: bool,
    pub allow_control: bool,
    /// Whether the app opens with the system. Acting on it is up to the app.
    pub autostart: bool,
    pub share_sound: bool,
    /// What may be asked for besides control. Not everything has to exist on this device.
    pub allowed_extras: Vec<Extra>,
    /// Requests to watch and control are accepted without asking.
    pub auto_accept: bool,
    /// Restarts of the device that `auto_accept` still survives.
    pub auto_accept_restarts: u8,
    pub pairing_code: Option<String>,
    pub pairing_seconds: u64,
    pub prompt: Option<Prompt>,
    pub live: Option<Live>,
    pub devices: Vec<Device>,
    pub message: String,
}

struct Pending {
    id: u64,
    ask: Ask,
    peer: String,
    /// To compare while pairing.
    number: String,
    /// Typed by the other person, cleaned. Empty: the usual sentence.
    message: String,
    sound: bool,
    until: Instant,
    answer: Option<oneshot::Sender<bool>>,
}

struct Session {
    id: u64,
    key: String,
    peer: String,
    control: bool,
    paused: bool,
    /// The viewer can play sound.
    audio: bool,
    sounds: mpsc::Sender<(u8, Vec<u8>)>,
    extras: Vec<Extra>,
    /// Not more than one picture is under way.
    camera: mpsc::Sender<Vec<u8>>,
    camera_busy: bool,
    camera_last: Option<Instant>,
    command: String,
    running: Option<AbortOnDropHandle<()>>,
    folder: PathBuf,
    rate: Rate,
    /// Usable on both ends, smallest pictures first.
    codecs: Vec<Codec>,
    /// Send nothing until the next self-contained frame.
    need_key: bool,
    want_key: bool,
    frames: mpsc::UnboundedSender<Frame>,
}

struct State {
    store: Store,
    enabled: bool,
    online: bool,
    pairing: Option<(PairCode, Instant)>,
    prompt: Option<Pending>,
    session: Option<Session>,
    input: VecDeque<InputEvent>,
    refused: HashMap<(String, u8), Instant>,
    message: String,
    next_id: u64,
    endpoint: Option<Endpoint>,
    encoders: Vec<Codec>,
    /// Which start of the system this is.
    boot: String,
    /// Until then the person at the device has it to themselves.
    local_until: Option<Instant>,
    can_control: bool,
    /// What this device has.
    can: Vec<Extra>,
}

pub struct Host {
    dir: PathBuf,
    name: String,
    android: bool,
    online: bool,
    rt: tokio::runtime::Handle,
    state: Mutex<State>,
    /// The session it belongs to. Separate, so that encoding holds nothing up.
    sound: Mutex<HashMap<u8, (u64, sound::Encoder)>>,
    cv: Condvar,
    version: watch::Sender<u64>,
    run: watch::Sender<u64>,
}

type S<'a> = MutexGuard<'a, State>;

impl Host {
    /// Starts switched off. `online` false limits it to local addresses (tests). `boot` is any text that
    /// stays the same until the system restarts, or empty if unknown; accepting automatically depends on it.
    pub fn new(rt: tokio::runtime::Handle, dir: &Path, name: &str, android: bool, online: bool, boot: &str) -> Result<Arc<Self>> {
        let mut store = Store::open(dir)?;
        let message = store.count_restart(boot).err().map(|e| format!("Could not save: {e}")).unwrap_or_default();
        Ok(Arc::new(Self {
            dir: dir.into(),
            name: clean_name(name),
            android,
            online,
            rt,
            state: Mutex::new(State {
                store,
                enabled: false,
                online: false,
                pairing: None,
                prompt: None,
                session: None,
                input: VecDeque::new(),
                refused: HashMap::new(),
                message,
                next_id: 1,
                endpoint: None,
                encoders: vec![],
                boot: boot.into(),
                local_until: None,
                can_control: true,
                can: vec![],
            }),
            sound: Mutex::default(),
            cv: Condvar::new(),
            version: watch::channel(0).0,
            run: watch::channel(0).0,
        }))
    }

    fn lock(&self) -> S<'_> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
    /// Wakes everyone who waits for something new to show.
    pub fn changed(&self) {
        self.version.send_modify(|v| *v += 1);
        self.cv.notify_all();
    }
    pub fn subscribe(&self) -> watch::Receiver<u64> {
        self.version.subscribe()
    }

    pub fn status(&self) -> Status {
        let s = self.lock();
        let left = |t: Instant| t.saturating_duration_since(Instant::now()).as_secs();
        Status {
            enabled: s.enabled,
            online: s.online,
            allow_control: s.store.allow_control(),
            autostart: s.store.autostart(),
            share_sound: s.store.sound(),
            allowed_extras: s.store.extras().to_vec(),
            auto_accept: s.store.auto_accept().is_some(),
            auto_accept_restarts: s.store.auto_accept().unwrap_or(0),
            pairing_code: s.pairing.as_ref().filter(|p| left(p.1) > 0).map(|p| p.0.encode()),
            pairing_seconds: s.pairing.as_ref().map_or(0, |p| left(p.1)),
            prompt: s.prompt.as_ref().map(|p| Prompt {
                id: p.id,
                ask: p.ask,
                peer: p.peer.clone(),
                title: p.ask.title(p.sound).into(),
                text: if self.android && p.ask == Ask::Shell && p.message.is_empty() {
                    format!("\"{}\" wants to run commands on this device. They can do what this app can, including changing its own settings. You can stop at any time.", p.peer)
                } else {
                    p.ask.text(&p.peer, &p.number, &p.message, p.sound)
                },
                yes: p.ask.yes().into(),
                seconds_left: left(p.until),
            }),
            live: s.session.as_ref().map(|x| Live {
                id: x.id, peer: x.peer.clone(), control: x.control, paused: x.paused, sound: x.audio && s.store.sound(),
                extras: x.extras.clone(), uses: uses(&x.extras), command: x.command.clone(),
            }),
            devices: s.store.devices().to_vec(),
            message: s.message.clone(),
        }
    }

    // ---- switches ----

    /// The main switch. Off ends everything and stops listening.
    pub fn set_enabled(self: &Arc<Self>, on: bool) {
        let mut s = self.lock();
        if s.enabled == on {
            return;
        }
        s.enabled = on;
        s.message.clear();
        if !on {
            Self::end(&mut s, "Sharing was turned off");
            s.prompt = None;
            s.pairing = None;
            s.online = false;
            s.endpoint = None;
        }
        let run = { self.run.send_modify(|v| *v += 1); *self.run.borrow() };
        drop(s);
        self.changed();
        if on {
            let h = self.clone();
            self.rt.spawn(async move {
                if let Err(e) = h.clone().serve(run).await {
                    let mut s = h.lock();
                    if *h.run.borrow() == run {
                        s.enabled = false;
                        s.online = false;
                        s.message = format!("Could not start: {e}");
                    }
                    drop(s);
                    h.changed();
                }
            });
        }
    }

    /// Ends the current session but keeps listening.
    /// It also stops accepting automatically, or the other side would be back a moment later.
    pub fn stop(&self) {
        let mut s = self.lock();
        if s.session.is_some() {
            Self::ask_again(&mut s);
        }
        Self::end(&mut s, "You stopped sharing");
        s.prompt = None;
        drop(s);
        self.changed();
    }
    /// Like [`stop`](Self::stop), but explains why.
    pub fn fail(&self, why: &str) {
        let mut s = self.lock();
        Self::end(&mut s, why);
        drop(s);
        self.changed();
    }

    pub fn set_paused(&self, on: bool) {
        let mut s = self.lock();
        if let Some(x) = &mut s.session {
            x.paused = on;
            x.need_key = true;
            x.want_key = true;
            x.running = None;
        }
        Self::release_input(&mut s);
        drop(s);
        self.changed();
    }

    /// The person at the device takes control back. From then on, they are asked again.
    pub fn revoke_control(&self) {
        let mut s = self.lock();
        if s.session.as_ref().is_some_and(|x| x.control) {
            Self::ask_again(&mut s);
        }
        drop(s);
        self.end_control();
    }

    fn end_control(&self) {
        let mut s = self.lock();
        if let Some(x) = &mut s.session {
            x.control = false;
        }
        Self::release_input(&mut s);
        if s.prompt.as_ref().is_some_and(|p| p.ask == Ask::Control) {
            s.prompt = None;
        }
        drop(s);
        self.changed();
    }

    pub fn set_allow_control(&self, on: bool) {
        let mut s = self.lock();
        if let Err(e) = s.store.set_allow_control(on) {
            s.message = format!("Could not save: {e}");
        }
        drop(s);
        if on { self.changed() } else { self.revoke_control() }
    }

    /// What this device can offer. Nothing, until the platform's code says so.
    pub fn set_extras(&self, can: &[Extra]) {
        self.lock().can = can.to_vec();
        self.changed();
    }
    /// Whether paired devices may ask for it at all.
    pub fn allow_extra(&self, x: Extra, on: bool) {
        let mut s = self.lock();
        if let Err(e) = s.store.set_extra(x, on) {
            s.message = format!("Could not save: {e}");
        }
        drop(s);
        if on { self.changed() } else { self.revoke(x) }
    }
    /// The person at the device ends it. From then on, they are asked again.
    pub fn revoke(&self, x: Extra) {
        let mut s = self.lock();
        if s.session.as_ref().is_some_and(|l| l.extras.contains(&x)) {
            Self::ask_again(&mut s);
        }
        drop(s);
        self.end_extra(x);
    }
    /// Takes back everything except watching.
    pub fn revoke_all(&self) {
        self.revoke_control();
        Extra::ALL.into_iter().for_each(|x| self.revoke(x));
    }
    /// It could not be used after all.
    pub fn extra_failed(&self, session: u64, x: Extra, why: &str) {
        if self.lock().session.as_ref().is_none_or(|l| l.id != session || !l.extras.contains(&x)) {
            return;
        }
        self.lock().message = why.into();
        self.end_extra(x);
    }
    fn end_extra(&self, x: Extra) {
        let mut s = self.lock();
        if let Some(l) = &mut s.session {
            l.extras.retain(|e| *e != x);
            if x == Extra::Shell {
                l.running = None;
                l.command.clear();
            }
        }
        if s.prompt.as_ref().is_some_and(|p| p.ask == x.into()) {
            s.prompt = None;
        }
        drop(s);
        self.changed();
    }
    fn offers(s: &State) -> Vec<Extra> {
        Extra::ALL.into_iter().filter(|x| s.can.contains(x) && s.store.extras().contains(x)).collect()
    }

    fn ask_again(s: &mut State) {
        if s.store.auto_accept().is_some() && let Err(e) = s.store.set_auto_accept(None) {
            s.message = format!("Could not save: {e}");
        }
    }

    /// Accepts requests to watch and control without asking. Pairing always asks. As a safety measure it
    /// survives a single restart of the device and is off after the next one.
    pub fn set_auto_accept(&self, on: bool) {
        let mut s = self.lock();
        let boot = s.boot.clone();
        if on && boot.is_empty() {
            s.message = "Not possible here: restarts cannot be counted".into();
        } else if let Err(e) = s.store.set_auto_accept(on.then_some(&boot)) {
            s.message = format!("Could not save: {e}");
        }
        drop(s);
        self.changed();
    }

    /// False while the device lacks a permission it needs to be controlled. Requests are then never accepted
    /// automatically, because the prompt says what to do about it.
    pub fn set_can_control(&self, on: bool) {
        self.lock().can_control = on;
    }

    pub fn set_share_sound(&self, on: bool) {
        let mut s = self.lock();
        if let Err(e) = s.store.set_sound(on) {
            s.message = format!("Could not save: {e}");
        }
        drop(s);
        self.changed();
    }

    pub fn set_autostart(&self, on: bool) {
        let mut s = self.lock();
        if let Err(e) = s.store.set_autostart(on) {
            s.message = format!("Could not save: {e}");
        }
        drop(s);
        self.changed();
    }

    pub fn answer(&self, prompt: u64, yes: bool) {
        let mut s = self.lock();
        if s.prompt.as_ref().is_some_and(|p| p.id == prompt)
            && let Some(mut p) = s.prompt.take()
            && let Some(tx) = p.answer.take()
        {
            let _ = tx.send(yes);
        }
        drop(s);
        self.changed();
    }

    pub fn start_pairing(&self) {
        let mut s = self.lock();
        match s.endpoint.as_ref().map(|e| PairCode::new(e.id())) {
            Some(Ok(c)) => s.pairing = Some((c, Instant::now() + PAIR_TTL)),
            Some(Err(e)) => s.message = e.to_string(),
            None => s.message = "Turn sharing on first".into(),
        }
        drop(s);
        self.changed();
    }
    pub fn cancel_pairing(&self) {
        self.lock().pairing = None;
        self.changed();
    }
    pub fn remove_device(&self, key: &str) {
        let mut s = self.lock();
        if s.session.as_ref().is_some_and(|x| x.key == key) {
            Self::end(&mut s, "This device was removed");
        }
        if let Err(e) = s.store.remove(key) {
            s.message = format!("Could not save: {e}");
        }
        drop(s);
        self.changed();
    }

    fn release_input(s: &mut State) {
        s.input.clear();
        s.input.push_back(InputEvent::ReleaseAll);
    }
    fn end(s: &mut State, why: &str) {
        if s.session.take().is_some() {
            s.message = why.into();
            Self::release_input(s);
            if s.prompt.as_ref().is_some_and(|p| !matches!(p.ask, Ask::Pair | Ask::View)) {
                s.prompt = None;
            }
        }
    }

    // ---- used by the platform's capture and input code ----

    /// Codecs, besides H.264, that this device encodes in hardware.
    pub fn set_encoders(&self, c: Vec<Codec>) {
        self.lock().encoders = c;
    }

    /// Asks what to do next, waiting up to `wait` while there is nothing to capture.
    /// None: this session is over.
    pub fn plan(&self, session: u64, wait: Duration) -> Option<Plan> {
        let until = Instant::now() + wait;
        let mut s = self.lock();
        loop {
            let now = Instant::now();
            let x = s.session.as_mut().filter(|x| x.id == session)?;
            let ready = !x.paused && x.rate.ready(now);
            if ready || now >= until {
                let t = x.rate.target();
                let key = ready && std::mem::take(&mut x.want_key);
                return Some(Plan { ready, paused: x.paused, key, codec: x.codecs[0], bps: t.bps, percent: t.percent, fps: t.fps });
            }
            // Short steps: readiness also depends on time alone.
            let step = (until - now).min(Duration::from_millis(20));
            s = self.cv.wait_timeout(s, step).unwrap_or_else(|e| e.into_inner()).0;
        }
    }

    /// Hands over an encoded frame. Never blocks. False: this session is over.
    pub fn push_frame(&self, session: u64, f: Frame) -> bool {
        let mut s = self.lock();
        let Some(x) = s.session.as_mut().filter(|x| x.id == session) else { return false };
        if x.paused || f.codec != x.codecs[0] {
            return true;
        }
        if x.need_key && !f.key {
            x.want_key = true;
            return true;
        }
        x.need_key = false;
        x.rate.sent(Instant::now(), f.data.len());
        x.frames.send(f).is_ok()
    }

    /// Whether sound should be captured now. Cheap enough to ask often.
    pub fn wants_sound(&self, session: u64) -> bool {
        let s = self.lock();
        s.store.sound() && s.session.as_ref().is_some_and(|x| x.id == session && !x.paused && x.audio)
    }
    /// Whether the microphone or camera is to be on now.
    pub fn wants(&self, session: u64, x: Extra) -> bool {
        self.lock().session.as_ref().is_some_and(|l| l.id == session && !l.paused && l.extras.contains(&x))
    }
    /// The camera is on and the last picture has arrived.
    pub fn camera_ready(&self, session: u64) -> bool {
        self.lock().session.as_ref().is_some_and(|l| {
            l.id == session && !l.paused && l.extras.contains(&Extra::Camera) && !l.camera_busy && l.camera_last.is_none_or(|t| t.elapsed() > CAMERA_GAP)
        })
    }
    /// Hands over a JPEG picture. False: the camera is not wanted (any more).
    pub fn push_camera(&self, session: u64, jpeg: Vec<u8>) -> bool {
        if !self.wants(session, Extra::Camera) {
            return false;
        }
        if self.camera_ready(session) && jpeg.len() < VIEWER_LIMIT && let Some(l) = &mut self.lock().session {
            l.camera_busy = l.camera.try_send(jpeg).is_ok();
            l.camera_last = Some(Instant::now());
        }
        true
    }
    /// Like [`Self::push_sound`], for the microphone.
    pub fn push_microphone(&self, session: u64, pcm: &[i16]) -> bool {
        self.push(session, pcm, MICROPHONE)
    }

    /// Hands over captured sound: 48 kHz, 16 bit, stereo, interleaved, any amount. Never blocks on the
    /// network. False: do not capture (any more).
    pub fn push_sound(&self, session: u64, pcm: &[i16]) -> bool {
        self.push(session, pcm, AUDIO)
    }
    fn push(&self, session: u64, pcm: &[i16], kind: u8) -> bool {
        let wanted = || if kind == AUDIO { self.wants_sound(session) } else { self.wants(session, Extra::Microphone) };
        // A small share of the link; the picture needs the rest.
        let bps = match &self.lock().session {
            Some(x) if x.id == session => (x.rate.target().bps / 8).clamp(16_000, 96_000),
            _ => return false,
        };
        if !wanted() {
            return false;
        }
        let mut all = self.sound.lock().unwrap_or_else(|e| e.into_inner());
        if all.get(&kind).is_none_or(|(id, _)| *id != session) {
            let Ok(e) = sound::Encoder::new() else { return false };
            all.insert(kind, (session, e));
        }
        let Some(pieces) = all.get_mut(&kind).and_then(|(_, e)| e.encode(pcm, bps).ok()) else { return false };
        drop(all);
        // Paused in the meantime?
        if !wanted() {
            return false;
        }
        if let Some(x) = &self.lock().session {
            for p in pieces {
                // Full: the link is behind, and old sound is worth nothing.
                let _ = x.sounds.try_send((kind, p));
            }
        }
        true
    }

    /// The person at the device used its own mouse or touch screen: that always wins. Remote input is
    /// dropped for a moment, and whatever it held down is let go. Must not be called for injected input.
    pub fn local_input(&self) {
        let mut s = self.lock();
        if !s.session.as_ref().is_some_and(|x| x.control) {
            return;
        }
        let already = s.local_until.is_some_and(|t| t > Instant::now());
        s.local_until = Some(Instant::now() + LOCAL);
        if !already {
            Self::release_input(&mut s);
            drop(s);
            self.cv.notify_all();
        }
    }

    /// Stops using a codec that turned out not to work. False: nothing is left to try.
    pub fn codec_failed(&self, session: u64, c: Codec) -> bool {
        let mut s = self.lock();
        let Some(x) = s.session.as_mut().filter(|x| x.id == session) else { return false };
        if c == Codec::H264 {
            return false;
        }
        x.codecs.retain(|x| *x != c);
        x.rate.set_codec(x.codecs[0]);
        x.need_key = true;
        x.want_key = true;
        drop(s);
        self.cv.notify_all();
        true
    }

    /// Next input to perform. Permission is checked at the moment it is handed out.
    pub fn next_input(&self, wait: Duration) -> Option<InputEvent> {
        let mut s = self.lock();
        if s.input.is_empty() {
            s = self.cv.wait_timeout(s, wait).unwrap_or_else(|e| e.into_inner()).0;
        }
        while let Some(e) = s.input.pop_front() {
            let local = s.local_until.is_some_and(|t| t > Instant::now());
            if e == InputEvent::ReleaseAll || !local && s.session.as_ref().is_some_and(|x| x.control && !x.paused) {
                return Some(e);
            }
        }
        None
    }

    // ---- network ----

    /// Address for tests that run without discovery.
    pub fn address(&self) -> Option<EndpointAddr> {
        self.lock().endpoint.as_ref().map(|e| e.addr())
    }

    async fn serve(self: Arc<Self>, run: u64) -> Result<()> {
        let route = self.lock().store.route_key()?;
        let ep = secure::endpoint(route, self.online, true).await?;
        {
            let mut s = self.lock();
            if *self.run.borrow() != run {
                return Ok(());
            }
            s.endpoint = Some(ep.clone());
            s.online = !self.online;
        }
        self.changed();
        if self.online {
            let (h, ep) = (self.clone(), ep.clone());
            tokio::spawn(async move {
                ep.online().await;
                let mut s = h.lock();
                if *h.run.borrow() == run {
                    s.online = true;
                }
                drop(s);
                h.changed();
            });
        }
        let mut stop = self.run.subscribe();
        // Strangers can reach this point, so bound how many can be mid-handshake.
        let handshakes = Arc::new(Semaphore::new(8));
        loop {
            tokio::select! {
                _ = stop.wait_for(|v| *v != run) => break,
                inc = ep.accept() => {
                    let Some(inc) = inc else { break };
                    let Ok(permit) = handshakes.clone().try_acquire_owned() else { inc.refuse(); continue };
                    let h = self.clone();
                    tokio::spawn(async move {
                        let opened = tokio::time::timeout(Duration::from_secs(15), async {
                            let conn = inc.await?;
                            let identity = h.lock().store.identity_key()?;
                            let mut tls = secure::accept(&conn, &identity).await?;
                            let Msg::Hello { version, name } = read_msg(&mut tls).await? else { bail!("expected hello") };
                            let ask = read_msg(&mut tls).await?;
                            anyhow::Ok((conn, tls, version, clean_name(&name), ask))
                        }).await;
                        drop(permit);
                        if let Ok(Ok((conn, mut tls, version, name, ask))) = opened {
                            let r = if version != VERSION {
                                Err(anyhow::anyhow!("The two apps have different versions. Update both."))
                            } else {
                                h.client(&conn, &mut tls, name, ask, run).await
                            };
                            let reason = r.err().map_or("Finished".into(), |e| e.to_string());
                            let _ = tokio::time::timeout(Duration::from_secs(2), async {
                                let _ = write_msg(&mut tls, &Msg::Ended { reason }).await;
                                conn.closed().await;
                            }).await;
                            conn.close(0u32.into(), b"");
                        }
                    });
                }
            }
        }
        // Give a running session a moment to say goodbye; it can no longer send anything else.
        tokio::time::sleep(Duration::from_millis(300)).await;
        let _ = tokio::time::timeout(Duration::from_secs(3), ep.close()).await;
        Ok(())
    }

    async fn client(self: &Arc<Self>, conn: &Connection, tls: &mut secure::Stream, name: String, ask: Msg, run: u64) -> Result<()> {
        let key = secure::peer_key(tls)?;
        match ask {
            Msg::Pair { proof } => {
                let code = {
                    let mut s = self.lock();
                    let ok = s.pairing.as_ref().is_some_and(|(c, t)| *t > Instant::now() && c.verify(tls, false, &proof));
                    if !ok || *self.run.borrow() != run {
                        bail!("The pairing code is wrong or has expired");
                    }
                    s.pairing.take().unwrap().0 // single use
                };
                self.changed();
                let proof = code.prove(tls, true)?;
                write_msg(tls, &Msg::PairProof { proof }).await?;
                if !self.ask(Ask::Pair, &key, &name, &secure::compare_number(tls)?, "", false, conn.closed()).await? {
                    bail!("Pairing was declined");
                }
                {
                    let mut s = self.lock();
                    if *self.run.borrow() != run {
                        bail!("Sharing was turned off");
                    }
                    s.store.add(Device { key, address: String::new(), name: name.clone(), intro: None })?;
                    s.message = format!("Paired with {name}");
                }
                self.changed();
                write_msg(tls, &Msg::Paired { name: self.name.clone() }).await
            }
            Msg::Connect { codecs, relay, message, audio, intro, extras } => {
                if let Some(i) = intro && self.lock().store.find(&key).is_none() {
                    self.introduce(&i, &key, &name, conn, run).await?;
                }
                // The name saved at pairing always stays visible, so that a paired device cannot pose
                // as another one. `clean_name` allows no brackets, so this form cannot be faked.
                let name = match self.lock().store.find(&key) {
                    Some(d) if d.name == name => name,
                    Some(d) => format!("{name} ({})", d.name),
                    None => bail!("This device is not paired"),
                };
                if self.lock().session.is_some() {
                    bail!("Another device is already connected");
                }
                // Meanwhile, so that it costs no time after the answer.
                let tunnel = relay.map(|r| AbortOnDropHandle::new(tokio::spawn(self.clone().tunnel(r, key.clone()))));
                let sound = audio && self.lock().store.sound();
                if !self.ask(Ask::View, &key, &name, "", &message, sound, conn.closed()).await? {
                    bail!("The request was declined");
                }
                let mut old = None;
                if let Some(t) = tunnel && let Ok(Ok(new)) = t.await {
                    timed(write_msg(tls, &Msg::Switch)).await?;
                    // Kept open, or the viewer might lose the message.
                    old = Some(std::mem::replace(tls, new));
                }
                self.session(conn, tls, key, name, codecs, audio, extras, run, old.is_some()).await
            }
            _ => bail!("Unexpected request"),
        }
    }

    /// A viewer that is not paired comes with the word of one that is. This always asks, like pairing.
    async fn introduce(self: &Arc<Self>, i: &Intro, key: &str, name: &str, conn: &Connection, run: u64) -> Result<()> {
        let signer = i.signer(key);
        let known = |s: &State| signer.as_ref().and_then(|k| s.store.find(k)).filter(|_| !s.store.removed(key)).map(|d| d.name.clone());
        let Some(by) = known(&self.lock()) else { bail!("This device is not paired") };
        ensure!(!i.expired(), "Too much time has passed since this device was added. Add it again, or use a pairing code.");
        ensure!(self.lock().session.is_none(), "Another device is already connected");
        if !self.ask(Ask::Pair, key, name, "", &by, false, conn.closed()).await? {
            bail!("Pairing was declined");
        }
        let mut s = self.lock();
        // The one who vouched may have been removed meanwhile.
        if *self.run.borrow() != run || known(&s).is_none() {
            bail!("This device is not paired");
        }
        s.store.add(Device { key: key.into(), address: String::new(), name: name.into(), intro: None })?;
        s.message = format!("Paired with {name}");
        drop(s);
        self.changed();
        Ok(())
    }

    /// Reaches the same viewer through Cloudflare. It has to prove its identity again there.
    async fn tunnel(self: Arc<Self>, relay: Relay, key: String) -> Result<secure::Stream> {
        let identity = self.lock().store.identity_key()?;
        tokio::time::timeout(Duration::from_secs(20), async {
            let s = secure::accept_over(tunnel::dial_patiently(&relay, self.online).await?, &identity).await?;
            ensure!(secure::peer_key(&s)? == key, "someone else answered");
            Ok(s)
        }).await?
    }

    /// Shows a prompt and waits. No answer, a dropped connection or a switch turned off all mean no.
    #[allow(clippy::too_many_arguments)]
    async fn ask(self: &Arc<Self>, ask: Ask, key: &str, peer: &str, number: &str, message: &str, sound: bool, gone: impl Future) -> Result<bool> {
        let (tx, rx) = oneshot::channel();
        let slot = (key.to_string(), ask as u8);
        let id = {
            let mut s = self.lock();
            if !s.enabled {
                bail!("Sharing is off");
            }
            if s.store.auto_accept().is_some() && (ask == Ask::View || !matches!(ask, Ask::Pair | Ask::Control) || ask == Ask::Control && s.can_control) {
                return Ok(true);
            }
            s.refused.retain(|_, t| t.elapsed() < COOLDOWN);
            if s.refused.contains_key(&slot) {
                bail!("Declined a moment ago. Wait a little before asking again.");
            }
            if s.prompt.is_some() {
                bail!("Another request is waiting for an answer");
            }
            let id = s.next_id;
            s.next_id += 1;
            s.prompt = Some(Pending { id, ask, peer: peer.into(), number: number.into(), message: clean_message(message), sound, until: Instant::now() + PROMPT_TTL, answer: Some(tx) });
            id
        };
        self.changed();
        let (yes, answered) = tokio::select! {
            r = rx => (r == Ok(true), true),
            _ = tokio::time::sleep(PROMPT_TTL) => (false, true),
            _ = gone => (false, false),
        };
        let mut s = self.lock();
        if s.prompt.as_ref().is_some_and(|p| p.id == id) {
            s.prompt = None;
        }
        if !yes && answered {
            s.refused.insert(slot, Instant::now());
        }
        let ok = yes && s.enabled;
        drop(s);
        self.changed();
        Ok(ok)
    }

    #[allow(clippy::too_many_arguments)]
    async fn session(self: &Arc<Self>, conn: &Connection, tls: &mut secure::Stream, key: String, peer: String, theirs: Vec<Codec>, audio: bool, extras: bool, run: u64, tunneled: bool) -> Result<()> {
        let (tx, mut frames) = mpsc::unbounded_channel();
        // Up to half a second.
        let (sounds, mut sound) = mpsc::channel(25);
        let (camera, mut pictures) = mpsc::channel(1);
        let mut version = self.subscribe();
        let id = {
            let mut s = self.lock();
            // State may have moved on between the click and here.
            if *self.run.borrow() != run || s.store.find(&key).is_none() {
                bail!("Sharing was turned off");
            }
            if s.session.is_some() {
                bail!("Another device is already connected");
            }
            let id = s.next_id;
            s.next_id += 1;
            s.input.clear();
            s.message.clear();
            let mut codecs: Vec<Codec> = s.encoders.iter().copied().filter(|c| theirs.contains(c) && *c != Codec::H264).collect();
            codecs.push(Codec::H264);
            codecs.sort_by(|a, b| b.cmp(a));
            codecs.dedup();
            let mut rate = Rate::new(Instant::now());
            rate.set_codec(codecs[0]);
            s.session = Some(Session { id, key: key.clone(), peer: peer.clone(), control: false, paused: false, audio, sounds, extras: vec![], camera, camera_busy: false, camera_last: None, command: String::new(), running: None, folder: shell::home(&self.dir), rate, codecs, need_key: true, want_key: true, frames: tx });
            id
        };
        self.changed();
        let r = self.session_loop(conn, tls, id, &key, &peer, &mut frames, &mut sound, &mut pictures, &mut version, tunneled, extras).await;
        {
            let mut s = self.lock();
            if s.session.as_ref().is_some_and(|x| x.id == id) {
                Self::end(&mut s, &format!("{peer} disconnected"));
            }
        }
        self.changed();
        r
    }

    #[allow(clippy::too_many_arguments)]
    async fn session_loop(
        self: &Arc<Self>, conn: &Connection, tls: &mut secure::Stream, id: u64, key: &str, peer: &str,
        frames: &mut mpsc::UnboundedReceiver<Frame>, sound: &mut mpsc::Receiver<(u8, Vec<u8>)>, pictures: &mut mpsc::Receiver<Vec<u8>>,
        version: &mut watch::Receiver<u64>, tunneled: bool, extras: bool,
    ) -> Result<()> {
        let mut offers = Self::offers(&self.lock());
        write_msg(tls, &Msg::Accepted { name: self.name.clone(), android: self.android, offers: offers.clone() }).await?;
        let (mut r, mut w) = tokio::io::split(tls);
        let (reply_tx, mut reply) = mpsc::channel::<Msg>(16);
        // Separate from writing: acknowledgements and input must not wait behind a large frame.
        let reader = async {
            while let Ok(m) = tunnel::alive(tunneled, read_msg(&mut r)).await {
                self.message(m, id, key, peer, (!tunneled).then_some(conn), &reply_tx);
            }
        };
        let main = async {
            let (mut control, mut paused, mut in_use) = (false, false, vec![]);
            let mut ping = tokio::time::interval(tunnel::PING);
            ping.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                let now = self.lock().session.as_ref().filter(|x| x.id == id).map(|x| (x.control, x.paused, x.extras.clone()));
                let Some((c, p, e)) = now else { bail!("{}", self.lock().message) };
                if p != paused {
                    paused = p;
                    timed(write_msg(&mut w, &Msg::Paused { on: p })).await?;
                }
                if c != control {
                    control = c;
                    timed(write_msg(&mut w, &Msg::Control { on: c })).await?;
                }
                for what in Extra::ALL {
                    let on = e.contains(&what);
                    if on != in_use.contains(&what) {
                        timed(write_msg(&mut w, &Msg::Extra { what, on })).await?;
                    }
                }
                in_use = e;
                let o = Self::offers(&self.lock());
                if extras && o != offers {
                    offers = o;
                    timed(write_msg(&mut w, &Msg::Offers { what: offers.clone() })).await?;
                }
                tokio::select! {
                    biased;
                    _ = version.changed() => {}
                    Some(m) = reply.recv() => timed(write_msg(&mut w, &m)).await?,
                    Some((kind, a)) = sound.recv() => {
                        let ok = { let s = self.lock(); s.session.as_ref().is_some_and(|x| x.id == id && !x.paused && if kind == AUDIO { s.store.sound() } else { x.extras.contains(&Extra::Microphone) }) };
                        if ok {
                            timed(write_data(&mut w, kind, &a)).await?;
                        }
                    }
                    Some(j) = pictures.recv() => {
                        if self.wants(id, Extra::Camera) {
                            timed(write_data(&mut w, CAMERA, &j)).await?;
                        } else if let Some(x) = &mut self.lock().session && x.id == id {
                            x.camera_busy = false;
                        }
                    }
                    Some(f) = frames.recv() => {
                        // A frame queued just before a pause must not slip out after it.
                        let ok = self.lock().session.as_ref().is_some_and(|x| x.id == id && !x.paused);
                        if ok {
                            timed(write_frame(&mut w, &f)).await?;
                        } else if let Some(x) = &mut self.lock().session && x.id == id {
                            x.rate.unsent();
                            x.need_key = true;
                        }
                    }
                    _ = ping.tick(), if tunneled => timed(write_msg(&mut w, &Msg::Ping)).await?,
                }
            }
        };
        // The first connection only matters if the viewer hangs up on it; the tunnel can outlive it.
        let left = async {
            if !tunneled || !matches!(conn.closed().await, ConnectionError::ApplicationClosed(_)) {
                std::future::pending::<()>().await
            }
        };
        tokio::select! { r = main => r, _ = reader => Ok(()), _ = left => Ok(()) }
    }

    /// Ended from outside, by `running` being dropped, it still says so.
    fn run_command(self: Arc<Self>, session: u64, id: u64, command: String, dir: PathBuf, reply: mpsc::Sender<Msg>) -> impl Future<Output = ()> + Send {
        struct End(Option<(mpsc::Sender<Msg>, Msg)>);
        impl Drop for End {
            fn drop(&mut self) {
                if let Some((tx, m)) = self.0.take() {
                    // The channel can be full of output right now.
                    tokio::spawn(async move { let _ = tx.send(m).await; });
                }
            }
        }
        let end = End(Some((reply.clone(), Msg::Exit { id, code: None, dir: dir.display().to_string() })));
        // `end` exists even if this never gets to run.
        async move {
            let mut end = end;
            let (tx, mut rx) = mpsc::channel(4);
            let pass = async {
                while let Some(p) = rx.recv().await {
                    match p {
                        shell::Piece::Text(text) => { let _ = reply.send(Msg::Output { id, text }).await; }
                        shell::Piece::End { code, dir } => return Some((code, dir)),
                    }
                }
                None
            };
            let run = async {
                let r = shell::run(&command, &dir, &self.dir, &tx).await;
                drop(tx);
                r
            };
            let (r, done) = tokio::join!(run, pass);
            if let Err(e) = r {
                let _ = reply.send(Msg::Output { id, text: format!("{e:#}\n") }).await;
            }
            if let Some((code, dir)) = done {
                if let Some(x) = self.lock().session.as_mut().filter(|x| x.id == session) {
                    x.folder = dir.clone();
                }
                end.0 = Some((reply, Msg::Exit { id, code, dir: dir.display().to_string() }));
            }
        }
    }

    fn message(self: &Arc<Self>, m: Msg, id: u64, key: &str, peer: &str, conn: Option<&Connection>, reply: &mpsc::Sender<Msg>) {
        let mut s = self.lock();
        let offers = Self::offers(&s);
        let allow = s.store.allow_control();
        let Some(x) = s.session.as_mut().filter(|x| x.id == id) else { return };
        match m {
            Msg::Ack => {
                x.rate.acked(Instant::now());
                drop(s);
                self.cv.notify_all();
            }
            Msg::CodecFailed { codec } => {
                drop(s);
                self.codec_failed(id, codec);
            }
            Msg::Keyframe => {
                x.need_key = true;
                x.want_key = true;
            }
            Msg::Input { e } => {
                // ReleaseAll bypasses the permission check in `next_input`, so it must never come from outside.
                if x.control && !x.paused && e != InputEvent::ReleaseAll && s.input.len() < 1024 {
                    s.input.push_back(e);
                    drop(s);
                    self.cv.notify_all();
                }
            }
            Msg::ReleaseControl => {
                drop(s);
                self.end_control();
            }
            Msg::RequestControl { message } if !x.control => {
                if !allow {
                    let _ = reply.try_send(Msg::ControlDenied);
                    return;
                }
                let (h, key, peer, conn, reply) = (self.clone(), key.to_string(), peer.to_string(), conn.cloned(), reply.clone());
                tokio::spawn(async move {
                    let mut granted = false;
                    if h.ask(Ask::Control, &key, &peer, "", &message, false, gone(conn)).await.unwrap_or(false) {
                        let mut s = h.lock();
                        let allow = s.store.allow_control();
                        if let Some(x) = s.session.as_mut().filter(|x| x.id == id && allow) {
                            x.control = true;
                            s.input.clear();
                            granted = true;
                        }
                    }
                    if granted { h.changed() } else { let _ = reply.try_send(Msg::ControlDenied); }
                });
            }
            Msg::Request { what, message } if !x.extras.contains(&what) => {
                if !offers.contains(&what) {
                    let _ = reply.try_send(Msg::ExtraDenied { what });
                    return;
                }
                let (h, key, peer, conn, reply) = (self.clone(), key.to_string(), peer.to_string(), conn.cloned(), reply.clone());
                tokio::spawn(async move {
                    let mut granted = false;
                    if h.ask(what.into(), &key, &peer, "", &message, false, gone(conn)).await.unwrap_or(false) {
                        let mut s = h.lock();
                        let offered = Self::offers(&s).contains(&what);
                        if let Some(x) = s.session.as_mut().filter(|x| x.id == id && offered) {
                            x.extras.push(what);
                            x.camera_busy = false;
                            granted = true;
                        }
                    }
                    if granted { h.changed() } else { let _ = reply.try_send(Msg::ExtraDenied { what }); }
                });
            }
            Msg::Release { what } => {
                drop(s);
                self.end_extra(what);
            }
            Msg::CameraAck => x.camera_busy = false,
            Msg::Run { id: run, command } => {
                if !x.extras.contains(&Extra::Shell) || x.paused || x.running.as_ref().is_some_and(|r| !r.is_finished()) {
                    let _ = reply.try_send(Msg::Exit { id: run, code: None, dir: x.folder.display().to_string() });
                    return;
                }
                x.command = command.chars().map(|c| if c.is_control() { ' ' } else { c }).take(200).collect();
                let (h, reply, dir) = (self.clone(), reply.clone(), x.folder.clone());
                x.running = Some(AbortOnDropHandle::new(tokio::spawn(h.run_command(id, run, command, dir, reply))));
                drop(s);
                self.changed();
            }
            Msg::StopRun => x.running = None,
            _ => {}
        }
    }
}

/// Without a connection to watch, the end of the session takes the prompt away.
async fn gone(conn: Option<Connection>) {
    match conn {
        Some(c) => { c.closed().await; }
        None => std::future::pending().await,
    }
}

fn uses(x: &[Extra]) -> String {
    let n: Vec<_> = Extra::ALL.into_iter().filter(|e| x.contains(e)).map(Extra::name).collect();
    match n.split_last() {
        Some((last, rest)) if !rest.is_empty() => format!("{} and {last}", rest.join(", ")),
        _ => n.concat(),
    }
}

async fn timed<T>(f: impl Future<Output = Result<T>>) -> Result<T> {
    match tokio::time::timeout(Duration::from_secs(15), f).await {
        Ok(r) => r,
        Err(_) => bail!("The connection is too slow"),
    }
}
