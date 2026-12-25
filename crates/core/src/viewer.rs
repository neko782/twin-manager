//! The device that watches.
use crate::{clean_name, proto::*, secure::{self, PairCode}, sound, store::{Device, Store}, tunnel::{self, Tunnel}};
use anyhow::{Context, Result, bail, ensure};
use iroh::{Endpoint, EndpointAddr, EndpointId};
use std::{path::{Path, PathBuf}, sync::{Arc, Mutex}, time::Duration};
use tokio::sync::mpsc;
use tokio_util::task::AbortOnDropHandle;

#[derive(Debug)]
pub enum Event {
    /// `cloudflare`: through a tunnel; otherwise through iroh.
    Accepted { name: String, android: bool, cloudflare: bool },
    Control(bool),
    ControlDenied,
    Paused(bool),
    Video(Frame),
    /// 48 kHz, 16 bit, stereo, interleaved; about 20 ms.
    Sound(Vec<i16>),
    Ended(String),
}

pub struct Viewer {
    name: String,
    online: bool,
    dir: PathBuf,
    tunnel: Mutex<Option<Arc<Tunnel>>>,
    store: Mutex<Store>,
    endpoint: tokio::sync::OnceCell<Endpoint>,
}

impl Viewer {
    pub fn new(dir: &Path, name: &str, online: bool) -> Result<Arc<Self>> {
        Ok(Arc::new(Self { name: clean_name(name), online, dir: dir.into(), tunnel: Mutex::default(), store: Mutex::new(Store::open(dir)?), endpoint: Default::default() }))
    }
    pub fn devices(&self) -> Vec<Device> {
        self.store.lock().unwrap().devices().to_vec()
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

    async fn open(&self, to: EndpointAddr) -> Result<(iroh::endpoint::Connection, secure::Stream)> {
        let (route, identity, name) = {
            let s = self.store.lock().unwrap();
            (s.route_key()?, s.identity_key()?, if s.alias().is_empty() { self.name.clone() } else { s.alias().into() })
        };
        let ep = self.endpoint.get_or_try_init(|| secure::endpoint(route, self.online, false)).await?;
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
    /// number that must be the same on both screens.
    pub async fn pair(&self, code: &str, at: Option<EndpointAddr>, compare: impl FnOnce(String) + Send) -> Result<Device> {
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
        let name = match read_msg(&mut tls).await? {
            Msg::Paired { name } => clean_name(&name),
            Msg::Ended { reason } => bail!(reason),
            _ => bail!("Unexpected reply"),
        };
        let d = Device { key, address: code.address.to_string(), name };
        self.store.lock().unwrap().add(d.clone())?;
        conn.close(0u32.into(), b"");
        Ok(d)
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
        write_msg(&mut tls, &Msg::Connect { codecs, relay, message, audio }).await?;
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
        let mut ears = sound::Decoder::new().ok();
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
                    Packet::Msg(m) => match m {
                        Msg::Accepted { name, android } => on(Event::Accepted { name: clean_name(&name), android, cloudflare }),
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
                    _ = ping.tick(), if cloudflare => Msg::Ping,
                };
                write_msg(&mut w, &m).await?;
            }
        };
        tokio::select! { r = read => r, r = write => r }
    }
}
