//! The device that watches.
use crate::{clean_name, proto::*, secure::{self, Intro, PairCode}, sound, store::{Device, Store}, tunnel::{self, Tunnel}};
use anyhow::{Context, Result, bail, ensure};
use iroh::{Endpoint, EndpointAddr, EndpointId};
use iroh::endpoint::Connection;
use std::{path::{Path, PathBuf}, sync::{Arc, Mutex}, time::Duration};
use tokio::{sync::{mpsc, oneshot}, task::JoinSet};
use tokio_util::task::AbortOnDropHandle;

#[derive(Debug)]
pub enum Event {
    /// `cloudflare`: through a tunnel; otherwise through iroh.
    Accepted { name: String, android: bool, cloudflare: bool, offers: Vec<Extra> },
    /// What can be asked for from now on.
    Offers(Vec<Extra>),
    Extra(Extra, bool),
    ExtraDenied(Extra),
    /// Like `Sound`, from the microphone.
    Microphone(Vec<i16>),
    /// JPEG.
    Camera(Vec<u8>),
    /// See [`Msg::Run`].
    Output { id: u64, text: String },
    Exit { id: u64, code: Option<i32>, dir: String },
    Control(bool),
    ControlDenied,
    Paused(bool),
    Video(Frame),
    /// 48 kHz, 16 bit, stereo, interleaved; about 20 ms.
    Sound(Vec<i16>),
    Ended(String),
}

/// What to show while another viewer is being added.
#[derive(Debug, Clone, PartialEq)]
pub enum Invite {
    /// To be entered in the other viewer.
    Code(String),
    /// It was. `number` must be the same on both screens.
    Compare { name: String, number: String },
}

/// For telling what [`Viewer::pair`] added.
pub fn names(d: &[Device]) -> String {
    d.iter().map(|d| d.name.as_str()).collect::<Vec<_>>().join(", ")
}

const INVITE_TTL: Duration = Duration::from_secs(10 * 60);
const ANSWER_TTL: Duration = Duration::from_secs(60);

pub struct Viewer {
    name: String,
    online: bool,
    /// Only an address, and nobody keeps it. A new one each time, so that several can run with the same identity.
    route: [u8; 32],
    dir: PathBuf,
    tunnel: Mutex<Option<Arc<Tunnel>>>,
    store: Mutex<Store>,
    endpoint: tokio::sync::OnceCell<Endpoint>,
}

impl Viewer {
    pub fn new(dir: &Path, name: &str, online: bool) -> Result<Arc<Self>> {
        let mut route = [0; 32];
        aws_lc_rs::rand::fill(&mut route)?;
        Ok(Arc::new(Self { name: clean_name(name), online, route, dir: dir.into(), tunnel: Mutex::default(), store: Mutex::new(Store::open(dir)?), endpoint: Default::default() }))
    }
    pub fn devices(&self) -> Vec<Device> {
        self.store.lock().unwrap().devices().to_vec()
    }
    /// Another process with the same identity may have paired something since.
    pub fn reload(&self) {
        let mut s = self.store.lock().unwrap();
        if let Ok(new) = Store::open(&self.dir) {
            *s = new;
        }
    }
    pub fn remove(&self, key: &str) -> Result<()> {
        self.store.lock().unwrap().remove(key)
    }

    /// This computer's own name, used while no alias is set.
    pub fn name(&self) -> &str {
        &self.name
    }
    pub fn alias(&self) -> String {
        self.store.lock().unwrap().alias().into()
    }
    /// The name others see from the next connection on. Empty goes back to [`Self::name`].
    pub fn set_alias(&self, alias: &str) -> Result<()> {
        let alias = if alias.trim().is_empty() { String::new() } else { clean_name(alias) };
        self.store.lock().unwrap().set_alias(alias)
    }

    /// Whether sessions should go through Cloudflare. Remembered, but [`Self::set_cloudflare`] has to start it.
    pub fn cloudflare(&self) -> bool {
        self.store.lock().unwrap().cloudflare()
    }
    /// A session that is already running keeps its tunnel.
    pub fn set_cloudflare(&self, rt: &tokio::runtime::Handle, on: bool, changed: impl Fn() + Send + Sync + 'static) -> Result<()> {
        let mut t = self.tunnel.lock().unwrap();
        *t = if on { Some(Arc::new(Tunnel::start(rt, &self.dir, self.online, changed)?)) } else { None };
        self.store.lock().unwrap().set_cloudflare(on)
    }
    pub fn tunnel(&self) -> Option<tunnel::State> {
        self.tunnel.lock().unwrap().as_ref().map(|t| t.state())
    }

    async fn endpoint(&self, route: [u8; 32]) -> Result<&Endpoint> {
        self.endpoint.get_or_try_init(|| secure::endpoint(route, self.online, false)).await
    }

    /// Address for tests that run without discovery.
    pub async fn address(&self) -> Result<EndpointAddr> {
        Ok(self.endpoint(self.route).await?.addr())
    }

    async fn open(&self, to: EndpointAddr) -> Result<(Connection, secure::Stream)> {
        let (route, identity, name) = {
            let s = self.store.lock().unwrap();
            (self.route, s.identity_key()?, if s.alias().is_empty() { self.name.clone() } else { s.alias().into() })
        };
        let ep = self.endpoint(route).await?;
        tokio::time::timeout(Duration::from_secs(30), async {
            let conn = ep.connect(to, secure::ALPN).await.context("Could not reach that device. Is sharing turned on there?")?;
            let mut tls = secure::dial(&conn, &identity).await.context("The secure connection failed")?;
            write_msg(&mut tls, &Msg::Hello { version: VERSION, name }).await?;
            Ok((conn, tls))
        })
        .await
        .context("Timed out. Is sharing turned on there?")?
    }

    /// `at` overrides discovery (tests). Waits for the other person to accept; `compare` gets the
    /// number that must be the same on both screens. The code can also be another viewer's, which then
    /// passes on its devices; only new ones are returned.
    pub async fn pair(&self, code: &str, at: Option<EndpointAddr>, compare: impl FnOnce(String) + Send) -> Result<Vec<Device>> {
        let code = PairCode::decode(code)?;
        let (conn, mut tls) = self.open(at.unwrap_or(code.address.into())).await?;
        let key = secure::peer_key(&tls)?;
        let proof = code.prove(&tls, false)?;
        write_msg(&mut tls, &Msg::Pair { proof }).await?;
        match read_msg(&mut tls).await? {
            Msg::PairProof { proof } => ensure!(code.verify(&tls, true, &proof), "The other device could not prove it made this code"),
            Msg::Ended { reason } => bail!(reason),
            _ => bail!("Unexpected reply"),
        }
        compare(secure::compare_number(&tls)?);
        let (devices, intro) = match read(&mut tls, INTRODUCED_LIMIT).await? {
            Packet::Msg(Msg::Paired { name }) => (vec![Device { key, address: code.address.to_string(), name, intro: None }], None),
            Packet::Msg(Msg::Introduced { devices, intro }) => (devices, Some(intro)),
            Packet::Msg(Msg::Ended { reason }) => bail!(reason),
            _ => bail!("Unexpected reply"),
        };
        conn.close(0u32.into(), b"");
        let mut s = self.store.lock().unwrap();
        let mut new = vec![];
        for d in devices {
            if intro.is_some() && (s.find(&d.key).is_some() || d.address.parse::<EndpointId>().is_err()) {
                continue;
            }
            let d = Device { name: clean_name(&d.name), intro: intro.clone(), ..d };
            s.add(d.clone())?;
            new.push(d);
        }
        ensure!(!new.is_empty(), "Everything paired there is paired here already");
        Ok(new)
    }

    /// Adds another viewer: it gets this one's devices, and each of them asks its owner once when the
    /// new one first connects. Runs until that worked or failed; drop it to give up. Returns the name.
    pub async fn invite(&self, show: impl Fn(Invite) + Send, answer: oneshot::Receiver<bool>) -> Result<String> {
        let (route, identity) = {
            let s = self.store.lock().unwrap();
            (self.route, s.identity_key()?)
        };
        // Those that do not know this one yet would not take its word.
        let devices: Vec<Device> = self.devices().into_iter().filter(|d| d.intro.is_none()).collect();
        ensure!(!devices.is_empty(), "There is no device to pass on yet");
        let ep = self.endpoint(route).await?;
        let code = PairCode::new(ep.id())?;
        // Nobody can connect to a viewer except now.
        struct Open<'a>(&'a Endpoint);
        impl Drop for Open<'_> {
            fn drop(&mut self) {
                self.0.set_alpns(vec![]);
            }
        }
        ep.set_alpns(vec![secure::ALPN.to_vec()]);
        let _open = Open(ep);
        show(Invite::Code(code.encode()));

        let mut callers = JoinSet::new();
        let end = tokio::time::sleep(INVITE_TTL);
        tokio::pin!(end);
        let (conn, mut tls, name) = loop {
            tokio::select! {
                _ = &mut end => bail!("The code has expired"),
                Some(r) = callers.join_next() => if let Ok(Ok(Ok(c))) = r { break c },
                inc = ep.accept() => {
                    let inc = inc.context("The connection was lost")?;
                    if callers.len() >= 8 {
                        inc.refuse();
                        continue;
                    }
                    let (code, identity) = (code.clone(), identity.clone());
                    callers.spawn(tokio::time::timeout(Duration::from_secs(15), async move {
                        let conn = inc.await?;
                        let mut tls = secure::accept(&conn, &identity).await?;
                        let Msg::Hello { version, name } = read_msg(&mut tls).await? else { bail!("expected hello") };
                        let ask = read_msg(&mut tls).await?;
                        let wrong = if version != VERSION {
                            Some("The two apps have different versions. Update both.")
                        } else if !matches!(&ask, Msg::Pair { proof } if code.verify(&tls, false, proof)) {
                            Some("The pairing code is wrong or has expired")
                        } else {
                            None
                        };
                        if let Some(reason) = wrong {
                            goodbye(&conn, &mut tls, &Msg::Ended { reason: reason.into() }).await;
                            bail!(reason);
                        }
                        let proof = code.prove(&tls, true)?;
                        write_msg(&mut tls, &Msg::PairProof { proof }).await?;
                        Ok((conn, tls, clean_name(&name)))
                    }));
                }
            }
        };
        // The code worked once, that was it.
        drop(callers);
        show(Invite::Compare { name: name.clone(), number: secure::compare_number(&tls)? });
        let yes = tokio::select! {
            r = tokio::time::timeout(ANSWER_TTL, answer) => matches!(r, Ok(Ok(true))),
            _ = conn.closed() => bail!("{name} is gone"),
        };
        if !yes {
            goodbye(&conn, &mut tls, &Msg::Ended { reason: "It was declined on the other device".into() }).await;
            bail!("{name} was not added");
        }
        let intro = Intro::new(&identity, &secure::peer_key(&tls)?)?;
        goodbye(&conn, &mut tls, &Msg::Introduced { devices, intro }).await;
        Ok(name)
    }

    /// Runs until the session ends. Every received frame must be answered with [`Msg::Ack`].
    /// `audio`: sound can be played; otherwise none is sent.
    /// `message` is shown to the other person instead of the usual sentence, unless it is empty.
    pub async fn watch(&self, device: &Device, codecs: Vec<Codec>, audio: bool, message: String, at: Option<EndpointAddr>, mut out: mpsc::Receiver<Msg>, on: impl Fn(Event) + Send) {
        let reason = match self.run(device, codecs, audio, message, at, &mut out, &on).await {
            Ok(r) => r,
            Err(e) => e.to_string(),
        };
        on(Event::Ended(reason));
    }

    async fn run(&self, device: &Device, codecs: Vec<Codec>, audio: bool, message: String, at: Option<EndpointAddr>, out: &mut mpsc::Receiver<Msg>, on: &(impl Fn(Event) + Send)) -> Result<String> {
        let to = match at {
            Some(a) => a,
            None => device.address.parse::<EndpointId>()?.into(),
        };
        // Before connecting: the other device does not wait for this.
        let tunnel = self.tunnel.lock().unwrap().clone();
        let expected = match &tunnel {
            Some(t) => t.expect().await,
            None => None,
        };
        let (conn, tls) = self.open(to).await?;
        let r = self.session(tls, device, codecs, audio, message, expected, out, on).await;
        conn.close(0u32.into(), b"");
        r
    }

    #[allow(clippy::too_many_arguments)]
    async fn session(
        &self, mut tls: secure::Stream, device: &Device, codecs: Vec<Codec>, audio: bool, message: String, expected: Option<tunnel::Expected>,
        out: &mut mpsc::Receiver<Msg>, on: &(impl Fn(Event) + Send),
    ) -> Result<String> {
        const LEFT: &str = "You disconnected";
        const LOST: &str = "The connection was lost";
        ensure!(secure::peer_key(&tls)? == device.key, "This is not the device you paired with. Nothing was sent.");
        let relay = expected.as_ref().map(|e| e.relay.clone());
        let identity = self.store.lock().unwrap().identity_key()?;
        let key = device.key.clone();
        let arriving = expected.map(|e| AbortOnDropHandle::new(tokio::spawn(async move {
            let s = secure::dial_over(e.arrive().await?, &identity).await?;
            ensure!(secure::peer_key(&s)? == key, "This is not the device you paired with. Nothing was sent.");
            anyhow::Ok(s)
        })));
        write_msg(&mut tls, &Msg::Connect { codecs, relay, message, audio, intro: device.intro.clone(), extras: true }).await?;
        // The UI drops its sender to disconnect.
        let mut first = Some(tokio::select! {
            m = read_msg(&mut tls) => m.context(LOST)?,
            _ = async { while out.recv().await.is_some() {} } => return Ok(LEFT.into()),
        });
        let cloudflare = first == Some(Msg::Switch);
        if cloudflare {
            first = None;
            let t = arriving.context("Unexpected reply")?;
            tls = tokio::time::timeout(Duration::from_secs(10), t).await.context(LOST)???;
        }
        let (mut r, mut w) = tokio::io::split(tls);
        let (mut ears, mut room) = (sound::Decoder::new().ok(), sound::Decoder::new().ok());
        let (seen, mut answers) = mpsc::channel(4);
        let read = async {
            loop {
                let p = match first.take() {
                    Some(m) => Packet::Msg(m),
                    None => tunnel::alive(cloudflare, read(&mut r, VIEWER_LIMIT)).await.context(LOST)?,
                };
                match p {
                    Packet::Video(f) => on(Event::Video(f)),
                    Packet::Audio(a) => {
                        if let Some(Ok(pcm)) = ears.as_mut().map(|e| e.decode(&a)) {
                            on(Event::Sound(pcm));
                        }
                    }
                    Packet::Microphone(a) => {
                        if let Some(Ok(pcm)) = room.as_mut().map(|e| e.decode(&a)) {
                            on(Event::Microphone(pcm));
                        }
                    }
                    Packet::Camera(j) => {
                        on(Event::Camera(j));
                        let _ = seen.try_send(Msg::CameraAck);
                    }
                    Packet::Msg(m) => match m {
                        Msg::Offers { what } => on(Event::Offers(what)),
                        Msg::Extra { what, on: o } => on(Event::Extra(what, o)),
                        Msg::ExtraDenied { what } => on(Event::ExtraDenied(what)),
                        Msg::Output { id, text } => on(Event::Output { id, text }),
                        Msg::Exit { id, code, dir } => on(Event::Exit { id, code, dir }),
                        Msg::Accepted { name, android, offers } => {
                            // At worst it is sent along once more.
                            let _ = self.store.lock().unwrap().introduced(&device.key);
                            on(Event::Accepted { name: clean_name(&name), android, cloudflare, offers })
                        }
                        Msg::Control { on: c } => on(Event::Control(c)),
                        Msg::ControlDenied => on(Event::ControlDenied),
                        Msg::Paused { on: p } => on(Event::Paused(p)),
                        Msg::Ended { reason } => return Ok(reason.chars().take(200).collect()),
                        _ => {}
                    },
                }
            }
        };
        let write = async {
            let mut ping = tokio::time::interval(tunnel::PING);
            loop {
                let m = tokio::select! {
                    m = out.recv() => match m {
                        Some(m) => m,
                        None => return Ok(LEFT.to_string()),
                    },
                    Some(m) = answers.recv() => m,
                    _ = ping.tick(), if cloudflare => Msg::Ping,
                };
                write_msg(&mut w, &m).await?;
            }
        };
        tokio::select! { r = read => r, r = write => r }
    }
}

/// Sends the last message and gives it time to arrive.
async fn goodbye(conn: &Connection, tls: &mut secure::Stream, m: &Msg) {
    let _ = tokio::time::timeout(Duration::from_secs(5), async {
        if write_msg(tls, m).await.is_ok() {
            conn.closed().await;
        }
    }).await;
    conn.close(0u32.into(), b"");
}
