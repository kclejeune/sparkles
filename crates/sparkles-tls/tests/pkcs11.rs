//! Software-token handshakes need SoftHSM, OpenSC's `pkcs11-tool` and OpenSSL.
//! Set SPARKLES_BIN to the built CLI to exercise `sparkles server ready` too.
//!
//! ```sh
//! SPARKLES_TEST_SOFTHSM=/path/to/libsofthsm2.so \
//!   mbx test -p sparkles-tls --features pkcs11 --test pkcs11 -- --nocapture
//! ```
#![cfg(all(unix, feature = "pkcs11"))]

use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName};
use rustls::{ClientConnection, ServerConfig, ServerConnection, SignatureScheme, StreamOwned};
use sparkles_tls::client_auth::{ClientAuth, ClientAuthOptions};
use sparkles_tls::{ClientOptions, Profile};
use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};
use std::io::{Read, Write};
use std::net::TcpListener;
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

/// Advertise just one client signature scheme so a fallback cannot mask a
/// broken mechanism. The server's own certificate still uses its normal provider.
fn server(issuer: &Path, scheme: SignatureScheme, legacy: bool) -> ServerConnection {
    let profile = if legacy {
        Profile::Legacy
    } else {
        Profile::default()
    };
    let mut provider = profile.provider();
    let algorithms = &mut Arc::make_mut(&mut provider).signature_verification_algorithms;
    let index = algorithms
        .mapping
        .iter()
        .position(|(s, _)| *s == scheme)
        .unwrap();
    algorithms.mapping = &algorithms.mapping[index..=index];
    let auth = ClientAuth::open(
        ClientAuthOptions {
            required: true,
            ..ClientAuthOptions::new(issuer)
        },
        provider,
    )
    .unwrap();
    let chain = CertificateDer::pem_file_iter(data("server.pem"))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    let key = PrivateKeyDer::from_pem_file(data("server-key.pem")).unwrap();
    let tls12 = [&rustls::version::TLS12];
    let server = ServerConfig::builder_with_provider(profile.provider())
        .with_protocol_versions(if legacy { &tls12 } else { profile.versions() })
        .unwrap()
        .with_client_cert_verifier(auth)
        .with_single_cert(chain, key)
        .unwrap();
    ServerConnection::new(Arc::new(server)).unwrap()
}

fn connect(options: &ClientOptions, scheme: SignatureScheme, issuer: &Path, expected: &Path) {
    let mut s = server(issuer, scheme, options.profile == Profile::Legacy);
    let name = ServerName::try_from("localhost").unwrap();
    let mut c = ClientConnection::new(Arc::new(options.load().unwrap().config()), name).unwrap();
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
    assert_eq!(
        s.peer_certificates().unwrap(),
        &[CertificateDer::from_pem_file(expected).unwrap()]
    );
    println!("verified {scheme:?}");
}

fn cli(binary: &Path, module: &Path, dir: &Path) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("https://{}", listener.local_addr().unwrap());
    let ping = || {
        let mut c = Command::new(binary);
        c.env("HOME", dir)
            .env("XDG_CONFIG_HOME", dir)
            .env("NO_PROXY", "127.0.0.1")
            .env_remove("SPARKLES_TLS_IDENTITY")
            .env_remove("SPARKLES_TLS_PROFILE")
            .env("SPARKLES_TLS_PKCS11_PIN", PIN)
            .env_remove("SPARKLES_TLS_PKCS11_URI")
            .args(["server", "ready", "--server", &url, "--tls-pkcs11-module"])
            .arg(module);
        c
    };
    let conflict = ping()
        .arg("--tls-identity")
        .arg(data("card.pem"))
        .output()
        .unwrap();
    assert_eq!(conflict.status.code(), Some(2));
    let err = String::from_utf8_lossy(&conflict.stderr);
    assert!(
        err.contains("--tls-identity") && err.contains("--tls-pkcs11-module"),
        "{err}"
    );

    let peer = std::thread::spawn(move || {
        let (socket, _) = listener.accept().unwrap();
        socket
            .set_read_timeout(Some(std::time::Duration::from_secs(10)))
            .unwrap();
        let server = server(
            &data("issuing.pem"),
            SignatureScheme::ECDSA_NISTP256_SHA256,
            false,
        );
        let mut stream = StreamOwned::new(server, socket);
        let mut request = [0; 25];
        stream.read_exact(&mut request).unwrap();
        assert_eq!(&request, b"GET /api/v1/server/ready ");
        assert_eq!(
            stream.conn.peer_certificates().unwrap(),
            &[CertificateDer::from_pem_file(data("card.pem")).unwrap()]
        );
        stream
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n")
            .unwrap();
        stream.flush().unwrap();
    });
    run(ping().args(["--tls-pkcs11-uri", "pkcs11:token=cards;id=%01"]));
    peer.join().unwrap();
    println!("verified SoftHSM CLI handshake and identity conflict");
}

// The existing P-256 and RSA fixtures share an issuer whose key was discarded.
fn p384(dir: &Path) {
    let request = || {
        let mut c = Command::new("openssl");
        c.current_dir(dir)
            .args(["req", "-new", "-nodes", "-newkey", "ec"])
            .args(["-pkeyopt", "ec_paramgen_curve:P-384"]);
        c
    };
    run(request()
        .args(["-x509", "-subj", "/CN=fixture CA", "-keyout", "ca.key"])
        .args([
            "-out",
            "issuer.pem",
            "-addext",
            "basicConstraints=critical,CA:TRUE",
        ]));
    run(request()
        .args(["-subj", "/CN=P384", "-keyout", "p384.key"])
        .args(["-out", "client.csr"]));
    std::fs::write(dir.join("client.ext"), "extendedKeyUsage=clientAuth\n").unwrap();
    run(Command::new("openssl")
        .current_dir(dir)
        .args(["x509", "-req", "-in", "client.csr", "-set_serial", "2"])
        .args(["-CA", "issuer.pem", "-CAkey", "ca.key"])
        .args(["-extfile", "client.ext", "-out", "p384.pem"]));
}

#[test]
fn keys_on_a_token_sign_handshakes() {
    let Some(module) = std::env::var_os("SPARKLES_TEST_SOFTHSM").map(PathBuf::from) else {
        eprintln!("Set SPARKLES_TEST_SOFTHSM to run the software-token handshakes");
        return;
    };
    assert!(
        module.is_absolute() && module.is_file(),
        "missing SoftHSM module {module:?}"
    );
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
            .args(["--exact", "keys_on_a_token_sign_handshakes", "--nocapture"])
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
        for line in stdout.lines().filter(|l| l.starts_with("verified ")) {
            println!("{line}");
        }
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
    let serial = provision(&dir, &module);
    handshakes(&dir, &module, &serial);
    if let Some(bin) = std::env::var_os("SPARKLES_BIN") {
        cli(Path::new(&bin), &module, &dir);
    }
}

fn provision(dir: &Path, module: &Path) -> String {
    let tool = || {
        let mut c = Command::new("pkcs11-tool");
        c.arg("--module").arg(module);
        c
    };
    let init = |label: &str| {
        run(Command::new("softhsm2-util").args([
            "--init-token",
            "--free",
            "--label",
            label,
            "--so-pin",
            "12345678",
            "--pin",
            PIN,
        ]))
    };
    init("cards");
    let slots = Command::new("softhsm2-util")
        .arg("--show-slots")
        .output()
        .unwrap();
    let slots = String::from_utf8(slots.stdout).unwrap();
    let serial = slots
        .lines()
        .filter_map(|line| line.trim().strip_prefix("Serial number:"))
        .map(str::trim)
        .find(|s| !s.is_empty())
        .expect("initialized token serial");
    init("solo");
    p384(dir);
    for (token, id, name, pem) in [
        ("cards", "01", "card", data("card.pem")),
        ("cards", "02", "rsa3072", data("rsa3072.pem")),
        ("cards", "03", "p384", dir.join("p384.pem")),
        ("cards", "04", "orphan", data("software.pem")),
        ("solo", "01", "card", data("card.pem")),
        ("solo", "04", "orphan", data("software.pem")),
    ] {
        let write = |kind: &str, label: &str, bytes: &[u8]| {
            let der = dir.join("object.der");
            std::fs::write(&der, bytes).unwrap();
            run(tool()
                .args(["--token-label", token, "--login", "--pin", PIN])
                .args([
                    "--id",
                    id,
                    "--label",
                    label,
                    "--type",
                    kind,
                    "--write-object",
                ])
                .arg(der));
        };
        write("cert", name, &CertificateDer::from_pem_file(&pem).unwrap());
        if name != "orphan" {
            let key = if name == "p384" {
                dir.join("p384.key")
            } else {
                pem
            };
            write(
                "privkey",
                &format!("{name}-key"),
                PrivateKeyDer::from_pem_file(key).unwrap().secret_der(),
            );
        }
    }
    serial.to_owned()
}

fn handshakes(dir: &Path, module: &Path, serial: &str) {
    let options = |uri: &str, pin: &str| ClientOptions {
        ca: Some(data("ca.pem")),
        pkcs11_module: Some(module.to_owned()),
        pkcs11_uri: Some(uri.into()),
        pin: Some(Zeroizing::new(pin.into())),
        ..Default::default()
    };
    let issuer = data("issuing.pem");
    let card = options("pkcs11:token=cards;id=%01", PIN);
    connect(
        &card,
        SignatureScheme::ECDSA_NISTP256_SHA256,
        &issuer,
        &data("card.pem"),
    );
    let mut rsa = options("pkcs11:token=cards;object=rsa3072;type=cert", PIN);
    for scheme in [
        SignatureScheme::RSA_PSS_SHA256,
        SignatureScheme::RSA_PSS_SHA384,
        SignatureScheme::RSA_PSS_SHA512,
    ] {
        connect(&rsa, scheme, &issuer, &data("rsa3072.pem"));
    }
    rsa.profile = Profile::Legacy;
    for scheme in [
        SignatureScheme::RSA_PKCS1_SHA256,
        SignatureScheme::RSA_PKCS1_SHA384,
        SignatureScheme::RSA_PKCS1_SHA512,
    ] {
        connect(&rsa, scheme, &issuer, &data("rsa3072.pem"));
    }
    let path = dir.join("pin");
    std::fs::write(&path, format!("{PIN}\r\n")).unwrap();
    let mut ec = ClientOptions {
        pkcs11_module: None,
        pin: None,
        pkcs11_uri: Some(format!(
            "pkcs11:serial={serial};object=p384-key;type=private?module-path={}&pin-source=file://{}",
            module.display(),
            path.display()
        )),
        ..card.clone()
    };
    connect(
        &ec,
        SignatureScheme::ECDSA_NISTP384_SHA384,
        &dir.join("issuer.pem"),
        &dir.join("p384.pem"),
    );
    ec.pkcs11_module = Some(module.to_owned());
    ec.pkcs11_uri = Some("pkcs11:token=cards;id=%01?pin-value=12345%36".into());
    connect(
        &ec,
        SignatureScheme::ECDSA_NISTP256_SHA256,
        &issuer,
        &data("card.pem"),
    );
    for (uri, expected) in [
        ("pkcs11:token=cards", "rsa3072"),
        ("pkcs11:token=cards;type=private", "several private keys"),
        ("pkcs11:token=other", "no token matches"),
        ("pkcs11:serial=wrong", "no token matches"),
        ("pkcs11:token=cards;object=card;id=%02", "no certificate"),
        ("pkcs11:token=cards;id=%04", "no private key"),
        (
            "pkcs11:token=cards;object=card;type=private",
            "no private key",
        ),
        ("pkcs11:?module-path=/other", "conflicts"),
    ] {
        let e = options(uri, PIN).load().unwrap_err();
        assert!(e.to_string().contains(expected), "{uri}: {e}");
    }
    let wrong = options("pkcs11:token=cards;id=%01", "000000")
        .load()
        .unwrap_err();
    assert!(wrong.to_string().contains("PIN is wrong"), "{wrong}");
    assert!(!wrong.to_string().contains("000000"));
    let second = options("pkcs11:token=cards;id=%02", "000000")
        .load()
        .unwrap_err();
    assert!(
        second.to_string().contains("previous PIN failure"),
        "{second}"
    );
    println!("verified token, object and PIN errors across independent clients");

    // A different token has one key but two certificates. Only the key's
    // certificate should be considered, even without an object label or id.
    connect(
        &options("pkcs11:token=solo;type=private", PIN),
        SignatureScheme::ECDSA_NISTP256_SHA256,
        &issuer,
        &data("card.pem"),
    );
    println!("verified private key selection without an object label");
}

#[test]
fn invalid_identity_configuration() {
    let mut options = ClientOptions {
        pkcs11_uri: Some("pkcs11:token=cards".into()),
        ..Default::default()
    };
    assert!(
        options
            .load()
            .unwrap_err()
            .to_string()
            .contains("needs its module")
    );
    options.pkcs11_module = Some(data("missing.so"));
    assert!(options.load().unwrap_err().to_string().contains("loading"));
    options.identity = Some(data("card.pem"));
    assert!(
        options
            .load()
            .unwrap_err()
            .to_string()
            .contains("cannot be used together")
    );
}
