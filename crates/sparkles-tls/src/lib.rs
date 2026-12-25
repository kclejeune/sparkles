//! TLS shared by the CLI, server and Rust client: trust roots, the cryptographic
//! profiles, client certificates on both sides, and keys held by PKCS#11 tokens.

#![cfg_attr(not(feature = "pkcs11"), forbid(unsafe_code))]

pub mod client;
pub mod client_auth;
mod der;
pub mod pkcs11;
pub mod profile;
pub mod x509;

pub use client::{ClientOptions, ClientTls};
pub use profile::Profile;

use std::io;
use std::sync::LazyLock;

/// An explicit store belongs to the operator, even if it is unreadable or empty.
/// Leave it to the platform verifier, which fails construction without usable
/// roots. Only probe the unconfigured system store once per process.
fn use_bundle() -> io::Result<bool> {
    #[cfg(all(unix, not(target_vendor = "apple"), not(target_os = "android")))]
    {
        static MISSING: LazyLock<bool> =
            LazyLock::new(|| rustls_native_certs::load_native_certs().certs.is_empty());
        if let Some(dirs) = std::env::var_os("SSL_CERT_DIR") {
            // rustls-native-certs discards empty entries. Without a remaining
            // path it can silently select the system store instead.
            if std::env::split_paths(&dirs).all(|path| path.as_os_str().is_empty()) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "SSL_CERT_DIR must contain at least one nonempty directory path",
                ));
            }
            return Ok(false);
        }
        Ok(std::env::var_os("SSL_CERT_FILE").is_none() && *MISSING)
    }
    #[cfg(not(all(unix, not(target_vendor = "apple"), not(target_os = "android"))))]
    Ok(false)
}

fn bundle() -> &'static [rustls::pki_types::CertificateDer<'static>] {
    #[cfg(all(unix, not(target_vendor = "apple"), not(target_os = "android")))]
    return webpki_root_certs::TLS_SERVER_ROOT_CERTS;
    #[cfg(not(all(unix, not(target_vendor = "apple"), not(target_os = "android"))))]
    &[]
}

/// DER for adapters such as object_store that wrap their own certificate type.
pub fn fallback_der() -> io::Result<impl Iterator<Item = &'static [u8]>> {
    let roots = if use_bundle()? { bundle() } else { &[] };
    Ok(roots.iter().map(AsRef::as_ref))
}

/// Extra certificates for clients that manage their own TLS configuration.
pub fn fallback_roots() -> io::Result<impl Iterator<Item = reqwest::Certificate>> {
    static ROOTS: LazyLock<Vec<reqwest::Certificate>> = LazyLock::new(|| {
        bundle()
            .iter()
            .map(|der| {
                reqwest::Certificate::from_der(der).expect("bundled Mozilla root certificate")
            })
            .collect()
    });
    let roots = if use_bundle()? { ROOTS.as_slice() } else { &[] };
    Ok(roots.iter().cloned())
}

/// OutboundPolicy builds a client per request. Cache rustls's parsed anchors,
/// since reqwest's Certificate only holds the original DER bytes. Use this
/// config only for default verification, without client identities or extra CAs.
pub fn fallback_config() -> io::Result<Option<&'static rustls::ClientConfig>> {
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
    Ok(use_bundle()?.then(|| LazyLock::force(&CONFIG)))
}
