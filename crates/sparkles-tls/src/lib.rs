//! Trust roots shared by the CLI, server and Rust client.

/// Preserve the platform verifier and any private trust policy. On Unix systems
/// where the verifier reads certificate files, provide Mozilla roots if there
/// are no native certificates. Apple and Windows use OS verification APIs.
pub fn fallback_roots() -> impl Iterator<Item = reqwest::Certificate> {
    #[cfg(all(unix, not(target_vendor = "apple"), not(target_os = "android")))]
    {
        let roots = if rustls_native_certs::load_native_certs().certs.is_empty() {
            webpki_root_certs::TLS_SERVER_ROOT_CERTS
        } else {
            &[]
        };
        roots.iter().map(|der| {
            reqwest::Certificate::from_der(der).expect("bundled Mozilla root certificate")
        })
    }
    #[cfg(not(all(unix, not(target_vendor = "apple"), not(target_os = "android"))))]
    std::iter::empty()
}
