//! Native TLS for `serve --tls-cert FILE --tls-key FILE` (rustls with the aws-lc-rs
//! provider; the versions, key exchange and cipher suites of a [`Profile`]; HTTP/2 and
//! HTTP/1.1 negotiated through ALPN).
//!
//! Most deployments terminate TLS at a reverse proxy; this is for those that do not.
//! The certificate chain and key are PEM files. They are read again on SIGHUP and when
//! either file's modification time changes (checked every [`WATCH_INTERVAL`]), so a
//! renewal by an ACME client needs no restart; a pair that does not load (a missing
//! file, a key that does not match the certificate) keeps the one in use.
//!
//! The accept loop never waits for a handshake: each runs in a task of its own, at most
//! [`MAX_HANDSHAKES`] at once and each for at most [`HANDSHAKE_TIMEOUT`], and finished
//! connections reach the server through a channel.

use crate::auth::Peer;
use crate::transport::{Accept, Admission, Permit};
use anyhow::{Context, Result, bail};
use arc_swap::ArcSwap;
use parking_lot::Mutex;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use rustls::server::{ClientHello, ResolvesServerCert, ServerConfig};
use rustls::sign::CertifiedKey;
use sparkles_tls::Profile;
use sparkles_tls::client_auth::{ClientAuth, VerifiedCert};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::TlsAcceptor;
use tokio_rustls::server::TlsStream;

/// A handshake that has not finished after this long is dropped.
pub const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
/// Handshakes in progress at most; further connections wait to be accepted.
pub const MAX_HANDSHAKES: usize = 1024;
/// How often the certificate and key files are checked for changes.
pub const WATCH_INTERVAL: Duration = Duration::from_secs(60);
/// Finished handshakes waiting for the server to take them.
const QUEUE: usize = 256;

/// Read a PEM certificate chain and private key, and check that they belong together and
/// fit `profile`.
pub fn load_pair(profile: Profile, cert: &Path, key: &Path) -> Result<CertifiedKey> {
    let chain: Vec<CertificateDer<'static>> = CertificateDer::pem_file_iter(cert)
        .with_context(|| format!("reading the TLS certificate {}", cert.display()))?
        .collect::<Result<_, _>>()
        .with_context(|| format!("{}: invalid PEM", cert.display()))?;
    if chain.is_empty() {
        bail!("{}: no certificate in the file", cert.display());
    }
    let key = PrivateKeyDer::from_pem_file(key)
        .with_context(|| format!("reading the TLS private key {}", key.display()))?;
    let pair = CertifiedKey::from_der(chain, key, &profile.provider()).map_err(|e| {
        anyhow::anyhow!(
            "the TLS key does not fit the certificate {}: {e}",
            cert.display()
        )
    })?;
    if let Some(scheme) = profile.required_signature()
        && pair.key.choose_scheme(&[scheme]).is_none()
    {
        bail!(
            "{}: the TLS profile {profile} needs a certificate with a {scheme:?} key",
            cert.display()
        );
    }
    Ok(pair)
}

fn mtime(p: &Path) -> Option<SystemTime> {
    std::fs::metadata(p).and_then(|m| m.modified()).ok()
}

/// The certificate the server presents, swapped whole when the files change.
#[derive(Debug)]
pub struct Certs {
    profile: Profile,
    cert: PathBuf,
    key: PathBuf,
    current: ArcSwap<CertifiedKey>,
    /// modification times of the files the current pair was read from
    stamp: Mutex<(Option<SystemTime>, Option<SystemTime>)>,
}

impl Certs {
    /// Load the pair (an error stops the server before it binds).
    pub fn open(profile: Profile, cert: &Path, key: &Path) -> Result<Arc<Certs>> {
        let stamp = (mtime(cert), mtime(key));
        let pair = load_pair(profile, cert, key)?;
        Ok(Arc::new(Certs {
            profile,
            cert: cert.to_path_buf(),
            key: key.to_path_buf(),
            current: ArcSwap::from_pointee(pair),
            stamp: Mutex::new(stamp),
        }))
    }

    /// Read the files again; on error the pair in use stays.
    pub fn reload(&self) -> Result<()> {
        let stamp = (mtime(&self.cert), mtime(&self.key));
        let pair = load_pair(self.profile, &self.cert, &self.key)?;
        self.current.store(Arc::new(pair));
        *self.stamp.lock() = stamp;
        Ok(())
    }

    /// Reload when either file's modification time changed; `None` when neither did.
    pub fn reload_if_changed(&self) -> Option<Result<()>> {
        let now = (mtime(&self.cert), mtime(&self.key));
        if *self.stamp.lock() == now {
            return None;
        }
        let r = self.reload();
        if r.is_err() {
            // a pair caught halfway through a renewal is retried at the next check, but a
            // broken one is not reported every minute
            *self.stamp.lock() = now;
        }
        Some(r)
    }

    /// The size of an RSA key too small for CNSA (`None`: the key is large enough or of
    /// another algorithm).
    pub fn weak_rsa_bits(&self) -> Option<usize> {
        let pair = self.current.load();
        sparkles_tls::x509::Certificate::parse(pair.cert.first()?)
            .ok()?
            .rsa_bits
            .filter(|b| *b < sparkles_tls::client_auth::DEFAULT_MIN_RSA_BITS)
    }

    /// The end-entity certificate in use (tests).
    #[cfg(test)]
    pub fn leaf(&self) -> CertificateDer<'static> {
        self.current.load().cert[0].clone()
    }
}

impl ResolvesServerCert for Certs {
    fn resolve(&self, _: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        Some(self.current.load_full())
    }
}

/// What the HTTPS listener serves with.
#[derive(Clone)]
pub struct ServerTls {
    config: Arc<ServerConfig>,
    client_auth: Option<Arc<ClientAuth>>,
}

impl ServerTls {
    /// The certificates of `certs` under their profile, ALPN `h2` then `http/1.1`, and
    /// client certificates verified by `client_auth`.
    pub fn new(certs: Arc<Certs>, client_auth: Option<Arc<ClientAuth>>) -> Result<ServerTls> {
        let profile = certs.profile;
        let builder = ServerConfig::builder_with_provider(profile.provider())
            .with_protocol_versions(profile.versions())
            .context("TLS protocol versions")?;
        let mut c = match &client_auth {
            Some(auth) => builder.with_client_cert_verifier(auth.clone()),
            None => builder.with_no_client_auth(),
        }
        .with_cert_resolver(certs);
        if client_auth.is_some() {
            // a resumed session would skip the certificate and its revocation check
            c.session_storage = Arc::new(rustls::server::NoServerSessionStorage {});
            c.send_tls13_tickets = 0;
        }
        c.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
        Ok(ServerTls {
            config: Arc::new(c),
            client_auth,
        })
    }
}

/// Opens TLS sessions on accepted sockets for a protocol other than HTTP.
#[derive(Clone)]
pub struct Sessions {
    acceptor: TlsAcceptor,
    client_auth: Option<Arc<ClientAuth>>,
}

impl Sessions {
    /// The certificates, the profile and the client authentication of `tls`, without
    /// ALPN protocols.
    pub fn new(tls: ServerTls) -> Sessions {
        let mut config = ServerConfig::clone(&tls.config);
        config.alpn_protocols.clear();
        Sessions {
            acceptor: TlsAcceptor::from(Arc::new(config)),
            client_auth: tls.client_auth,
        }
    }

    /// Run the handshake. The caller limits its time.
    pub async fn open(
        &self,
        socket: TcpStream,
        from: SocketAddr,
    ) -> std::io::Result<(TlsStream<TcpStream>, Peer)> {
        let tls = self.acceptor.accept(socket).await?;
        match peer(&tls, from, self.client_auth.clone()) {
            Some(peer) => Ok((tls, peer)),
            None => Err(std::io::Error::other("unreadable client certificate")),
        }
    }
}

/// The SHA-256 of a certificate's `SubjectPublicKeyInfo` (RFC 5280 §4.1, RFC 7469),
/// which names a replication peer in the static roster.
pub fn extract_spki_sha256(cert_der: &[u8]) -> Option<[u8; 32]> {
    sparkles_tls::x509::spki_sha256(cert_der)
}

/// A TCP listener whose connections are TLS sessions, for [`crate::transport::serve`].
pub struct TlsListener {
    rx: tokio::sync::mpsc::Receiver<(TlsStream<TcpStream>, Peer, Permit)>,
}

impl TlsListener {
    /// Accept on `tcp` and run handshakes in the background. The background task ends
    /// when the listener is dropped (the server stopped accepting). `admission` counts a
    /// connection before its handshake.
    pub fn new(tcp: TcpListener, tls: ServerTls, admission: Admission) -> TlsListener {
        let (tx, rx) = tokio::sync::mpsc::channel(QUEUE);
        let acceptor = TlsAcceptor::from(tls.config);
        let permits = Arc::new(tokio::sync::Semaphore::new(MAX_HANDSHAKES));
        tokio::spawn(async move {
            let mut tcp = tcp;
            loop {
                let Ok(permit) = permits.clone().acquire_owned().await else {
                    return;
                };
                let (stream, addr) = tokio::select! {
                    // axum's accept: connection errors are skipped, others wait a second
                    a = axum::serve::Listener::accept(&mut tcp) => a,
                    () = tx.closed() => return,
                };
                let Some(admitted) = admission.admit(Some(addr.ip())) else {
                    continue;
                };
                let (acceptor, tx) = (acceptor.clone(), tx.clone());
                let client_auth = tls.client_auth.clone();
                tokio::spawn(async move {
                    let _permit = permit;
                    match tokio::time::timeout(HANDSHAKE_TIMEOUT, acceptor.accept(stream)).await {
                        Ok(Ok(tls)) => match peer(&tls, addr, client_auth) {
                            Some(peer) => {
                                let _ = tx.send((tls, peer, admitted)).await;
                            }
                            None => {
                                tracing::debug!(target: "sparkles::tls", "unreadable client certificate from {addr}")
                            }
                        },
                        Ok(Err(e)) => {
                            tracing::debug!(target: "sparkles::tls", "TLS handshake with {addr} failed: {e}")
                        }
                        Err(_) => {
                            tracing::debug!(target: "sparkles::tls", "TLS handshake with {addr} timed out")
                        }
                    }
                });
            }
        });
        TlsListener { rx }
    }
}

/// The peer of a finished handshake; `None` when its verified certificate cannot be read,
/// which must not turn into a connection without one.
fn peer(
    tls: &TlsStream<TcpStream>,
    addr: SocketAddr,
    client_auth: Option<Arc<ClientAuth>>,
) -> Option<Peer> {
    let chain = tls.get_ref().1.peer_certificates().unwrap_or_default();
    if chain.is_empty() {
        return Some(Peer::Tls(addr, None));
    }
    Some(Peer::Tls(
        addr,
        Some(VerifiedCert::new(chain, client_auth?)?),
    ))
}

impl Accept for TlsListener {
    type Io = TlsStream<TcpStream>;

    async fn accept(&mut self) -> (Self::Io, Peer, Permit) {
        match self.rx.recv().await {
            Some(c) => c,
            // the accept task ended (it cannot while this receiver lives): accept nothing
            None => std::future::pending().await,
        }
    }
}

fn report(what: &str, result: Result<()>) {
    match result {
        Ok(()) => tracing::info!(target: "sparkles::tls", "{what} reloaded"),
        Err(e) => tracing::error!(target: "sparkles::tls", "{what} not reloaded: {e:#}"),
    }
}

const CERTIFICATE: &str = "TLS certificate";
const CRLS: &str = "client certificate revocation lists";

/// Reload the certificate, the key and the CRLs on SIGHUP, and when their files change.
pub fn spawn_reload(certs: Arc<Certs>, client_auth: Option<Arc<ClientAuth>>) {
    let client_auth = client_auth.filter(|a| a.has_crls());
    let watched = (certs.clone(), client_auth.clone());
    tokio::spawn(async move {
        let mut t = tokio::time::interval(WATCH_INTERVAL);
        t.tick().await;
        loop {
            t.tick().await;
            if let Some(r) = watched.0.reload_if_changed() {
                report(CERTIFICATE, r);
            }
            if let Some(r) = watched.1.as_ref().and_then(|a| a.reload_if_changed()) {
                report(CRLS, r.map_err(Into::into));
            }
        }
    });
    // registered before the task starts, so that no SIGHUP after this call is missed
    #[cfg(unix)]
    let hup = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::hangup());
    #[cfg(unix)]
    tokio::spawn(async move {
        let Ok(mut hup) = hup else {
            tracing::warn!(target: "sparkles::tls", "cannot listen for SIGHUP: TLS certificate reload on signal disabled");
            return;
        };
        while hup.recv().await.is_some() {
            report(CERTIFICATE, certs.reload());
            if let Some(a) = &client_auth {
                report(CRLS, a.reload().map_err(Into::into));
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transport::{Limits, Stats};

    const CA: &str = include_str!("tls/testdata/ca.pem");
    const CERT_A: &str = include_str!("tls/testdata/cert-a.pem");
    const KEY_A: &str = include_str!("tls/testdata/key-a.pem");
    const CERT_B: &str = include_str!("tls/testdata/cert-b.pem");
    const KEY_B: &str = include_str!("tls/testdata/key-b.pem");

    fn write(dir: &Path, name: &str, text: &str) -> PathBuf {
        let p = dir.join(name);
        std::fs::write(&p, text).unwrap();
        p
    }

    fn der(pem: &str) -> CertificateDer<'static> {
        CertificateDer::from_pem_slice(pem.as_bytes()).unwrap()
    }

    #[test]
    fn pairs_must_match() {
        let d = tempfile::tempdir().unwrap();
        let (ca, ka) = (
            write(d.path(), "a.pem", CERT_A),
            write(d.path(), "a.key", KEY_A),
        );
        let kb = write(d.path(), "b.key", KEY_B);
        load_pair(Profile::default(), &ca, &ka).unwrap();
        let e = load_pair(Profile::default(), &ca, &kb)
            .unwrap_err()
            .to_string();
        assert!(e.contains("does not fit"), "{e}");
        let empty = write(d.path(), "empty.pem", "");
        assert!(load_pair(Profile::default(), &empty, &ka).is_err());
        assert!(load_pair(Profile::default(), &d.path().join("missing.pem"), &ka).is_err());
        // a certificate where the key belongs
        assert!(load_pair(Profile::default(), &ca, &ca).is_err());
    }

    #[test]
    fn reload_keeps_the_old_pair_on_error() {
        let d = tempfile::tempdir().unwrap();
        let cert = write(d.path(), "c.pem", CERT_A);
        let key = write(d.path(), "k.pem", KEY_A);
        let certs = Certs::open(Profile::default(), &cert, &key).unwrap();
        assert_eq!(certs.leaf(), der(CERT_A));
        assert!(certs.reload_if_changed().is_none());
        // a renewal caught halfway: the new certificate with the old key
        std::fs::write(&cert, CERT_B).unwrap();
        assert!(certs.reload().is_err());
        assert_eq!(certs.leaf(), der(CERT_A));
        std::fs::write(&key, KEY_B).unwrap();
        certs.reload().unwrap();
        assert_eq!(certs.leaf(), der(CERT_B));
    }

    /// A server over TLS on 127.0.0.1 answering `/` with the HTTP version it saw.
    async fn serve(certs: Arc<Certs>, auth: Option<Arc<ClientAuth>>) -> SocketAddr {
        let tcp = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = tcp.local_addr().unwrap();
        let (limits, stats) = (Limits::default(), Arc::new(Stats::default()));
        let admission = Admission::new(&limits, stats.clone(), Box::new(|_| false));
        let l = TlsListener::new(tcp, ServerTls::new(certs, auth).unwrap(), admission);
        let app = axum::Router::new()
            .route(
                "/",
                axum::routing::get(
                    |axum::extract::ConnectInfo(p): axum::extract::ConnectInfo<Peer>,
                     req: axum::extract::Request| async move {
                        let tls = matches!(p, Peer::Tls(..));
                        format!("{:?} {tls}", req.version())
                    },
                ),
            )
            .route(
                "/cert",
                axum::routing::get(
                    |axum::extract::ConnectInfo(p): axum::extract::ConnectInfo<Peer>| async move {
                        p.client_cert().map_or("none".into(), |c| c.cert.subject())
                    },
                ),
            );
        tokio::spawn(async move {
            crate::transport::serve(l, app, limits, stats, std::future::pending())
                .await
                .unwrap()
        });
        addr
    }

    fn client(h2: bool) -> reqwest::Client {
        let b = reqwest::Client::builder()
            .tls_certs_only([reqwest::Certificate::from_pem(CA.as_bytes()).unwrap()])
            .tls_info(true);
        if h2 {
            b.http2_prior_knowledge()
        } else {
            b.http1_only()
        }
        .build()
        .unwrap()
    }

    fn peer_cert(r: &reqwest::Response) -> Vec<u8> {
        r.extensions()
            .get::<reqwest::tls::TlsInfo>()
            .and_then(|i| i.peer_certificate())
            .unwrap()
            .to_vec()
    }

    #[tokio::test]
    async fn serves_http1_and_http2_and_reloads() {
        let d = tempfile::tempdir().unwrap();
        let cert = write(d.path(), "c.pem", CERT_A);
        let key = write(d.path(), "k.pem", KEY_A);
        let certs = Certs::open(Profile::default(), &cert, &key).unwrap();
        let addr = serve(certs.clone(), None).await;
        let url = format!("https://localhost:{}/", addr.port());
        let r = client(false).get(&url).send().await.unwrap();
        assert_eq!(r.version(), reqwest::Version::HTTP_11);
        assert_eq!(peer_cert(&r), der(CERT_A).to_vec());
        assert_eq!(r.text().await.unwrap(), "HTTP/1.1 true");
        let r = client(true).get(&url).send().await.unwrap();
        assert_eq!(r.version(), reqwest::Version::HTTP_2);
        assert_eq!(r.text().await.unwrap(), "HTTP/2.0 true");
        // a renewal: new connections get the new certificate
        std::fs::write(&cert, CERT_B).unwrap();
        std::fs::write(&key, KEY_B).unwrap();
        certs.reload().unwrap();
        let r = client(false).get(&url).send().await.unwrap();
        assert_eq!(peer_cert(&r), der(CERT_B).to_vec());
        // plain HTTP on the TLS port gets no answer
        let plain = reqwest::Client::new()
            .get(format!("http://127.0.0.1:{}/", addr.port()))
            .send()
            .await;
        assert!(plain.is_err());
    }

    #[tokio::test]
    async fn a_stalled_handshake_does_not_block_others() {
        let d = tempfile::tempdir().unwrap();
        let certs = Certs::open(
            Profile::default(),
            &write(d.path(), "c.pem", CERT_A),
            &write(d.path(), "k.pem", KEY_A),
        )
        .unwrap();
        let addr = serve(certs, None).await;
        // connections that never send a ClientHello
        let mut idle = Vec::new();
        for _ in 0..8 {
            idle.push(TcpStream::connect(addr).await.unwrap());
        }
        let r = tokio::time::timeout(
            Duration::from_secs(5),
            client(false)
                .get(format!("https://localhost:{}/", addr.port()))
                .send(),
        )
        .await
        .expect("a handshake waited for idle connections")
        .unwrap();
        assert!(r.status().is_success());
    }

    #[tokio::test]
    async fn a_client_certificate_reaches_the_request() {
        use sparkles_tls::client_auth::ClientAuthOptions;
        let data = |f: &str| {
            Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("../sparkles-tls/testdata/{f}"))
        };
        let certs = Certs::open(
            Profile::default(),
            &data("server.pem"),
            &data("server-key.pem"),
        )
        .unwrap();
        let open = |required| {
            let options = ClientAuthOptions {
                required,
                ..ClientAuthOptions::new(data("ca.pem"))
            };
            ClientAuth::open(options, Profile::default().provider()).unwrap()
        };
        let client = |identity: Option<&str>| {
            let tls = sparkles_tls::ClientOptions {
                ca: Some(data("ca.pem")),
                identity: identity.map(data),
                ..Default::default()
            };
            reqwest::Client::builder()
                .tls_backend_preconfigured(tls.load().unwrap().config())
                .build()
                .unwrap()
        };
        let get = async |c: reqwest::Client, addr: SocketAddr| {
            let url = format!("https://localhost:{}/cert", addr.port());
            c.get(url).send().await?.text().await
        };
        let optional = serve(certs.clone(), Some(open(false))).await;
        assert_eq!(get(client(None), optional).await.unwrap(), "none");
        let subject = get(client(Some("card.pem")), optional).await.unwrap();
        assert!(subject.contains("DOE.JANE.Q.1234567890"), "{subject}");
        let required = serve(certs, Some(open(true))).await;
        assert!(get(client(None), required).await.is_err());
        assert_eq!(
            get(client(Some("software.pem")), required).await.unwrap(),
            "CN=jane"
        );
    }

    #[test]
    fn spki_sha256_extraction_is_deterministic_and_distinct() {
        let a = extract_spki_sha256(der(CERT_A).as_ref()).expect("CERT_A SPKI");
        let a2 = extract_spki_sha256(der(CERT_A).as_ref()).expect("CERT_A SPKI repeat");
        let b = extract_spki_sha256(der(CERT_B).as_ref()).expect("CERT_B SPKI");
        assert_eq!(a, a2);
        assert_ne!(a, b);
        assert!(extract_spki_sha256(&[]).is_none());
        assert!(extract_spki_sha256(&der(CERT_A).as_ref()[..12]).is_none());
    }
}
