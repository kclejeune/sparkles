#![cfg(target_os = "linux")]

use std::path::Path;
use std::process::Command;

#[test]
fn fallback_preserves_a_configured_store() {
    // Limit changes to the trust environment to a fresh process per case.
    if let Ok(mode) = std::env::var("SPARKLES_TEST_TRUST_MODE") {
        let roots: Vec<_> = sparkles_tls::fallback_roots().collect();
        assert_eq!(roots.is_empty(), mode == "private");
        reqwest::Client::builder()
            .tls_certs_merge(roots)
            .build()
            .unwrap();
        return;
    }
    let fixtures =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../sparkles-runtime/src/tls/testdata");
    for (mode, file) in [("missing", "absent.pem"), ("private", "ca.pem")] {
        let result = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "fallback_preserves_a_configured_store"])
            .env("SPARKLES_TEST_TRUST_MODE", mode)
            .env("SSL_CERT_FILE", fixtures.join(file))
            .env("SSL_CERT_DIR", fixtures.join("absent"))
            .output()
            .unwrap();
        assert!(result.status.success(), "{result:?}");
    }
}
