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
        let mut c = Client(Box::new(TcpStream::connect(s.at).await.unwrap()));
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

/// B18.
#[cfg(feature = "tls")]
#[tokio::test]
async fn tls_uses_the_certificate_of_the_server() {
    use rustls::pki_types::{CertificateDer, ServerName, pem::PemObject as _};
    use sparkles_runtime::sparkles_tls::Profile;
    use sparkles_runtime::tls::{Certs, ServerTls, Sessions};

    let dir = tempfile::tempdir().unwrap();
    let st = AppState::new(dir.path(), StoreOptions::default(), Duration::from_secs(30)).unwrap();
    let st = Arc::new(st);
    load(&st.attach("t", DbType::Mem, None).unwrap(), DATA);
    st.set_phase(Phase::Ready);
    let certs = Certs::open(
        Profile::default(),
        &certificate("server-cert.pem"),
        &certificate("server-key.pem"),
    )
    .unwrap();
    let sessions = Sessions::new(ServerTls::new(certs, None).unwrap());
    let s = Bolt::over(st, Some(dir), Some("t"), Transport::Tls(sessions)).await;

    let mut roots = rustls::RootCertStore::empty();
    let ca = CertificateDer::from_pem_file(certificate("ca.pem")).unwrap();
    roots.add(ca).unwrap();
    let mut client = rustls::ClientConfig::builder()
        .with_root_certificates(roots)
        .with_no_client_auth();
    // the listener names no protocol
    client.alpn_protocols = Vec::new();
    let connector = tokio_rustls::TlsConnector::from(Arc::new(client));
    let socket = TcpStream::connect(s.at).await.unwrap();
    let name = ServerName::try_from("localhost").unwrap();
    let tls = connector.connect(name, socket).await.unwrap();
    assert_eq!(tls.get_ref().1.alpn_protocol(), None);
    let mut c = Client::open(Box::new(tls)).await;
    c.hello().await;
    c.ask(0x6A, vec![auth("none", &[])]).await.success();
    assert_eq!(c.one(person_count()).await, 4);

    // a client without TLS gets no answer
    let mut plain = TcpStream::connect(s.at).await.unwrap();
    plain
        .write_all(&[0x60, 0x60, 0xB0, 0x17, 0, 0, 4, 5, 0, 0, 0, 0, 0, 0, 0, 0])
        .await
        .unwrap();
    let mut out = Vec::new();
    let _ = plain.read_to_end(&mut out).await;
    assert_ne!(out.first_chunk::<4>(), Some(&[0, 0, 4, 5]));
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
