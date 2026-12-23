//! The device that watches.
use crate::{clean_name, proto::*, secure::{self, PairCode}, store::{Device, Store}};
use anyhow::{Context, Result, bail, ensure};
use iroh::{Endpoint, EndpointAddr, EndpointId};
use std::{path::Path, sync::{Arc, Mutex}, time::Duration};
use tokio::sync::mpsc;

#[derive(Debug)]
pub enum Event {
    Accepted { name: String, android: bool },
    Control(bool),
    ControlDenied,
    Paused(bool),
    Video(Frame),
    Ended(String),
}

pub struct Viewer {
    name: String,
    online: bool,
    store: Mutex<Store>,
    endpoint: tokio::sync::OnceCell<Endpoint>,
}

impl Viewer {
    pub fn new(dir: &Path, name: &str, online: bool) -> Result<Arc<Self>> {
        Ok(Arc::new(Self { name: clean_name(name), online, store: Mutex::new(Store::open(dir)?), endpoint: Default::default() }))
    }
    pub fn devices(&self) -> Vec<Device> {
        self.store.lock().unwrap().devices().to_vec()
    }
    pub fn remove(&self, key: &str) -> Result<()> {
        self.store.lock().unwrap().remove(key)
    }

    async fn open(&self, to: EndpointAddr) -> Result<(iroh::endpoint::Connection, secure::Stream)> {
        let (route, identity) = {
            let s = self.store.lock().unwrap();
            (s.route_key()?, s.identity_key()?)
        };
        let ep = self.endpoint.get_or_try_init(|| secure::endpoint(route, self.online, false)).await?;
        tokio::time::timeout(Duration::from_secs(30), async {
            let conn = ep.connect(to, secure::ALPN).await.context("Could not reach that device. Is sharing turned on there?")?;
            let mut tls = secure::dial(&conn, &identity).await.context("The secure connection failed")?;
            write_msg(&mut tls, &Msg::Hello { version: VERSION, name: self.name.clone() }).await?;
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
    pub async fn watch(&self, device: &Device, codecs: Vec<Codec>, at: Option<EndpointAddr>, mut out: mpsc::Receiver<Msg>, on: impl Fn(Event) + Send) {
        let reason = match self.run(device, codecs, at, &mut out, &on).await {
            Ok(r) => r,
            Err(e) => e.to_string(),
        };
        on(Event::Ended(reason));
    }

    async fn run(&self, device: &Device, codecs: Vec<Codec>, at: Option<EndpointAddr>, out: &mut mpsc::Receiver<Msg>, on: &(impl Fn(Event) + Send)) -> Result<String> {
        let to = match at {
            Some(a) => a,
            None => device.address.parse::<EndpointId>()?.into(),
        };
        let (conn, mut tls) = self.open(to).await?;
        ensure!(secure::peer_key(&tls)? == device.key, "This is not the device you paired with. Nothing was sent.");
        write_msg(&mut tls, &Msg::Connect { codecs }).await?;
        let (mut r, mut w) = tokio::io::split(tls);
        let read = async {
            loop {
                match read(&mut r, VIEWER_LIMIT).await.context("The connection was lost")? {
                    Packet::Video(f) => on(Event::Video(f)),
                    Packet::Msg(m) => match m {
                        Msg::Accepted { name, android } => on(Event::Accepted { name: clean_name(&name), android }),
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
            // The UI drops its sender to disconnect.
            while let Some(m) = out.recv().await {
                write_msg(&mut w, &m).await?;
            }
            Ok("You disconnected".to_string())
        };
        let r = tokio::select! { r = read => r, r = write => r };
        conn.close(0u32.into(), b"");
        r
    }
}
