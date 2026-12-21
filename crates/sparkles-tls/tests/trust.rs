#![cfg(target_os = "linux")]

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;

#[test]
fn trust_store_selection() {
    // The parent never changes its environment or relies on test execution order.
    if let Ok(mode) = std::env::var("SPARKLES_TEST_TRUST_MODE") {
        if mode == "empty directory list" {
            for error in [
                sparkles_tls::fallback_roots().err(),
                sparkles_tls::fallback_der().err(),
                sparkles_tls::fallback_config().err(),
            ] {
                let error =
                    error.expect("empty SSL_CERT_DIR must be rejected before client construction");
                assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput);
                assert!(error.to_string().contains("SSL_CERT_DIR"));
            }
            return;
        }
        let roots: Vec<_> = sparkles_tls::fallback_roots().unwrap().collect();
        let expected =
            mode == "default" && rustls_native_certs::load_native_certs().certs.is_empty();
        assert_eq!(!roots.is_empty(), expected, "{mode}");
        assert_eq!(sparkles_tls::fallback_der().unwrap().count(), roots.len());
        let config = sparkles_tls::fallback_config().unwrap();
        assert_eq!(config.is_some(), expected);
        if let Some(config) = config {
            assert!(std::ptr::eq(
                config,
                sparkles_tls::fallback_config().unwrap().unwrap()
            ));
        }
        let result = reqwest::Client::builder().tls_certs_merge(roots).build();
        assert_eq!(
            result.is_ok(),
            matches!(mode.as_str(), "private" | "default"),
            "{mode}"
        );
        return;
    }
    let fixture =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../sparkles-runtime/src/tls/testdata/ca.pem");
    let tmp = tempfile::tempdir().unwrap();
    let missing = tmp.path().join("missing");
    let empty = tmp.path().join("empty");
    std::fs::write(&empty, []).unwrap();
    let certs = tmp.path().join("certs");
    std::fs::create_dir(&certs).unwrap();
    let malformed = tmp.path().join("malformed");
    std::fs::write(
        &malformed,
        "-----BEGIN CERTIFICATE-----\n?\n-----END CERTIFICATE-----\n",
    )
    .unwrap();
    let unreadable = tmp.path().join("private");
    std::fs::copy(&fixture, &unreadable).unwrap();
    std::fs::set_permissions(&unreadable, std::fs::Permissions::from_mode(0o000)).unwrap();
    let check = |mode: &str, key: &str, path: &Path| {
        let mut child = Command::new(std::env::current_exe().unwrap());
        child
            .args(["--exact", "trust_store_selection", "--nocapture"])
            .env("SPARKLES_TEST_TRUST_MODE", mode)
            .env_remove("SSL_CERT_FILE")
            .env_remove("SSL_CERT_DIR");
        if mode != "default" {
            child.env(key, path);
        }
        let result = child.output().unwrap();
        assert!(result.status.success(), "{mode}: {result:?}");
    };
    check("default", "", &missing);
    check("private", "SSL_CERT_FILE", &fixture);
    check("malformed", "SSL_CERT_FILE", &malformed);
    check("missing", "SSL_CERT_FILE", &missing);
    check("empty", "SSL_CERT_FILE", &empty);
    check("empty directory", "SSL_CERT_DIR", &certs);
    check("missing directory", "SSL_CERT_DIR", &missing);
    std::fs::copy(&fixture, certs.join("ca.pem")).unwrap();
    let mixed = std::env::join_paths([Path::new(""), &certs, Path::new("")]).unwrap();
    check("private", "SSL_CERT_DIR", Path::new(&mixed));
    // A directory is an unreadable certificate file even for a privileged test user.
    check("not a file", "SSL_CERT_FILE", &certs);
    if std::fs::File::open(&unreadable).is_err() {
        check("unreadable", "SSL_CERT_FILE", &unreadable);
    }
}

fn reject_empty_directory_list(value: &str) {
    let result = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "trust_store_selection", "--nocapture"])
        .env("SPARKLES_TEST_TRUST_MODE", "empty directory list")
        .env_remove("SSL_CERT_FILE")
        .env("SSL_CERT_DIR", value)
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "SSL_CERT_DIR={value:?}: {result:?}"
    );
}

#[test]
fn empty_directory_list() {
    reject_empty_directory_list("");
}

#[test]
fn separator_only_directory_list() {
    reject_empty_directory_list(":");
}
