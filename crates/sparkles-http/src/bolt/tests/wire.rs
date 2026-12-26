//! TLS, WebSockets and hostile input (B2, B17 and B18).

use super::*;
use futures_util::{SinkExt as _, StreamExt as _};
use tokio_tungstenite::tungstenite;

/// B2.
#[tokio::test]
async fn a_version_is_agreed() {
    let s = Bolt::new().await;
    for (offer, chosen) in [
        ([0, 8, 8, 5], [0, 0, 8, 5]),
        ([0, 3, 7, 5], [0, 0, 6, 5]),
        ([0, 0, 4, 5], [0, 0, 4, 5]),
        ([0, 0, 5, 5], [0; 4]),
        ([0, 2, 4, 4], [0; 4]),
        ([0, 0, 0, 3], [0; 4]),
        ([0, 0, 1, 0xFF], [0, 0, 1, 0xFF]),
    ] {
        let mut c = Client(Box::new(TcpStream::connect(s.at).await.unwrap()), 0);
        assert_eq!(c.offer(offer).await, chosen);
        if chosen == [0; 4] {
            assert!(c.closed().await);
        }
    }
}

/// B17 over a real socket. The driver's own tests have the rest.
#[tokio::test]
async fn hostile_input_ends_the_connection() {
    let s = Bolt::new().await;
    let nested = [vec![0x91; 65], vec![0xC0]].concat();
    for body in [
        // a list that claims 2^32 - 1 elements
        vec![0xD6, 0xFF, 0xFF, 0xFF, 0xFF, 0x01],
        nested,
        vec![0xCC],
    ] {
        let mut c = s.client().await;
        // RUN with the parameter `x`
        let mut m = vec![0xB3, 0x10, 0x81, b'1', 0xA1, 0x81, b'x'];
        m.extend(body);
        m.push(0xA0);
        let mut framed = u16::try_from(m.len()).unwrap().to_be_bytes().to_vec();
        framed.extend(m);
        framed.extend([0, 0]);
        c.0.write_all(&framed).await.unwrap();
        assert_eq!(c.reply().await.code(), "InvalidFormat");
        assert!(c.closed().await);
    }
    // a message above the ceiling
    let mut c = s.client().await;
    let long = text(&"x".repeat(2 << 20));
    let bytes = message(&Structure {
        tag: 0x10,
        fields: vec![long, dict(NONE), dict(NONE)],
    });
    let _ = c.0.write_all(&bytes).await;
    assert!(c.closed().await);
    assert_eq!(s.client().await.one("RETURN 1").await, 1);
}

#[cfg(feature = "tls")]
fn certificate(name: &str) -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../sparkles-runtime/src/tls/testdata/mtls")
        .join(name)
}

#[cfg(feature = "tls")]
fn tls_data(name: &str) -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../sparkles-tls/testdata")
        .join(name)
}

/// A server with TLS and the dataset `t`.
#[cfg(feature = "tls")]
async fn with_tls(certs: Arc<sparkles_runtime::tls::Certs>) -> Bolt {
    use sparkles_runtime::tls::{ServerTls, Sessions};
    let dir = tempfile::tempdir().unwrap();
    let st = AppState::new(dir.path(), StoreOptions::default(), Duration::from_secs(30)).unwrap();
    let st = Arc::new(st);
    load(&st.attach("t", DbType::Mem, None).unwrap(), DATA);
    st.set_phase(Phase::Ready);
    let sessions = Sessions::new(ServerTls::new(certs, None).unwrap());
    Bolt::over(st, Some(dir), Some("t"), Transport::Tls(sessions)).await
}

/// Open a TLS session as a client with `profile` that trusts the certificate file `ca`.
#[cfg(feature = "tls")]
async fn tls_client(
    s: &Bolt,
    profile: sparkles_runtime::sparkles_tls::Profile,
    ca: &std::path::Path,
) -> std::io::Result<tokio_rustls::client::TlsStream<TcpStream>> {
    use rustls::pki_types::{CertificateDer, ServerName, pem::PemObject as _};
    let mut roots = rustls::RootCertStore::empty();
    roots
        .add(CertificateDer::from_pem_file(ca).unwrap())
        .unwrap();
    let client = rustls::ClientConfig::builder_with_provider(profile.provider())
        .with_protocol_versions(profile.versions())
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth();
    let connector = tokio_rustls::TlsConnector::from(Arc::new(client));
    let socket = TcpStream::connect(s.at).await.unwrap();
    let name = ServerName::try_from("localhost").unwrap();
    connector.connect(name, socket).await
}

#[cfg(feature = "tls")]
async fn counts_people(io: impl Wire + 'static) {
    let mut c = Client::open(Box::new(io)).await;
    c.hello().await;
    c.ask(0x6A, vec![auth("none", &[])]).await.success();
    assert_eq!(c.one(person_count()).await, 4);
}

/// B18.
#[cfg(feature = "tls")]
#[tokio::test]
async fn tls_uses_the_certificate_of_the_server() {
    use sparkles_runtime::sparkles_tls::Profile;
    use sparkles_runtime::tls::Certs;
    let files = tempfile::tempdir().unwrap();
    let (cert, key) = (files.path().join("cert.pem"), files.path().join("key.pem"));
    std::fs::copy(certificate("server-cert.pem"), &cert).unwrap();
    std::fs::copy(certificate("server-key.pem"), &key).unwrap();
    let certs = Certs::open(Profile::default(), &cert, &key).unwrap();
    let s = with_tls(certs.clone()).await;
    let old_ca = certificate("ca.pem");
    let tls = tls_client(&s, Profile::default(), &old_ca).await.unwrap();
    // the listener names no protocol
    assert_eq!(tls.get_ref().1.alpn_protocol(), None);
    counts_people(tls).await;

    // a client without TLS gets no answer
    let mut plain = TcpStream::connect(s.at).await.unwrap();
    plain
        .write_all(&[0x60, 0x60, 0xB0, 0x17, 0, 0, 4, 5, 0, 0, 0, 0, 0, 0, 0, 0])
        .await
        .unwrap();
    let mut out = Vec::new();
    let _ = plain.read_to_end(&mut out).await;
    assert_ne!(out.first_chunk::<4>(), Some(&[0, 0, 4, 5]));

    // a renewed certificate, here of another authority, is for new connections
    std::fs::copy(tls_data("server.pem"), &cert).unwrap();
    std::fs::copy(tls_data("server-key.pem"), &key).unwrap();
    certs.reload().unwrap();
    assert!(tls_client(&s, Profile::default(), &old_ca).await.is_err());
    let new_ca = tls_data("ca.pem");
    counts_people(tls_client(&s, Profile::default(), &new_ca).await.unwrap()).await;
}

/// B18 with the CNSA 2.0 profile.
#[cfg(feature = "tls")]
#[tokio::test]
async fn the_tls_profile_holds_for_bolt() {
    use sparkles_runtime::sparkles_tls::Profile;
    use sparkles_runtime::tls::Certs;
    let (cert, key) = (
        tls_data("ml-dsa-server.pem"),
        tls_data("ml-dsa-server-key.pem"),
    );
    let s = with_tls(Certs::open(Profile::Cnsa2, &cert, &key).unwrap()).await;
    let ca = tls_data("ml-dsa-ca.pem");
    assert!(tls_client(&s, Profile::Classical, &ca).await.is_err());
    counts_people(tls_client(&s, Profile::Cnsa2, &ca).await.unwrap()).await;
}

async fn websocket(
    at: SocketAddr,
    host: &str,
    origin: Option<&str>,
) -> Result<tokio_tungstenite::WebSocketStream<TcpStream>, u16> {
    let mut b = tungstenite::http::Request::get(format!("ws://{at}/"))
        .header("host", host)
        .header("connection", "Upgrade")
        .header("upgrade", "websocket")
        .header("sec-websocket-version", "13")
        .header("sec-websocket-key", "dGhlIHNhbXBsZSBub25jZQ==");
    if let Some(o) = origin {
        b = b.header("origin", o);
    }
    let socket = TcpStream::connect(at).await.unwrap();
    match tokio_tungstenite::client_async(b.body(()).unwrap(), socket).await {
        Ok((ws, _)) => Ok(ws),
        Err(tungstenite::Error::Http(r)) => Err(r.status().as_u16()),
        Err(e) => panic!("{e}"),
    }
}

/// The byte stream of the binary frames.
fn stream(ws: tokio_tungstenite::WebSocketStream<TcpStream>) -> tokio::io::DuplexStream {
    let (near, far) = tokio::io::duplex(1 << 16);
    let (mut to, mut from) = ws.split();
    let (mut read, mut write) = tokio::io::split(far);
    tokio::spawn(async move {
        while let Some(Ok(m)) = from.next().await {
            if m.is_binary() && write.write_all(&m.into_data()).await.is_err() {
                break;
            }
        }
    });
    tokio::spawn(async move {
        // small frames, whose ends fall anywhere
        let mut part = [0; 7];
        while let Ok(n @ 1..) = read.read(&mut part).await {
            let m = tungstenite::Message::binary(part[..n].to_vec());
            if to.send(m).await.is_err() {
                break;
            }
        }
    });
    near
}

/// B16 without a browser.
#[tokio::test]
async fn a_page_connects_from_an_allowed_origin() {
    let s = Bolt::with(|st| st.cors_origins = vec!["https://browser.example".into()]).await;
    let host = s.at.to_string();
    let own = format!("http://{host}");
    for origin in [None, Some(&*own), Some("https://browser.example")] {
        let ws = websocket(s.at, &host, origin).await.unwrap();
        let mut c = Client::open(Box::new(stream(ws))).await;
        c.hello().await;
        c.ask(0x6A, vec![auth("none", &[])]).await.success();
        assert_eq!(c.one(person_count()).await, 4);
    }
    let refused = websocket(s.at, &host, Some("https://evil.example")).await;
    assert_eq!(refused.err(), Some(403));
    let refused = websocket(s.at, "rebound.example", None).await;
    assert_eq!(refused.err(), Some(421));
}
