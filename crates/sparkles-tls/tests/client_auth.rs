//! Handshakes in memory between each profile and each kind of client certificate.

use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName};
use rustls::{ClientConfig, ClientConnection, NamedGroup, RootCertStore, ServerConfig};
use rustls::{ProtocolVersion, ServerConnection};
use sparkles_tls::Profile;
use sparkles_tls::client_auth::{ClientAuth, ClientAuthOptions, CrlMode, VerifiedCert};
use std::path::{Path, PathBuf};
use std::sync::Arc;

fn data(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("testdata")
        .join(name)
}

fn identity(cert: &str, key: &str) -> (Vec<CertificateDer<'static>>, PrivateKeyDer<'static>) {
    let chain = CertificateDer::pem_file_iter(data(cert))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    (chain, PrivateKeyDer::from_pem_file(data(key)).unwrap())
}

fn client(profile: Profile, ca: &str, cert: Option<&str>) -> ClientConfig {
    let mut roots = RootCertStore::empty();
    roots
        .add(CertificateDer::from_pem_file(data(ca)).unwrap())
        .unwrap();
    let b = ClientConfig::builder_with_provider(profile.provider())
        .with_protocol_versions(profile.versions())
        .unwrap()
        .with_root_certificates(roots);
    match cert {
        Some(pem) => {
            let (chain, key) = identity(pem, pem);
            b.with_client_auth_cert(chain, key).unwrap()
        }
        None => b.with_no_client_auth(),
    }
}

fn server(profile: Profile, cert: &str, key: &str, auth: Option<Arc<ClientAuth>>) -> ServerConfig {
    let b = ServerConfig::builder_with_provider(profile.provider())
        .with_protocol_versions(profile.versions())
        .unwrap();
    let b = match auth {
        Some(auth) => b.with_client_cert_verifier(auth),
        None => b.with_no_client_auth(),
    };
    let (chain, key) = identity(cert, key);
    b.with_single_cert(chain, key).unwrap()
}

fn handshake(
    client: ClientConfig,
    server: ServerConfig,
) -> Result<(ClientConnection, ServerConnection), rustls::Error> {
    let name = ServerName::try_from("localhost").unwrap();
    let mut c = ClientConnection::new(Arc::new(client), name)?;
    let mut s = ServerConnection::new(Arc::new(server))?;
    while c.is_handshaking() || s.is_handshaking() || c.wants_write() || s.wants_write() {
        let mut buf = Vec::new();
        while c.wants_write() {
            c.write_tls(&mut buf).unwrap();
        }
        let mut r = &buf[..];
        while !r.is_empty() {
            s.read_tls(&mut r).unwrap();
            s.process_new_packets()?;
        }
        let mut buf = Vec::new();
        while s.wants_write() {
            s.write_tls(&mut buf).unwrap();
        }
        let mut r = &buf[..];
        while !r.is_empty() {
            c.read_tls(&mut r).unwrap();
            c.process_new_packets()?;
        }
    }
    Ok((c, s))
}

fn plain(c: Profile, s: Profile) -> Result<(NamedGroup, ProtocolVersion), rustls::Error> {
    let (c, _) = handshake(
        client(c, "ca.pem", None),
        server(s, "server.pem", "server-key.pem", None),
    )?;
    Ok((
        c.negotiated_key_exchange_group().unwrap().name(),
        c.protocol_version().unwrap(),
    ))
}

#[test]
fn profiles_negotiate_their_groups() {
    use NamedGroup::*;
    use Profile::*;
    const V13: ProtocolVersion = ProtocolVersion::TLSv1_3;
    for (c, s, group) in [
        (Hybrid, Hybrid, X25519MLKEM768),
        (HybridOnly, HybridOnly, X25519MLKEM768),
        (PostQuantum, PostQuantum, MLKEM1024),
        // a peer that only does ML-KEM or only elliptic curves reaches the default
        (PostQuantum, Hybrid, MLKEM1024),
        (Hybrid, PostQuantum, MLKEM1024),
        (Classical, Hybrid, secp384r1),
        (Hybrid, Classical, secp384r1),
        (Legacy, Hybrid, X25519MLKEM768),
    ] {
        assert_eq!(plain(c, s).unwrap(), (group, V13), "{c} to {s}");
    }
    for (c, s) in [
        (Classical, HybridOnly),
        (Classical, PostQuantum),
        (HybridOnly, Classical),
        // the server's elliptic-curve certificate is outside the suite
        (Cnsa2, Hybrid),
    ] {
        assert!(plain(c, s).is_err(), "{c} to {s}");
    }
}

/// A probe of a loopback address accepts the certificate of an unknown CA and still
/// presents its own.
#[test]
fn a_loopback_client_accepts_any_server() {
    let tls = sparkles_tls::ClientOptions {
        identity: Some(data("software.pem")),
        ..Default::default()
    }
    .load()
    .unwrap();
    assert!(tls.has_identity());
    let server = || {
        let auth = ClientAuth::open(
            ClientAuthOptions {
                required: true,
                ..ClientAuthOptions::new(data("ca.pem"))
            },
            Profile::default().provider(),
        )
        .unwrap();
        server(
            Profile::default(),
            "server.pem",
            "server-key.pem",
            Some(auth),
        )
    };
    assert!(handshake(tls.config(), server()).is_err());
    let (_, s) = handshake(tls.loopback_config(), server()).unwrap();
    assert!(s.peer_certificates().is_some());
}

#[test]
fn tls12_is_refused_outside_legacy() {
    let tls12 = || {
        let mut roots = RootCertStore::empty();
        roots
            .add(CertificateDer::from_pem_file(data("ca.pem")).unwrap())
            .unwrap();
        ClientConfig::builder_with_provider(Profile::Legacy.provider())
            .with_protocol_versions(&[&rustls::version::TLS12])
            .unwrap()
            .with_root_certificates(roots)
            .with_no_client_auth()
    };
    for p in Profile::ALL {
        let r = handshake(tls12(), server(p, "server.pem", "server-key.pem", None));
        assert_eq!(r.is_ok(), p == Profile::Legacy, "{p}");
    }
}

#[test]
fn cnsa2_uses_ml_kem_1024_and_ml_dsa_87_on_both_sides() {
    let auth = ClientAuth::open(
        ClientAuthOptions {
            required: true,
            ..ClientAuthOptions::new(data("ml-dsa-ca.pem"))
        },
        Profile::Cnsa2.provider(),
    )
    .unwrap();
    let (c, s) = handshake(
        client(Profile::Cnsa2, "ml-dsa-ca.pem", Some("ml-dsa-client.pem")),
        server(
            Profile::Cnsa2,
            "ml-dsa-server.pem",
            "ml-dsa-server-key.pem",
            Some(auth),
        ),
    )
    .unwrap();
    assert_eq!(
        c.negotiated_key_exchange_group().unwrap().name(),
        NamedGroup::MLKEM1024
    );
    assert_eq!(
        c.negotiated_cipher_suite().unwrap().suite(),
        rustls::CipherSuite::TLS13_AES_256_GCM_SHA384
    );
    assert_eq!(s.peer_certificates().unwrap().len(), 1);
}

fn auth(f: impl FnOnce(&mut ClientAuthOptions)) -> std::io::Result<Arc<ClientAuth>> {
    let mut o = ClientAuthOptions::new(data("ca.pem"));
    f(&mut o);
    ClientAuth::open(o, Profile::Hybrid.provider())
}

/// The certificate a server with `auth` sees from a client with `cert`.
fn connect(auth: &Arc<ClientAuth>, cert: Option<&str>) -> Result<Arc<VerifiedCert>, String> {
    let (_, s) = handshake(
        client(Profile::Hybrid, "ca.pem", cert),
        server(
            Profile::Hybrid,
            "server.pem",
            "server-key.pem",
            Some(auth.clone()),
        ),
    )
    .map_err(|e| e.to_string())?;
    VerifiedCert::new(s.peer_certificates().unwrap_or_default(), auth.clone())
        .ok_or_else(|| "no certificate".to_string())
}

#[test]
fn a_required_certificate_is_required() {
    let optional = auth(|_| {}).unwrap();
    assert_eq!(connect(&optional, None).unwrap_err(), "no certificate");
    assert!(connect(&optional, Some("software.pem")).unwrap().valid());
    let required = auth(|o| o.required = true).unwrap();
    assert_ne!(connect(&required, None).unwrap_err(), "no certificate");
    assert!(connect(&required, Some("software.pem")).unwrap().valid());
    // of another CA
    assert!(connect(&optional, Some("ml-dsa-client.pem")).is_err());
}

#[test]
fn small_rsa_keys_need_to_be_allowed() {
    let default = auth(|_| {}).unwrap();
    assert!(connect(&default, Some("rsa2048.pem")).is_err());
    assert!(connect(&default, Some("rsa3072.pem")).is_ok());
    let small = auth(|o| o.min_rsa_bits = 2048).unwrap();
    assert!(connect(&small, Some("rsa2048.pem")).is_ok());
    assert!(auth(|o| o.min_rsa_bits = 1024).is_err());
}

#[test]
fn a_required_crl_must_cover_the_chain_and_be_current() {
    let with = |mode: CrlMode, names: &[&str]| {
        let a = auth(|o| {
            o.crl_mode = mode;
            o.crls = names.iter().map(|n| data(n)).collect();
        })
        .unwrap();
        connect(&a, Some("card.pem")).is_ok()
    };
    use CrlMode::*;
    assert!(with(Require, &["root.crl", "current.crl"]));
    assert!(!with(Require, &["root.crl", "revoked.crl"]));
    assert!(!with(Require, &["root.crl", "expired.crl"]));
    // no CRL of the root, or of the issuing CA
    assert!(!with(Require, &["current.crl"]));
    assert!(!with(Require, &["root.crl"]));
    // the newest CRL counts whatever the order
    assert!(!with(Require, &["root.crl", "current.crl", "revoked.crl"]));
    assert!(!with(Require, &["revoked.crl", "current.crl", "root.crl"]));

    assert!(with(BestEffort, &["expired.crl"]));
    assert!(with(BestEffort, &["root.crl"]));
    assert!(!with(BestEffort, &["revoked.crl"]));
}

#[test]
fn unreadable_crls_stop_the_server_from_starting() {
    let dir = tempfile::tempdir().unwrap();
    let open = |path: &Path| auth(|o| o.crls = vec![path.to_path_buf()]);
    assert!(open(&dir.path().join("missing.crl")).is_err());
    // an empty directory would check nothing
    assert!(open(dir.path()).is_err());
    std::fs::write(dir.path().join("broken.crl"), "not a CRL").unwrap();
    assert!(open(dir.path()).is_err());
}

#[test]
fn a_reload_reaches_open_connections() {
    let dir = tempfile::tempdir().unwrap();
    let put = |from: &str, to: &str| std::fs::copy(data(from), dir.path().join(to)).unwrap();
    put("root.crl", "root.crl");
    put("current.crl", "issuing.crl");
    std::fs::write(dir.path().join("README"), "ignored").unwrap();
    let a = auth(|o| o.crls = vec![dir.path().to_path_buf()]).unwrap();
    let card = connect(&a, Some("card.pem")).unwrap();
    let software = connect(&a, Some("software.pem")).unwrap();
    assert!(card.valid() && software.valid());
    assert!(a.reload_if_changed().is_none());

    put("revoked.crl", "issuing.crl");
    a.reload_if_changed().unwrap().unwrap();
    assert!(!card.valid());
    assert!(software.valid());
    assert!(connect(&a, Some("card.pem")).is_err());

    // a broken file keeps the CRLs in use, and is reported once
    std::fs::write(dir.path().join("issuing.crl"), "damaged").unwrap();
    assert!(a.reload_if_changed().unwrap().is_err());
    assert!(a.reload_if_changed().is_none());
    assert!(!card.valid());
    assert!(software.valid());
}
