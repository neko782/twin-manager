//! The encrypted channel.
//!
//! iroh finds the other device and moves bytes, or a Cloudflare tunnel moves them (see
//! [`crate::tunnel`]). iroh's device ids are Ed25519 and Cloudflare ends its own HTTPS, so nothing here
//! relies on either for secrecy or identity. Inside their streams runs a second, standard TLS 1.3
//! session restricted to category-5 parameters:
//!
//! * key exchange: SecP384r1MLKEM1024 only (P-384 combined with ML-KEM-1024)
//! * identities:   ML-DSA-87 raw public keys, on both sides, pinned when pairing
//! * traffic:      AES-256-GCM with SHA-384
//!
//! There is no fallback: a peer that cannot do all three cannot connect.
use anyhow::{Context, Result, bail, ensure};
use aws_lc_rs::{digest, hmac, signature};
use data_encoding::{BASE32_NOPAD, BASE64, HEXLOWER};
use iroh::{Endpoint, EndpointId, RelayMode, SecretKey, endpoint::{Connection, presets}};
use rustls::{
    ClientConfig, DigitallySignedStruct, DistinguishedName, Error, NamedGroup, ServerConfig, SignatureScheme,
    client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    crypto::{CryptoProvider, WebPkiSupportedAlgorithms, aws_lc_rs as provider, verify_tls13_signature_with_raw_key},
    pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName, SubjectPublicKeyInfoDer, UnixTime},
    server::danger::{ClientCertVerified, ClientCertVerifier},
    sign::CertifiedKey,
};
use serde::{Deserialize, Serialize};
use std::{pin::Pin, sync::Arc};
use tokio::{io::{AsyncRead, AsyncWrite}, net::TcpStream};
use tokio_rustls::{TlsAcceptor, TlsConnector, TlsStream};

pub const ALPN: &[u8] = b"twin-manager/1";
const EXPORT_LABEL: &[u8] = b"EXPORTER-twin-manager-pairing-v1";
const SECRET_LEN: usize = 48;

const COMPARE_LABEL: &[u8] = b"EXPORTER-twin-manager-compare-v1";

/// Whatever moves the bytes. It is never trusted.
pub trait Carrier: AsyncRead + AsyncWrite + Send {}
impl<T: AsyncRead + AsyncWrite + Send> Carrier for T {}
pub type Io = Pin<Box<dyn Carrier>>;
pub type Stream = TlsStream<Io>;

pub fn generate_identity() -> Result<Vec<u8>> {
    let k = signature::PqdsaKeyPair::generate(&signature::ML_DSA_87_SIGNING)?;
    Ok(k.to_pkcs8v1()?.as_ref().to_vec())
}

/// Provider for the inner session. Exactly one choice for everything.
fn inner_provider() -> Arc<CryptoProvider> {
    static ALGS: WebPkiSupportedAlgorithms = WebPkiSupportedAlgorithms {
        all: &[webpki::aws_lc_rs::ML_DSA_87],
        mapping: &[(SignatureScheme::ML_DSA_87, &[webpki::aws_lc_rs::ML_DSA_87])],
    };
    Arc::new(CryptoProvider {
        cipher_suites: vec![provider::cipher_suite::TLS13_AES_256_GCM_SHA384],
        kx_groups: vec![provider::kx_group::SECP384R1MLKEM1024],
        signature_verification_algorithms: ALGS,
        ..provider::default_provider()
    })
}

/// Provider for the outer transport and the relay/discovery servers, which do not all speak
/// ML-KEM yet. Offers no key exchange on a 256-bit curve.
fn outer_provider() -> Arc<CryptoProvider> {
    Arc::new(CryptoProvider {
        kx_groups: vec![provider::kx_group::SECP384R1MLKEM1024, provider::kx_group::SECP384R1],
        ..provider::default_provider()
    })
}

/// Ordinary HTTPS to a Cloudflare server. It ends there, so it protects nothing but the outer shell.
pub async fn outer_tls(host: &str, tcp: TcpStream) -> Result<tokio_rustls::client::TlsStream<TcpStream>> {
    let roots = rustls::RootCertStore { roots: webpki_roots::TLS_SERVER_ROOTS.to_vec() };
    let mut c = ClientConfig::builder_with_provider(outer_provider())
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .with_root_certificates(roots)
        .with_no_client_auth();
    c.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(TlsConnector::from(Arc::new(c)).connect(ServerName::try_from(host.to_string())?, tcp).await?)
}

/// `online` off keeps everything on local addresses (used by tests).
pub async fn endpoint(route_key: [u8; 32], online: bool, accept: bool) -> Result<Endpoint> {
    let mut b = if online {
        Endpoint::builder(presets::N0)
    } else {
        Endpoint::builder(presets::Minimal).relay_mode(RelayMode::Disabled)
    }
    .crypto_provider(outer_provider())
    .secret_key(SecretKey::from_bytes(&route_key));
    if accept {
        b = b.alpns(vec![ALPN.to_vec()]);
    }
    Ok(b.bind().await?)
}

/// A number both people can compare while pairing. It comes from this very session, so two different
/// sessions (someone in between) show different numbers.
pub fn compare_number(s: &Stream) -> Result<String> {
    let mut e = [0u8; 48];
    match s {
        TlsStream::Client(s) => s.get_ref().1.export_keying_material(&mut e, COMPARE_LABEL, None)?,
        TlsStream::Server(s) => s.get_ref().1.export_keying_material(&mut e, COMPARE_LABEL, None)?,
    };
    let n = u128::from_be_bytes(e[..16].try_into()?) % 1_000_000_000_000;
    Ok(format!("{:04} {:04} {:04}", n / 100_000_000, n / 10_000 % 10_000, n % 10_000))
}

/// Accepts any well-formed ML-DSA-87 key whose owner signs the handshake. Whether that key is
/// *trusted* is decided right after the handshake by comparing [`peer_key`] with the paired list.
#[derive(Debug)]
struct AnyRawKey(WebPkiSupportedAlgorithms);

impl AnyRawKey {
    fn verify(&self, m: &[u8], c: &CertificateDer<'_>, d: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, Error> {
        verify_tls13_signature_with_raw_key(m, &SubjectPublicKeyInfoDer::from(c.as_ref()), d, &self.0)
    }
}

macro_rules! signature_methods {
    () => {
        fn verify_tls12_signature(&self, _: &[u8], _: &CertificateDer<'_>, _: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, Error> {
            Err(Error::General("TLS 1.2 is not allowed".into()))
        }
        fn verify_tls13_signature(&self, m: &[u8], c: &CertificateDer<'_>, d: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, Error> {
            self.verify(m, c, d)
        }
        fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
            self.0.supported_schemes()
        }
        fn requires_raw_public_keys(&self) -> bool {
            true
        }
    };
}
impl ServerCertVerifier for AnyRawKey {
    fn verify_server_cert(&self, _: &CertificateDer<'_>, _: &[CertificateDer<'_>], _: &ServerName<'_>, _: &[u8], _: UnixTime) -> Result<ServerCertVerified, Error> {
        Ok(ServerCertVerified::assertion())
    }
    signature_methods!();
}
impl ClientCertVerifier for AnyRawKey {
    fn root_hint_subjects(&self) -> &[DistinguishedName] {
        &[]
    }
    fn verify_client_cert(&self, _: &CertificateDer<'_>, _: &[CertificateDer<'_>], _: UnixTime) -> Result<ClientCertVerified, Error> {
        Ok(ClientCertVerified::assertion())
    }
    signature_methods!();
}

fn certified(identity: &[u8]) -> Result<Arc<CertifiedKey>> {
    let key = provider::sign::any_supported_type(&PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(identity.to_vec())))?;
    let spki = key.public_key().context("no public key")?;
    let cert = CertificateDer::from(spki.as_ref().to_vec());
    Ok(Arc::new(CertifiedKey::new(vec![cert], key)))
}

pub async fn dial(conn: &Connection, identity: &[u8]) -> Result<Stream> {
    let (send, recv) = conn.open_bi().await?;
    dial_over(Box::pin(tokio::io::join(recv, send)), identity).await
}
pub async fn accept(conn: &Connection, identity: &[u8]) -> Result<Stream> {
    let (send, recv) = conn.accept_bi().await?;
    accept_over(Box::pin(tokio::io::join(recv, send)), identity).await
}

/// The viewer's side of the session.
pub async fn dial_over(io: Io, identity: &[u8]) -> Result<Stream> {
    let p = inner_provider();
    let mut c = ClientConfig::builder_with_provider(p.clone())
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(AnyRawKey(p.signature_verification_algorithms)))
        .with_client_cert_resolver(Arc::new(rustls::client::AlwaysResolvesClientRawPublicKeys::new(certified(identity)?)));
    c.enable_sni = false;
    c.resumption = rustls::client::Resumption::disabled();
    let s = TlsConnector::from(Arc::new(c)).connect(ServerName::try_from("twin-manager")?, io).await?;
    check(TlsStream::Client(s))
}

/// The shared device's side of the session.
pub async fn accept_over(io: Io, identity: &[u8]) -> Result<Stream> {
    let p = inner_provider();
    let mut c = ServerConfig::builder_with_provider(p.clone())
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .with_client_cert_verifier(Arc::new(AnyRawKey(p.signature_verification_algorithms)))
        .with_cert_resolver(Arc::new(rustls::server::AlwaysResolvesServerRawPublicKeys::new(certified(identity)?)));
    c.send_tls13_tickets = 0;
    let s = TlsAcceptor::from(Arc::new(c)).accept(io).await?;
    check(TlsStream::Server(s))
}

/// Configuration already guarantees this; refuse to continue if that ever regresses.
fn check(s: Stream) -> Result<Stream> {
    let c = s.get_ref().1;
    ensure!(
        c.negotiated_key_exchange_group().map(|g| g.name()) == Some(NamedGroup::secp384r1MLKEM1024),
        "connection is not post-quantum"
    );
    Ok(s)
}

/// SHA-384 of the key the peer proved it holds during the handshake.
pub fn peer_key(s: &Stream) -> Result<String> {
    let c = s.get_ref().1.peer_certificates().and_then(|c| c.first()).context("peer sent no key")?;
    Ok(fingerprint(c))
}
fn fingerprint(key: &[u8]) -> String {
    HEXLOWER.encode(digest::digest(&digest::SHA384, key).as_ref())
}

const INTRO_LABEL: &[u8] = b"twin-manager introduction v1\0";
/// Seconds.
const INTRO_TTL: u64 = 30 * 24 * 60 * 60;

/// A paired viewer's signed word for another one. It only makes a device ask its owner about pairing;
/// it never opens anything by itself.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Intro {
    /// Public key of the one who vouches, base64.
    by: String,
    /// Unix time.
    until: u64,
    signature: String,
}

impl Intro {
    /// `key` is the newcomer's, as from [`peer_key`].
    pub fn new(identity: &[u8], key: &str) -> Result<Self> {
        let by = certified(identity)?.cert[0].to_vec();
        let until = now() + INTRO_TTL;
        let k = signature::PqdsaKeyPair::from_pkcs8(&signature::ML_DSA_87_SIGNING, identity)?;
        let mut s = vec![0; k.algorithm().signature_len()];
        let n = k.sign(&Self::text(key, until), &mut s)?;
        Ok(Self { by: BASE64.encode(&by), until, signature: BASE64.encode(&s[..n]) })
    }
    fn text(key: &str, until: u64) -> Vec<u8> {
        [INTRO_LABEL, key.as_bytes(), &until.to_be_bytes()].concat()
    }
    /// The key, like [`peer_key`], of the one who really signed this for `key`. Whether that one is
    /// trusted, and [`Self::expired`], is for the caller to check.
    pub fn signer(&self, key: &str) -> Option<String> {
        let by = BASE64.decode(self.by.as_bytes()).ok()?;
        let s = BASE64.decode(self.signature.as_bytes()).ok()?;
        signature::UnparsedPublicKey::new(&signature::ML_DSA_87, &by).verify(&Self::text(key, self.until), &s).ok()?;
        Some(fingerprint(&by))
    }
    pub fn expired(&self) -> bool {
        self.until < now()
    }
}
fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// One-time pairing code: where to connect, plus a 384-bit secret. It is useless once used.
#[derive(Clone)]
pub struct PairCode {
    pub address: EndpointId,
    pub secret: [u8; SECRET_LEN],
}

impl PairCode {
    pub fn new(address: EndpointId) -> Result<Self> {
        let mut secret = [0; SECRET_LEN];
        aws_lc_rs::rand::fill(&mut secret)?;
        Ok(Self { address, secret })
    }
    pub fn encode(&self) -> String {
        let mut b = self.address.as_bytes().to_vec();
        b.extend(self.secret);
        format!("TM1{}", BASE32_NOPAD.encode(&b))
    }
    pub fn decode(s: &str) -> Result<Self> {
        let s: String = s.chars().filter(|c| c.is_ascii_alphanumeric()).collect::<String>().to_uppercase();
        let Some(b) = s.strip_prefix("TM1").and_then(|s| BASE32_NOPAD.decode(s.as_bytes()).ok()) else {
            bail!("That is not a pairing code");
        };
        ensure!(b.len() == 32 + SECRET_LEN, "The pairing code is incomplete");
        Ok(Self { address: EndpointId::from_bytes(b[..32].try_into()?)?, secret: b[32..].try_into()? })
    }

    fn mac(&self, s: &Stream, host: bool) -> Result<(hmac::Key, Vec<u8>)> {
        // Tied to this exact TLS session, so a machine in the middle cannot pass a proof along.
        let out = [0u8; 48];
        let e = match s {
            TlsStream::Client(s) => s.get_ref().1.export_keying_material(out, EXPORT_LABEL, None)?,
            TlsStream::Server(s) => s.get_ref().1.export_keying_material(out, EXPORT_LABEL, None)?,
        };
        let mut m = if host { b"host".to_vec() } else { b"view".to_vec() };
        m.extend(e);
        Ok((hmac::Key::new(hmac::HMAC_SHA384, &self.secret), m))
    }
    pub fn prove(&self, s: &Stream, host: bool) -> Result<String> {
        let (k, m) = self.mac(s, host)?;
        Ok(HEXLOWER.encode(hmac::sign(&k, &m).as_ref()))
    }
    pub fn verify(&self, s: &Stream, host: bool, proof: &str) -> bool {
        let Ok((k, m)) = self.mac(s, host) else { return false };
        HEXLOWER.decode(proof.as_bytes()).is_ok_and(|p| hmac::verify(&k, &m, &p).is_ok())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    /// Stands where Cloudflare does: passes everything on, keeps a copy, and can change a byte.
    async fn session(change: Option<usize>) -> (Result<Vec<u8>>, Vec<u8>) {
        let (a, a2) = tokio::io::duplex(1 << 16);
        let (b, b2) = tokio::io::duplex(1 << 16);
        let seen = Arc::new(Mutex::new(vec![]));
        let copy = seen.clone();
        tokio::spawn(async move {
            let ((mut ar, mut aw), (mut br, mut bw)) = (tokio::io::split(a2), tokio::io::split(b2));
            let one = async |r: &mut (dyn AsyncRead + Unpin + Send), w: &mut (dyn AsyncWrite + Unpin + Send), from_host: bool| {
                let (mut buf, mut n) = (vec![0; 4096], 0);
                while let Ok(l) = r.read(&mut buf).await && l > 0 {
                    if from_host && let Some(c) = change && (n..n + l).contains(&c) {
                        buf[c - n] ^= 1;
                    }
                    n += l;
                    copy.lock().unwrap().extend(&buf[..l]);
                    if w.write_all(&buf[..l]).await.is_err() {
                        break;
                    }
                }
            };
            tokio::join!(one(&mut ar, &mut bw, false), one(&mut br, &mut aw, true));
        });
        let (viewer, host) = (generate_identity().unwrap(), generate_identity().unwrap());
        let host = tokio::spawn(async move {
            let mut s = accept_over(Box::pin(b), &host).await?;
            s.write_all(&b"what is on the screen ".repeat(1000)).await?;
            s.shutdown().await?;
            anyhow::Ok(())
        });
        let got = async {
            let mut got = vec![];
            dial_over(Box::pin(a), &viewer).await?.read_to_end(&mut got).await?;
            Ok(got)
        }
        .await;
        host.abort();
        let seen = seen.lock().unwrap().clone();
        (got, seen)
    }

    #[test]
    fn introductions() {
        let (a, b) = (generate_identity().unwrap(), generate_identity().unwrap());
        let key = |i: &[u8]| fingerprint(&certified(i).unwrap().cert[0]);
        let i = Intro::new(&a, &key(&b)).unwrap();
        assert_eq!(i.signer(&key(&b)), Some(key(&a)));
        assert!(!i.expired());
        // Not for anybody else, no longer than signed, and nobody else's word.
        assert_eq!(i.signer(&key(&a)), None);
        assert_eq!(Intro { until: i.until + 1, ..i.clone() }.signer(&key(&b)), None);
        assert_eq!(Intro { by: Intro::new(&b, &key(&b)).unwrap().by, ..i.clone() }.signer(&key(&b)), None);
        assert!(Intro { until: 1, ..i }.expired());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn whoever_carries_it_sees_and_changes_nothing() {
        let (got, seen) = session(None).await;
        assert_eq!(got.unwrap(), b"what is on the screen ".repeat(1000));
        assert!(seen.len() > 22_000 && !seen.windows(8).any(|w| b"what is on the screen ".windows(8).any(|p| p == w)));
        // Anywhere in what the host sends: the handshake, or the picture near the end.
        for at in [60, 3000, 12_000, 30_000] {
            assert!(session(Some(at)).await.0.is_err(), "{at}");
        }
    }
}
