//! Moves a session through a Cloudflare quick tunnel instead of iroh.
//!
//! The viewer runs `cloudflared`, which gives it a public address, and the shared device dials that
//! address. Cloudflare ends the outer HTTPS, so nothing here relies on it: the byte stream carries the
//! same TLS session between the two devices as everywhere else, see [`crate::secure`]. Cloudflare only
//! holds its ciphertext.
use crate::{secure::{self, Io}, update::{self, File}};
use anyhow::{Context, Result, bail, ensure};
use data_encoding::HEXLOWER;
use futures_util::{SinkExt, StreamExt, future::ready};
use serde::{Deserialize, Serialize};
use std::{collections::HashMap, io, path::{Path, PathBuf}, process::Stdio, sync::{Arc, Mutex}, time::Duration};
use tokio::{io::{AsyncBufReadExt, AsyncRead, AsyncWrite, BufReader}, net::{TcpListener, TcpStream}, sync::{Semaphore, oneshot, watch}};
use tokio_util::{io::{CopyToBytes, SinkWriter, StreamReader}, task::AbortOnDropHandle};
use tokio_websockets::{ClientBuilder, Message, ServerBuilder, WebSocketStream};

const DOMAIN: &str = "trycloudflare.com";
/// Used if cloudflared is not installed. Only exactly this file is ever run.
const VERSION: &str = "2026.12.2";
const SIZE: u64 = 40_733_367;
const SHA384: &str = "86f0be5b05fa104d79ccb167e382cff83c3c16f98b0252539d23851724142478b59ea71f5e10c6423153f6fd3850637b";

/// Where the shared device should connect to.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Relay {
    pub host: String,
    /// One-time, and only there to keep strangers from using up connections.
    pub token: String,
}

fn valid_host(h: &str) -> bool {
    h.strip_suffix(DOMAIN).and_then(|h| h.strip_suffix('.')).is_some_and(|l| {
        !l.is_empty() && l.len() <= 63 && l != "api" && l.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    })
}

fn wrap<T: AsyncRead + AsyncWrite + Send + Unpin + 'static>(ws: WebSocketStream<T>) -> Io {
    let (tx, rx) = ws.split();
    let rx = rx.filter_map(|m| ready(match m {
        Ok(m) if m.is_binary() => Some(Ok(bytes::Bytes::from(m.into_payload()))),
        Ok(_) => None,
        Err(e) => Some(Err(io::Error::other(e))),
    }));
    let tx = tx.sink_map_err(io::Error::other).with(|b: bytes::Bytes| ready(io::Result::Ok(Message::binary(b))));
    Box::pin(tokio::io::join(StreamReader::new(rx), SinkWriter::new(CopyToBytes::new(tx))))
}

/// Connects to a tunnel. `online` off allows only this computer (tests).
pub async fn dial(r: &Relay, online: bool) -> Result<Io> {
    ensure!(r.token.len() == 64 && r.token.bytes().all(|b| b.is_ascii_hexdigit()), "bad token");
    let b = ClientBuilder::new().uri(&format!("wss://{}/{}", r.host, r.token))?;
    if !online {
        let a: std::net::SocketAddr = r.host.parse()?;
        ensure!(a.ip().is_loopback(), "bad address");
        return Ok(wrap(b.connect_on(TcpStream::connect(a).await?).await?.0));
    }
    // The other device chooses the name, so it must not be able to point anywhere else.
    ensure!(valid_host(&r.host), "bad address");
    // Every Cloudflare server knows every tunnel. Asking DNS for a name this new often fails, and the
    // failure is then remembered for minutes.
    let tcp = TcpStream::connect((DOMAIN, 443)).await?;
    tcp.set_nodelay(true)?;
    Ok(wrap(b.connect_on(secure::outer_tls(&r.host, tcp).await?).await?.0))
}

/// Keeps trying: a new tunnel is not known everywhere at once.
pub async fn dial_patiently(r: &Relay, online: bool) -> Result<Io> {
    loop {
        match tokio::time::timeout(Duration::from_secs(8), dial(r, online)).await {
            Ok(Ok(io)) => return Ok(io),
            _ => tokio::time::sleep(Duration::from_millis(700)).await,
        }
    }
}

/// Cloudflare drops connections that are silent for 100 seconds.
pub const PING: Duration = Duration::from_secs(10);
/// Unlike iroh, nothing below notices when the other end is gone.
const DEAD: Duration = Duration::from_secs(45);

/// Reads through a tunnel fail once nothing came for too long.
pub async fn alive<T>(tunneled: bool, read: impl Future<Output = Result<T>>) -> Result<T> {
    if tunneled { tokio::time::timeout(DEAD, read).await.context("nothing arrives any more")? } else { read.await }
}

#[derive(Debug, Clone, PartialEq)]
pub enum State {
    Downloading(u8),
    Starting,
    Ready(String),
    Failed(String),
}

type Waiting = Arc<Mutex<HashMap<String, oneshot::Sender<Io>>>>;

/// The viewer's end. Dropping it takes the tunnel down.
pub struct Tunnel {
    state: watch::Sender<State>,
    waiting: Waiting,
    _tasks: [AbortOnDropHandle<()>; 2],
}

/// Forgets the token if the connection never comes.
pub struct Expected {
    pub relay: Relay,
    waiting: Waiting,
    rx: oneshot::Receiver<Io>,
}
impl Drop for Expected {
    fn drop(&mut self) {
        self.waiting.lock().unwrap().remove(&self.relay.token);
    }
}
impl Expected {
    pub async fn arrive(mut self) -> Result<Io> {
        (&mut self.rx).await.context("the tunnel was closed")
    }
}

impl Tunnel {
    /// `online` off skips cloudflared and uses the local address itself (tests).
    pub fn start(rt: &tokio::runtime::Handle, dir: &Path, online: bool, changed: impl Fn() + Send + Sync + 'static) -> Result<Self> {
        let _rt = rt.enter();
        let l = std::net::TcpListener::bind("127.0.0.1:0")?;
        l.set_nonblocking(true)?;
        let l = TcpListener::from_std(l)?;
        let port = l.local_addr()?.port();
        let waiting = Waiting::default();
        let state = watch::channel(if online { State::Starting } else { State::Ready(format!("127.0.0.1:{port}")) }).0;
        let listen = tokio::spawn(listen(l, waiting.clone()));
        let (dir, st, w) = (dir.join("cloudflared"), state.clone(), waiting.clone());
        let run = tokio::spawn(async move {
            let set = |s| {
                if st.send_if_modified(|now| *now != s && { *now = s; true }) {
                    changed();
                }
            };
            if !online {
                return;
            }
            let mut pause = 5;
            loop {
                let Err(e) = run(&dir, port, &w, &set).await;
                // It worked for a while, so this is a new problem.
                if matches!(*st.borrow(), State::Ready(_)) {
                    pause = 5;
                }
                set(State::Failed(format!("{e:#}")));
                // Cloudflare limits how often new tunnels can be made.
                tokio::time::sleep(Duration::from_secs(pause)).await;
                pause = (pause * 2).min(300);
            }
        });
        Ok(Self { state, waiting, _tasks: [AbortOnDropHandle::new(listen), AbortOnDropHandle::new(run)] })
    }

    pub fn state(&self) -> State {
        self.state.borrow().clone()
    }

    /// Announces one connection. None if there is no working tunnel, or not soon.
    pub async fn expect(&self) -> Option<Expected> {
        let mut rx = self.state.subscribe();
        let wait = rx.wait_for(|s| matches!(s, State::Ready(_) | State::Failed(_) | State::Downloading(_)));
        let s = tokio::time::timeout(Duration::from_secs(20), wait).await.ok()?.ok()?.clone();
        let State::Ready(host) = s else { return None };
        expect(host, &self.waiting).ok()
    }
}

fn expect(host: String, waiting: &Waiting) -> Result<Expected> {
    let mut t = [0; 32];
    aws_lc_rs::rand::fill(&mut t)?;
    let relay = Relay { host, token: HEXLOWER.encode(&t) };
    let (tx, rx) = oneshot::channel();
    waiting.lock().unwrap().insert(relay.token.clone(), tx);
    Ok(Expected { relay, waiting: waiting.clone(), rx })
}

async fn listen(l: TcpListener, waiting: Waiting) {
    // The address is public, so bound how many strangers can be mid-handshake.
    let slots = Arc::new(Semaphore::new(16));
    loop {
        let Ok((tcp, _)) = l.accept().await else {
            tokio::time::sleep(Duration::from_millis(100)).await;
            continue;
        };
        let Ok(slot) = slots.clone().try_acquire_owned() else { continue };
        let waiting = waiting.clone();
        tokio::spawn(async move {
            let _slot = slot;
            let _ = tcp.set_nodelay(true);
            if let Ok(Ok((req, ws))) = tokio::time::timeout(Duration::from_secs(10), ServerBuilder::new().accept(tcp)).await {
                let tx = waiting.lock().unwrap().remove(req.uri().path().trim_start_matches('/'));
                if let Some(tx) = tx {
                    let _ = tx.send(wrap(ws));
                }
            }
        });
    }
}

/// Runs cloudflared for as long as it works.
async fn run(dir: &Path, port: u16, waiting: &Waiting, set: &impl Fn(State)) -> Result<std::convert::Infallible> {
    let program = program(dir, set).await?;
    set(State::Starting);
    // Otherwise the person's own cloudflared configuration, if any, would be used.
    let config = dir.join("none.yml");
    std::fs::write(&config, "")?;
    let mut command = tokio::process::Command::new(program);
    command
        // HTTP/2 instead of QUIC: many networks block the latter, which takes long to notice.
        .args(["tunnel", "--no-autoupdate", "--protocol", "http2", "--config"]).arg(&config)
        .args(["--url", &format!("http://127.0.0.1:{port}")])
        .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped())
        .kill_on_drop(true);
    // Also when this app is killed and cannot clean up. It counts from the thread that starts it, and
    // the runtime's threads live as long as the app.
    #[cfg(target_os = "linux")]
    unsafe {
        command.pre_exec(|| match libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM) {
            0 => Ok(()),
            _ => Err(io::Error::last_os_error()),
        });
    }
    let mut child = command.spawn().context("cloudflared did not start")?;
    let mut lines = BufReader::new(child.stderr.take().context("no output")?).lines();
    let (mut host, mut error, mut test, mut tested) = (None, String::new(), None, false);
    loop {
        tokio::select! {
            l = lines.next_line() => {
                let Some(l) = l? else { break };
                if host.is_none() {
                    host = l.split("https://").nth(1).and_then(|l| l.split_whitespace().next()).filter(|h| valid_host(h)).map(String::from);
                }
                if l.contains("Registered tunnel connection") && let Some(h) = host.clone() && !tested {
                    tested = true;
                    let me = expect(h, waiting)?;
                    test = Some(Box::pin(async move {
                        let relay = me.relay.clone();
                        let both = async { tokio::try_join!(dial_patiently(&relay, true), me.arrive()).map(|_| ()) };
                        tokio::time::timeout(Duration::from_secs(60), both).await.context("The tunnel does not answer")??;
                        anyhow::Ok(relay.host)
                    }));
                }
                // After a long sleep Cloudflare has forgotten the tunnel, and only a new one helps.
                ensure!(!l.contains("Tunnel not found"), "The tunnel expired");
                if let Some((_, e)) = l.split_once(" ERR ").filter(|e| !e.1.starts_with("Configuration file")) {
                    error = e.chars().take(200).collect();
                }
            }
            // Only call it ready once a connection came all the way around.
            r = async { test.as_mut().unwrap().await }, if test.is_some() => {
                test = None;
                set(State::Ready(r?));
            }
        }
    }
    let _ = child.wait().await;
    bail!("cloudflared stopped{}{error}", if error.is_empty() { "" } else { ": " })
}

/// The installed cloudflared, or else a downloaded one.
async fn program(dir: &Path, set: &impl Fn(State)) -> Result<PathBuf> {
    std::fs::create_dir_all(dir)?;
    let installed = std::env::var_os("PATH").and_then(|p| std::env::split_paths(&p).map(|d| d.join("cloudflared")).find(|p| p.is_file()));
    if let Some(p) = installed {
        return Ok(p);
    }
    ensure!(cfg!(all(target_os = "linux", target_arch = "x86_64")), "Install cloudflared first");
    let path = dir.join(format!("cloudflared-{VERSION}"));
    if !path.exists() {
        let (part, want) = (dir.join("download"), File { size: SIZE, sha384: SHA384.into() });
        let url = format!("https://github.com/cloudflare/cloudflared/releases/download/{VERSION}/cloudflared-linux-amd64");
        set(State::Downloading(0));
        update::download(&update::client(true)?, &url, &want, &part, Duration::from_secs(3), |p| set(State::Downloading(p))).await?;
        #[cfg(unix)]
        std::fs::set_permissions(&part, std::os::unix::fs::PermissionsExt::from_mode(0o700))?;
        std::fs::rename(part, &path)?;
    }
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_quick_tunnels() {
        assert!(valid_host("volvo-herald-survey-code.trycloudflare.com"));
        for h in ["trycloudflare.com", ".trycloudflare.com", "api.trycloudflare.com", "a.b.trycloudflare.com", "xtrycloudflare.com", "example.com", "a.trycloudflare.com:22",
            "a.trycloudflare.com.example.com", "example.com/a.trycloudflare.com", "x@a.trycloudflare.com", "127.0.0.1", ""] {
            assert!(!valid_host(h), "{h}");
        }
    }

    #[tokio::test]
    async fn bad_relays_are_refused() {
        let r = |host: &str, token: &str| Relay { host: host.into(), token: token.into() };
        let good = "a".repeat(64);
        assert!(dial(&r("192.168.0.1:80", &good), false).await.is_err());
        assert!(dial(&r("192.168.0.1", &good), true).await.is_err());
        assert!(dial(&r("a.trycloudflare.com", "x\r\nHost: b"), true).await.is_err());
    }

    /// Needs the internet: `cargo test -p twin-core -- --ignored`
    #[tokio::test(flavor = "multi_thread")]
    #[ignore]
    async fn real_tunnel() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let dir = std::env::temp_dir().join(format!("twin-tunnel-{}", std::process::id()));
        let t = Tunnel::start(&tokio::runtime::Handle::current(), &dir, true, || {}).unwrap();
        let mut rx = t.state.subscribe();
        let ok = rx.wait_for(|s| matches!(s, State::Ready(_) | State::Failed(_)));
        let s = tokio::time::timeout(Duration::from_secs(600), ok).await.unwrap().unwrap().clone();
        assert!(matches!(s, State::Ready(_)), "{s:?}");
        let e = t.expect().await.unwrap();
        let relay = e.relay.clone();
        let (a, b) = tokio::join!(dial_patiently(&relay, true), e.arrive());
        let (mut a, mut b) = (a.unwrap(), b.unwrap());
        let data = vec![7; 1 << 20];
        let send = async { a.write_all(&data).await.unwrap(); a.flush().await.unwrap() };
        let mut got = vec![0; data.len()];
        let (_, r) = tokio::join!(send, b.read_exact(&mut got));
        r.unwrap();
        assert!(got == data);
        drop(t);
        let _ = std::fs::remove_dir_all(dir);
    }
}
