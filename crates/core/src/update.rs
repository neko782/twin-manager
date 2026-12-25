//! Finds, downloads and checks new versions. Installing differs per system and is done by the apps.
//!
//! A release has a small list of its files (`update.json`), signed with an ML-DSA-87 key that is not
//! kept on the server. The web server and its TLS are therefore not trusted: the worst they can do is
//! hold an update back.
use anyhow::{Context, Result, bail, ensure};
use aws_lc_rs::{digest, signature};
use data_encoding::HEXLOWER;
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, io::{Seek, SeekFrom, Write}, path::{Path, PathBuf}, sync::{Arc, Mutex}, time::Duration};

pub const RELEASES: &str = "https://github.com/neko782/twin-manager/releases";
pub const CURRENT: &str = env!("CARGO_PKG_VERSION");
const KEY: &[u8] = include_bytes!("update.pub");
/// Keeps these signatures from ever meaning anything elsewhere.
const CONTEXT: &[u8] = b"twin-manager update list v1\0";
const MAX_SIZE: u64 = 400 << 20;

/// What the Android server app is updated with.
pub const ANDROID_SERVER: &str = "twin-manager-server-android.apk";
/// What this app is updated with, except the Android server.
pub const FILE: Option<&str> = if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
    Some("twin-manager-linux")
} else if cfg!(all(windows, target_arch = "x86_64")) {
    Some("twin-manager-windows.exe")
} else if cfg!(all(target_os = "android", target_arch = "aarch64")) {
    Some("twin-manager-android.apk")
} else {
    None
};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct File {
    pub size: u64,
    pub sha384: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct List {
    pub version: String,
    pub notes: String,
    pub files: BTreeMap<String, File>,
}

fn parse(v: &str) -> Option<[u32; 3]> {
    let p = v.split('.').map(|n| n.bytes().all(|b| b.is_ascii_digit()).then(|| n.parse().ok()).flatten()).collect::<Option<Vec<_>>>()?;
    p.try_into().ok()
}

pub fn sign(pkcs8: &[u8], list: &[u8]) -> Result<Vec<u8>> {
    let k = signature::PqdsaKeyPair::from_pkcs8(&signature::ML_DSA_87_SIGNING, pkcs8).context("not a signing key")?;
    let mut out = vec![0; k.algorithm().signature_len()];
    let n = k.sign(&[CONTEXT, list].concat(), &mut out)?;
    out.truncate(n);
    Ok(out)
}

/// The list, if it is genuine and newer than `current`.
pub fn check(key: &[u8], list: &[u8], sig: &[u8], current: &str) -> Result<Option<List>> {
    signature::UnparsedPublicKey::new(&signature::ML_DSA_87, key)
        .verify(&[CONTEXT, list].concat(), sig)
        .ok()
        .context("The update is not signed by Twin Manager's key")?;
    let l: List = serde_json::from_slice(list)?;
    let (new, old) = (parse(&l.version).context("bad version")?, parse(current).context("bad version")?);
    Ok((new > old).then_some(l))
}

#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum State {
    /// Nothing newer is known.
    None,
    /// These three only after [`Updater::check_now`].
    Checking,
    UpToDate,
    CheckFailed { error: String },
    Available { version: String, notes: String },
    Downloading { version: String, percent: u8 },
    /// Downloaded and checked; the app can install it.
    Ready { version: String, path: PathBuf },
    Failed { version: String, error: String },
}

pub struct Updater {
    rt: tokio::runtime::Handle,
    dir: PathBuf,
    file: Option<&'static str>,
    found: Mutex<Option<List>>,
    state: Mutex<State>,
    changed: Box<dyn Fn() + Send + Sync>,
}

impl Updater {
    /// Looks for updates now and twice a day. Development builds only look when asked. `file` is the
    /// app's name in a release, usually [`FILE`].
    pub fn new(rt: tokio::runtime::Handle, data: &Path, file: Option<&'static str>, changed: impl Fn() + Send + Sync + 'static) -> Arc<Self> {
        let u = Arc::new(Self { rt: rt.clone(), dir: data.join("update"), file, found: Mutex::new(None), state: Mutex::new(State::None), changed: Box::new(changed) });
        // Whatever was left from last time is either installed or old.
        let _ = std::fs::remove_dir_all(&u.dir);
        if let (Some(file), false) = (file, cfg!(debug_assertions)) {
            let weak = Arc::downgrade(&u);
            rt.spawn(async move {
                loop {
                    let found = find(file).await;
                    let Some(u) = weak.upgrade() else { return };
                    // Being offline is normal, so a failed look stays silent.
                    let ok = found.is_ok();
                    if let Ok(Some(l)) = found {
                        u.offer(l);
                    }
                    drop(u);
                    tokio::time::sleep(Duration::from_secs(if ok { 12 * 3600 } else { 60 })).await;
                }
            });
        }
        u
    }

    pub fn state(&self) -> State {
        self.state.lock().unwrap().clone()
    }

    fn offer(&self, l: List) {
        if matches!(self.state(), State::Downloading { .. } | State::Ready { .. } | State::Failed { .. }) {
            return;
        }
        let s = State::Available { version: l.version.clone(), notes: l.notes.clone() };
        *self.found.lock().unwrap() = Some(l);
        self.set(s);
    }

    /// Looks right away because someone asked, and says what came of it.
    pub fn check_now(self: &Arc<Self>) {
        if matches!(self.state(), State::Checking | State::Downloading { .. } | State::Ready { .. }) {
            return;
        }
        self.set(State::Checking);
        let u = self.clone();
        self.rt.spawn(async move {
            let found = match u.file {
                Some(f) => find(f).await,
                None => Err(anyhow::anyhow!("There are no updates for this system")),
            };
            match found {
                Ok(Some(l)) => u.offer(l),
                // The regular look may have been faster.
                _ if u.state() != State::Checking => {}
                Ok(None) => u.set(State::UpToDate),
                Err(e) => u.set(State::CheckFailed { error: format!("Could not look for updates: {e:#}") }),
            }
        });
    }

    fn set(&self, s: State) {
        let mut now = self.state.lock().unwrap();
        if *now != s {
            *now = s;
            drop(now);
            (self.changed)();
        }
    }

    pub fn failed(&self, error: &str) {
        let version = self.found.lock().unwrap().as_ref().map(|l| l.version.clone()).unwrap_or_default();
        self.set(State::Failed { version, error: error.into() });
    }

    /// Downloads the update that was found. Ends in `Ready` or `Failed`.
    pub fn download(self: &Arc<Self>) {
        if !matches!(self.state(), State::Available { .. } | State::Failed { .. }) {
            return;
        }
        let (Some(l), Some(name)) = (self.found.lock().unwrap().clone(), self.file) else { return };
        self.set(State::Downloading { version: l.version.clone(), percent: 0 });
        let u = self.clone();
        self.rt.spawn(async move {
            match u.fetch(&l, name).await {
                Ok(path) => u.set(State::Ready { version: l.version, path }),
                Err(e) => u.failed(&format!("{e:#}")),
            }
        });
    }

    async fn fetch(&self, l: &List, name: &str) -> Result<PathBuf> {
        let want = l.files.get(name).context("This version has no file for this system")?;
        ensure!(want.size <= MAX_SIZE, "The update is too large");
        std::fs::create_dir_all(&self.dir)?;
        let path = self.dir.join(name);
        let url = format!("{RELEASES}/download/v{}/{name}", l.version);
        download(&client(true)?, &url, want, &path, Duration::from_secs(3), |percent| {
            self.set(State::Downloading { version: l.version.clone(), percent });
        })
        .await?;
        Ok(path)
    }
}

/// How often in a row a connection may bring nothing at all before giving up.
const TRIES: u32 = 10;

/// Slow links stall and break, so this continues where it stopped, also on a later attempt.
pub(crate) async fn download(c: &reqwest::Client, url: &str, want: &File, path: &Path, pause: Duration, progress: impl Fn(u8)) -> Result<()> {
    let start = |have: &[u8]| {
        let mut h = digest::Context::new(&digest::SHA384);
        h.update(have);
        h
    };
    let have = std::fs::read(path).ok().filter(|d| (d.len() as u64) < want.size).unwrap_or_default();
    let (mut size, mut hash) = (have.len() as u64, start(&have));
    let mut out = std::fs::OpenOptions::new().create(true).write(true).truncate(false).open(path)?;
    out.set_len(size)?;
    out.seek(SeekFrom::End(0))?;
    let mut empty = 0;
    while size < want.size {
        let before = size;
        let r = c.get(url).header("range", format!("bytes={size}-")).send().await.and_then(|r| r.error_for_status());
        if let Ok(mut r) = r {
            if r.status() != reqwest::StatusCode::PARTIAL_CONTENT && size > 0 {
                // This server only sends whole files.
                (size, hash) = (0, start(&[]));
                out.set_len(0)?;
                out.seek(SeekFrom::Start(0))?;
            }
            while let Ok(Some(part)) = r.chunk().await {
                size += part.len() as u64;
                if size > want.size {
                    break;
                }
                hash.update(&part);
                out.write_all(&part)?;
                progress((size * 100 / want.size) as u8);
            }
        }
        empty = if size > before { 0 } else { empty + 1 };
        ensure!(empty < TRIES, "The connection keeps breaking. Trying again continues where it stopped.");
        if size < want.size {
            tokio::time::sleep(pause).await;
        }
    }
    out.sync_all()?;
    if size != want.size || HEXLOWER.encode(hash.finish().as_ref()) != want.sha384 {
        let _ = std::fs::remove_file(path);
        bail!("The downloaded file is not the expected one");
    }
    Ok(())
}

/// github.com only offers key exchange on 256-bit curves, so unlike everywhere else those are allowed
/// here. What is downloaded is public, and only the signature decides whether it is used.
pub(crate) fn client(https_only: bool) -> Result<reqwest::Client> {
    let roots = rustls::RootCertStore { roots: webpki_roots::TLS_SERVER_ROOTS.to_vec() };
    let tls = rustls::ClientConfig::builder_with_provider(Arc::new(rustls::crypto::aws_lc_rs::default_provider()))
        .with_safe_default_protocol_versions()?
        .with_root_certificates(roots)
        .with_no_client_auth();
    Ok(reqwest::Client::builder()
        .tls_backend_preconfigured(tls)
        .https_only(https_only)
        .user_agent("twin-manager")
        .connect_timeout(Duration::from_secs(15))
        .read_timeout(Duration::from_secs(20))
        .build()?)
}

async fn small(c: &reqwest::Client, name: &str) -> Result<Vec<u8>> {
    let mut r = c.get(format!("{RELEASES}/latest/download/{name}")).send().await?.error_for_status()?;
    let mut all = vec![];
    while let Some(p) = r.chunk().await? {
        all.extend_from_slice(&p);
        ensure!(all.len() < 64 << 10, "too large");
    }
    Ok(all)
}

async fn find(file: &str) -> Result<Option<List>> {
    let c = client(true)?;
    let (list, sig) = (small(&c, "update.json").await?, small(&c, "update.sig").await?);
    Ok(check(KEY, &list, &sig, CURRENT)?.filter(|l| l.files.contains_key(file)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use signature::KeyPair;

    fn key() -> (Vec<u8>, Vec<u8>) {
        let private = crate::secure::generate_identity().unwrap();
        let k = signature::PqdsaKeyPair::from_pkcs8(&signature::ML_DSA_87_SIGNING, &private).unwrap();
        (private, k.public_key().as_ref().to_vec())
    }
    fn list(version: &str) -> Vec<u8> {
        serde_json::to_vec(&List { version: version.into(), notes: String::new(), files: BTreeMap::new() }).unwrap()
    }

    #[test]
    fn only_genuine_and_newer_updates() {
        let (private, public) = key();
        let l = list("0.10.0");
        let s = sign(&private, &l).unwrap();
        assert!(check(&public, &l, &s, "0.9.3").unwrap().is_some());
        assert!(check(&public, &l, &s, "0.10.0").unwrap().is_none());
        assert!(check(&public, &l, &s, "1.0.0").unwrap().is_none());
        // Changed list, changed signature, someone else's key.
        assert!(check(&public, &list("0.11.0"), &s, "0.9.3").is_err());
        let mut bad = s.clone();
        bad[100] ^= 1;
        assert!(check(&public, &l, &bad, "0.9.3").is_err());
        assert!(check(&public, &l, &[], "0.9.3").is_err());
        assert!(check(&key().1, &l, &s, "0.9.3").is_err());
        assert!(check(KEY, &l, &s, "0.9.3").is_err());
    }

    /// Serves `data`, but hangs up after 10 000 bytes each time. Without `ranges` it always starts over.
    async fn flaky_server(data: Vec<u8>, ranges: bool) -> String {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/file", l.local_addr().unwrap());
        tokio::spawn(async move {
            let mut n = 0;
            while let Ok((mut s, _)) = l.accept().await {
                n += 1;
                let mut b = [0; 2048];
                let got = s.read(&mut b).await.unwrap();
                let ask = String::from_utf8_lossy(&b[..got]).to_lowercase();
                let from: usize = ask.split("range: bytes=").nth(1).unwrap().split('-').next().unwrap().parse().unwrap();
                let from = if ranges { from } else { 0 };
                let status = if ranges { "206 Partial Content" } else { "200 OK" };
                let _ = s.write_all(format!("HTTP/1.1 {status}\r\ncontent-length: {}\r\n\r\n", data.len() - from).as_bytes()).await;
                // Without ranges only an uninterrupted third connection can succeed.
                let cut = if ranges || n < 3 { 10_000 } else { usize::MAX };
                let _ = s.write_all(&data[from..data.len().min(from.saturating_add(cut))]).await;
                let _ = s.shutdown().await;
            }
        });
        url
    }

    #[tokio::test]
    async fn broken_downloads_continue() {
        let data: Vec<u8> = (0..95_000u32).map(|i| (i * 7 + i / 251) as u8).collect();
        let sha384 = HEXLOWER.encode(digest::digest(&digest::SHA384, &data).as_ref());
        let good = File { size: data.len() as u64, sha384 };
        let dir = std::env::temp_dir().join(format!("twin-update-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (c, path) = (client(false).unwrap(), dir.join("f"));
        for ranges in [true, false] {
            let url = flaky_server(data.clone(), ranges).await;
            // Something is left from an earlier attempt.
            std::fs::write(&path, &data[..5000]).unwrap();
            download(&c, &url, &good, &path, MS, |_| {}).await.unwrap();
            assert!(std::fs::read(&path).unwrap() == data);
        }
        // A wrong remainder is noticed and thrown away.
        let url = flaky_server(data.clone(), true).await;
        std::fs::write(&path, [9; 5000]).unwrap();
        assert!(download(&c, &url, &good, &path, MS, |_| {}).await.is_err() && !path.exists());
        // Nobody there: gives up, but keeps what it has.
        std::fs::write(&path, &data[..5000]).unwrap();
        assert!(download(&c, "http://127.0.0.1:1/", &good, &path, MS, |_| {}).await.is_err() && path.exists());
        std::fs::remove_dir_all(dir).unwrap();
    }
    const MS: Duration = Duration::from_millis(1);

    /// Needs the internet: `cargo test -p twin-core -- --ignored`
    #[tokio::test]
    #[ignore]
    async fn published_release_is_genuine() {
        let c = client(true).unwrap();
        let (list, sig) = (small(&c, "update.json").await.unwrap(), small(&c, "update.sig").await.unwrap());
        let l = check(KEY, &list, &sig, "0.0.0").unwrap().unwrap();
        for f in ["twin-manager-linux", "twin-manager-windows.exe", "twin-manager-android.apk", ANDROID_SERVER] {
            assert!(l.files.contains_key(f), "{f}");
        }
    }

    #[test]
    fn odd_versions_are_refused() {
        let (private, public) = key();
        for v in ["", "1", "1.2", "1.2.3.4", "1.2.x", "1.2.-3", "+1.2.3", "1.2.3/../..", "99999999999.0.0"] {
            let l = list(v);
            assert!(check(&public, &l, &sign(&private, &l).unwrap(), "0.1.0").is_err(), "{v}");
        }
    }
}
