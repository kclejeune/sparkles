//! Trust roots shared by the CLI, server and Rust client.

use std::sync::LazyLock;

/// An explicit store belongs to the operator, even if it is unreadable or empty.
/// Leave it to the platform verifier, which fails construction without usable
/// roots. Only probe the unconfigured system store once per process.
fn use_bundle() -> bool {
    #[cfg(all(unix, not(target_vendor = "apple"), not(target_os = "android")))]
    {
        static MISSING: LazyLock<bool> =
            LazyLock::new(|| rustls_native_certs::load_native_certs().certs.is_empty());
        std::env::var_os("SSL_CERT_FILE").is_none()
            && std::env::var_os("SSL_CERT_DIR").is_none()
            && *MISSING
    }
    #[cfg(not(all(unix, not(target_vendor = "apple"), not(target_os = "android"))))]
    false
}

fn bundle() -> &'static [rustls::pki_types::CertificateDer<'static>] {
    #[cfg(all(unix, not(target_vendor = "apple"), not(target_os = "android")))]
    return webpki_root_certs::TLS_SERVER_ROOT_CERTS;
    #[cfg(not(all(unix, not(target_vendor = "apple"), not(target_os = "android"))))]
    &[]
}

/// DER for adapters such as object_store that wrap their own certificate type.
pub fn fallback_der() -> impl Iterator<Item = &'static [u8]> {
    let roots = if use_bundle() { bundle() } else { &[] };
    roots.iter().map(AsRef::as_ref)
}

/// Extra certificates for clients that manage their own TLS configuration.
pub fn fallback_roots() -> impl Iterator<Item = reqwest::Certificate> {
    static ROOTS: LazyLock<Vec<reqwest::Certificate>> = LazyLock::new(|| {
        bundle()
            .iter()
            .map(|der| {
                reqwest::Certificate::from_der(der).expect("bundled Mozilla root certificate")
            })
            .collect()
    });
    let roots = if use_bundle() { ROOTS.as_slice() } else { &[] };
    roots.iter().cloned()
}

/// OutboundPolicy builds a client per request. Cache rustls's parsed anchors,
/// since reqwest's Certificate only holds the original DER bytes. Use this
/// config only for default verification, without client identities or extra CAs.
pub fn fallback_config() -> Option<&'static rustls::ClientConfig> {
    static CONFIG: LazyLock<rustls::ClientConfig> = LazyLock::new(|| {
        let mut store = rustls::RootCertStore::empty();
        for der in bundle() {
            store
                .add(der.clone())
                .expect("bundled Mozilla root certificate");
        }
        let provider = rustls::crypto::CryptoProvider::get_default()
            .cloned()
            .unwrap_or_else(|| rustls::crypto::aws_lc_rs::default_provider().into());
        let mut config = rustls::ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .expect("default TLS versions")
            .with_root_certificates(store)
            .with_no_client_auth();
        config.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
        config
    });
    use_bundle().then(|| LazyLock::force(&CONFIG))
}
