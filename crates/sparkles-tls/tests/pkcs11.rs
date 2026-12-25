//! Handshakes with a key on a software token. They need SoftHSM and OpenSC's
//! `pkcs11-tool`, so they are ignored unless asked for:
//!
//! ```sh
//! SPARKLES_TEST_SOFTHSM=/path/to/libsofthsm2.so \
//!   mbx test -p sparkles-tls --features pkcs11 --test pkcs11 -- --ignored
//! ```
#![cfg(all(unix, feature = "pkcs11"))]

use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName};
use rustls::{ClientConnection, ServerConfig, ServerConnection};
use sparkles_tls::client_auth::{ClientAuth, ClientAuthOptions, VerifiedCert};
use sparkles_tls::{ClientOptions, Profile};
use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use zeroize::Zeroizing;

const PIN: &str = "123456";

fn data(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("testdata")
        .join(name)
}

fn run(cmd: &mut Command) {
    let out = cmd.output().unwrap_or_else(|e| panic!("{cmd:?}: {e}"));
    assert!(
        out.status.success(),
        "{cmd:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// Connect to a server that requires a certificate, and return the one it verified.
fn connect(options: &ClientOptions) -> Arc<VerifiedCert> {
    let auth = ClientAuth::open(
        ClientAuthOptions {
            required: true,
            // a token sends its certificate alone, so the issuer must be trusted
            ..ClientAuthOptions::new(data("issuing.pem"))
        },
        Profile::default().provider(),
    )
    .unwrap();
    let chain = CertificateDer::pem_file_iter(data("server.pem"))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    let key = PrivateKeyDer::from_pem_file(data("server-key.pem")).unwrap();
    let server = ServerConfig::builder_with_provider(Profile::default().provider())
        .with_protocol_versions(Profile::default().versions())
        .unwrap()
        .with_client_cert_verifier(auth.clone())
        .with_single_cert(chain, key)
        .unwrap();
    let name = ServerName::try_from("localhost").unwrap();
    let mut c = ClientConnection::new(Arc::new(options.load().unwrap().config()), name).unwrap();
    let mut s = ServerConnection::new(Arc::new(server)).unwrap();
    while c.is_handshaking() || s.is_handshaking() {
        let mut buf = Vec::new();
        while c.wants_write() {
            c.write_tls(&mut buf).unwrap();
        }
        let mut r = &buf[..];
        while !r.is_empty() {
            s.read_tls(&mut r).unwrap();
            s.process_new_packets().unwrap();
        }
        buf.clear();
        while s.wants_write() {
            s.write_tls(&mut buf).unwrap();
        }
        let mut r = &buf[..];
        while !r.is_empty() {
            c.read_tls(&mut r).unwrap();
            c.process_new_packets().unwrap();
        }
    }
    VerifiedCert::new(s.peer_certificates().unwrap(), auth).unwrap()
}

#[test]
#[ignore = "needs SoftHSM and pkcs11-tool"]
fn keys_on_a_token_sign_handshakes() {
    // SoftHSM finds its configuration through the environment, so the test runs again in a
    // child process that starts with the variable set.
    const CHILD: &str = "SPARKLES_TEST_PKCS11_DIR";
    // The parent writes a random value to this file and to the variable, which shows the
    // child that the tokens it initializes are in the parent's fixture.
    const MARKER: &str = "pkcs11-fixture";
    const OWNER: &str = "SPARKLES_TEST_PKCS11_NONCE";
    let config = |dir: &Path| format!("directories.tokendir = {}/tokens\n", dir.display());
    let Some(dir) = std::env::var_os(CHILD).map(PathBuf::from) else {
        let dir = tempfile::tempdir().unwrap();
        let conf = dir.path().join("softhsm2.conf");
        std::fs::create_dir(dir.path().join("tokens")).unwrap();
        std::fs::write(&conf, config(dir.path())).unwrap();
        let nonce = format!("{:016x}", RandomState::new().build_hasher().finish());
        std::fs::write(dir.path().join(MARKER), &nonce).unwrap();
        let out = Command::new(std::env::current_exe().unwrap())
            .args([
                "--ignored",
                "--exact",
                "keys_on_a_token_sign_handshakes",
                "--nocapture",
            ])
            .env(CHILD, dir.path())
            .env(OWNER, &nonce)
            .env("SOFTHSM2_CONF", &conf)
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            out.status.success() && stdout.contains("1 passed"),
            "{stdout}{}",
            String::from_utf8_lossy(&out.stderr)
        );
        return;
    };
    let nonce = std::env::var(OWNER).expect("the parent test names its fixture");
    assert!(!nonce.is_empty());
    assert_eq!(std::fs::read_to_string(dir.join(MARKER)).unwrap(), nonce);
    let conf = dir.join("softhsm2.conf");
    assert_eq!(
        std::env::var_os("SOFTHSM2_CONF").as_deref(),
        Some(conf.as_os_str())
    );
    assert_eq!(std::fs::read_to_string(&conf).unwrap(), config(&dir));
    let module = PathBuf::from(
        std::env::var_os("SPARKLES_TEST_SOFTHSM").expect("SPARKLES_TEST_SOFTHSM is not set"),
    );
    let tool = || {
        let mut c = Command::new("pkcs11-tool");
        c.arg("--module").arg(&module);
        c
    };
    run(tool().args([
        "--init-token",
        "--slot-index",
        "0",
        "--label",
        "cards",
        "--so-pin",
        "12345678",
    ]));
    run(tool().args([
        "--init-pin",
        "--token-label",
        "cards",
        "--so-pin",
        "12345678",
        "--pin",
        PIN,
    ]));
    for (id, name) in [("01", "card"), ("02", "rsa3072")] {
        let pem = data(&format!("{name}.pem"));
        let cert = dir.join("cert.der");
        std::fs::write(&cert, CertificateDer::from_pem_file(&pem).unwrap()).unwrap();
        let key = dir.join("key.der");
        std::fs::write(
            &key,
            PrivateKeyDer::from_pem_file(&pem).unwrap().secret_der(),
        )
        .unwrap();
        for (kind, file) in [("cert", &cert), ("privkey", &key)] {
            run(tool()
                .args(["--token-label", "cards", "--login", "--pin", PIN])
                .args([
                    "--id",
                    id,
                    "--label",
                    name,
                    "--type",
                    kind,
                    "--write-object",
                ])
                .arg(file));
        }
    }
    let options = |uri: &str, pin: &str| ClientOptions {
        ca: Some(data("ca.pem")),
        pkcs11_module: Some(module.clone()),
        pkcs11_uri: Some(uri.into()),
        pin: Some(Zeroizing::new(pin.into())),
        ..Default::default()
    };
    let card = connect(&options("pkcs11:token=cards;id=%01", PIN));
    assert!(card.cert.subject().contains("DOE.JANE.Q.1234567890"));
    assert_eq!(card.cert.rsa_bits, None);
    let rsa = connect(&options("pkcs11:token=cards;object=rsa3072", PIN));
    assert_eq!(rsa.cert.rsa_bits, Some(3072));
    // both certificates match, so the error names them
    let e = options("pkcs11:token=cards", PIN).load().unwrap_err();
    assert!(e.to_string().contains("rsa3072"), "{e}");
    assert!(options("pkcs11:token=other", PIN).load().is_err());
    assert!(
        options("pkcs11:token=cards;id=%01", "000000")
            .load()
            .is_err()
    );
}
