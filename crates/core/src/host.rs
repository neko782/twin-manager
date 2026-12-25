//! The device being shared. Every permission check happens here, against local state, so the
//! switches take effect immediately whatever the network or the viewer is doing.
use crate::{clean_message, clean_name, proto::*, rate::Rate, secure::{self, PairCode}, store::{Device, Store}, tunnel::{self, Relay}};
use anyhow::{Result, bail, ensure};
use iroh::{Endpoint, EndpointAddr, endpoint::{Connection, ConnectionError}};
use serde::Serialize;
use std::{
    collections::{HashMap, VecDeque},
    path::Path,
    sync::{Arc, Condvar, Mutex, MutexGuard},
    time::{Duration, Instant},
};
use tokio::sync::{Semaphore, mpsc, oneshot, watch};
use tokio_util::task::AbortOnDropHandle;

const PAIR_TTL: Duration = Duration::from_secs(10 * 60);
const PROMPT_TTL: Duration = Duration::from_secs(45);
/// After a "no" the same device cannot ask again for this long, so prompts cannot be used to nag.
const COOLDOWN: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Ask {
    Pair,
    View,
    Control,
}

impl Ask {
    pub fn title(self) -> &'static str {
        match self {
            Ask::Pair => "Pair this device?",
            Ask::View => "Share your screen?",
            Ask::Control => "Allow control?",
        }
    }
    /// `message` is what the other person typed. The title and buttons always say what is really asked.
    pub fn text(self, peer: &str, number: &str, message: &str) -> String {
        match self {
            Ask::View | Ask::Control if !message.is_empty() => format!("\"{peer}\" says: {message}"),
            Ask::Pair => format!("\"{peer}\" used your pairing code. Only pair if its screen shows this same number:\n\n{number}"),
            Ask::View => format!("\"{peer}\" wants to see everything on your screen. You can pause or stop at any time."),
            Ask::Control => format!("\"{peer}\" wants to use this device: tap, click and type. You can take control back at any time."),
        }
    }
    pub fn yes(self) -> &'static str {
        match self {
            Ask::Pair => "Pair",
            Ask::View => "Share screen",
            Ask::Control => "Allow control",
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
    until: Instant,
    answer: Option<oneshot::Sender<bool>>,
}

struct Session {
    id: u64,
    key: String,
    peer: String,
    control: bool,
    paused: bool,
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
}

pub struct Host {
    name: String,
    android: bool,
    online: bool,
    rt: tokio::runtime::Handle,
    state: Mutex<State>,
    cv: Condvar,
    version: watch::Sender<u64>,
    run: watch::Sender<u64>,
}

type S<'a> = MutexGuard<'a, State>;

impl Host {
    /// Starts switched off. `online` false limits it to local addresses (tests).
    pub fn new(rt: tokio::runtime::Handle, dir: &Path, name: &str, android: bool, online: bool) -> Result<Arc<Self>> {
        Ok(Arc::new(Self {
            name: clean_name(name),
            android,
            online,
            rt,
            state: Mutex::new(State {
                store: Store::open(dir)?,
                enabled: false,
                online: false,
                pairing: None,
                prompt: None,
                session: None,
                input: VecDeque::new(),
                refused: HashMap::new(),
                message: String::new(),
                next_id: 1,
                endpoint: None,
                encoders: vec![],
            }),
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
            pairing_code: s.pairing.as_ref().filter(|p| left(p.1) > 0).map(|p| p.0.encode()),
            pairing_seconds: s.pairing.as_ref().map_or(0, |p| left(p.1)),
            prompt: s.prompt.as_ref().map(|p| Prompt {
                id: p.id,
                ask: p.ask,
                peer: p.peer.clone(),
                title: p.ask.title().into(),
                text: p.ask.text(&p.peer, &p.number, &p.message),
                yes: p.ask.yes().into(),
                seconds_left: left(p.until),
            }),
            live: s.session.as_ref().map(|x| Live { id: x.id, peer: x.peer.clone(), control: x.control, paused: x.paused }),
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
    pub fn stop(&self) {
        let mut s = self.lock();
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
        }
        Self::release_input(&mut s);
        drop(s);
        self.changed();
    }

    pub fn revoke_control(&self) {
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
            if s.prompt.as_ref().is_some_and(|p| p.ask == Ask::Control) {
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
            if e == InputEvent::ReleaseAll || s.session.as_ref().is_some_and(|x| x.control && !x.paused) {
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
                if !self.ask(Ask::Pair, &key, &name, &secure::compare_number(tls)?, "", conn.closed()).await? {
                    bail!("Pairing was declined");
                }
                {
                    let mut s = self.lock();
                    if *self.run.borrow() != run {
                        bail!("Sharing was turned off");
                    }
                    s.store.add(Device { key, address: String::new(), name: name.clone() })?;
                    s.message = format!("Paired with {name}");
                }
                self.changed();
                write_msg(tls, &Msg::Paired { name: self.name.clone() }).await
            }
            Msg::Connect { codecs, relay, message } => {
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
                if !self.ask(Ask::View, &key, &name, "", &message, conn.closed()).await? {
                    bail!("The request was declined");
                }
                let mut old = None;
                if let Some(t) = tunnel && let Ok(Ok(new)) = t.await {
                    timed(write_msg(tls, &Msg::Switch)).await?;
                    // Kept open, or the viewer might lose the message.
                    old = Some(std::mem::replace(tls, new));
                }
                self.session(conn, tls, key, name, codecs, run, old.is_some()).await
            }
            _ => bail!("Unexpected request"),
        }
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
    async fn ask(self: &Arc<Self>, ask: Ask, key: &str, peer: &str, number: &str, message: &str, gone: impl Future) -> Result<bool> {
        let (tx, rx) = oneshot::channel();
        let slot = (key.to_string(), ask as u8);
        let id = {
            let mut s = self.lock();
            if !s.enabled {
                bail!("Sharing is off");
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
            s.prompt = Some(Pending { id, ask, peer: peer.into(), number: number.into(), message: clean_message(message), until: Instant::now() + PROMPT_TTL, answer: Some(tx) });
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
    async fn session(self: &Arc<Self>, conn: &Connection, tls: &mut secure::Stream, key: String, peer: String, theirs: Vec<Codec>, run: u64, tunneled: bool) -> Result<()> {
        let (tx, mut frames) = mpsc::unbounded_channel();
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
            s.session = Some(Session { id, key: key.clone(), peer: peer.clone(), control: false, paused: false, rate, codecs, need_key: true, want_key: true, frames: tx });
            id
        };
        self.changed();
        let r = self.session_loop(conn, tls, id, &key, &peer, &mut frames, &mut version, tunneled).await;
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
        frames: &mut mpsc::UnboundedReceiver<Frame>, version: &mut watch::Receiver<u64>, tunneled: bool,
    ) -> Result<()> {
        write_msg(tls, &Msg::Accepted { name: self.name.clone(), android: self.android }).await?;
        let (mut r, mut w) = tokio::io::split(tls);
        let (denied_tx, mut denied) = mpsc::channel::<()>(4);
        // Separate from writing: acknowledgements and input must not wait behind a large frame.
        let reader = async {
            while let Ok(m) = tunnel::alive(tunneled, read_msg(&mut r)).await {
                self.message(m, id, key, peer, (!tunneled).then_some(conn), &denied_tx);
            }
        };
        let main = async {
            let (mut control, mut paused) = (false, false);
            let mut ping = tokio::time::interval(tunnel::PING);
            ping.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                let now = self.lock().session.as_ref().filter(|x| x.id == id).map(|x| (x.control, x.paused));
                let Some((c, p)) = now else { bail!("{}", self.lock().message) };
                if p != paused {
                    paused = p;
                    timed(write_msg(&mut w, &Msg::Paused { on: p })).await?;
                }
                if c != control {
                    control = c;
                    timed(write_msg(&mut w, &Msg::Control { on: c })).await?;
                }
                tokio::select! {
                    biased;
                    _ = version.changed() => {}
                    _ = denied.recv() => timed(write_msg(&mut w, &Msg::ControlDenied)).await?,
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

    fn message(self: &Arc<Self>, m: Msg, id: u64, key: &str, peer: &str, conn: Option<&Connection>, denied: &mpsc::Sender<()>) {
        let mut s = self.lock();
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
                self.revoke_control();
            }
            Msg::RequestControl { message } if !x.control => {
                if !allow {
                    let _ = denied.try_send(());
                    return;
                }
                let (h, key, peer, conn, denied) = (self.clone(), key.to_string(), peer.to_string(), conn.cloned(), denied.clone());
                tokio::spawn(async move {
                    let mut granted = false;
                    // Without a connection to watch, the end of the session takes the prompt away.
                    let gone = async {
                        match conn {
                            Some(c) => { c.closed().await; }
                            None => std::future::pending().await,
                        }
                    };
                    if h.ask(Ask::Control, &key, &peer, "", &message, gone).await.unwrap_or(false) {
                        let mut s = h.lock();
                        let allow = s.store.allow_control();
                        if let Some(x) = s.session.as_mut().filter(|x| x.id == id && allow) {
                            x.control = true;
                            s.input.clear();
                            granted = true;
                        }
                    }
                    if granted { h.changed() } else { let _ = denied.try_send(()); }
                });
            }
            _ => {}
        }
    }
}

async fn timed<T>(f: impl Future<Output = Result<T>>) -> Result<T> {
    match tokio::time::timeout(Duration::from_secs(15), f).await {
        Ok(r) => r,
        Err(_) => bail!("The connection is too slow"),
    }
}
