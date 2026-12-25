//! The HTTPS listener's flags.

use anyhow::{Result, ensure};
use std::path::PathBuf;

#[derive(clap::Args, Clone, Debug, Default)]
#[group(skip)]
pub struct ListenerArgs {
    /// Serve HTTPS with this PEM certificate chain (the server's certificate first;
    /// with --tls-key). HTTP/2 and HTTP/1.1 are negotiated through ALPN, and the files
    /// are read again on SIGHUP and when they change. Most deployments terminate TLS
    /// at a reverse proxy instead
    #[arg(long, value_name = "FILE", requires = "tls_key")]
    pub tls_cert: Option<PathBuf>,
    /// The PEM private key of --tls-cert (PKCS#8, PKCS#1 or SEC1)
    #[arg(long, value_name = "FILE", requires = "tls_cert")]
    pub tls_key: Option<PathBuf>,
    /// Send `Strict-Transport-Security: max-age=SECS` on every HTTPS response of --tls-cert,
    /// so that browsers use only HTTPS for this host (0: forget an earlier one)
    #[arg(long, value_name = "SECS", requires = "tls_cert")]
    pub hsts_max_age: Option<u64>,
    /// PEM CA bundle verifying mutual-TLS client certificates, which name
    /// principals ([tls] in the auth configuration) and replication peers (the roster)
    #[arg(long, value_name = "FILE", requires = "tls_cert")]
    pub tls_client_ca: Option<PathBuf>,
    /// Whether a TLS client must present a certificate of --tls-client-ca: `optional`
    /// leaves other credentials possible, `required` refuses the connection
    #[arg(long, value_enum, default_value_t, requires = "tls_client_ca")]
    pub tls_client_auth: ClientAuthMode,
    /// A CRL in PEM or DER, or a directory of .crl, .pem and .der files, that client
    /// certificates are checked against (repeatable). Read again on SIGHUP and when a
    /// file changes
    #[arg(long, value_name = "PATH", requires = "tls_client_ca")]
    pub tls_client_crl: Vec<PathBuf>,
    /// What a client certificate without a current CRL of its issuer means: `require`
    /// refuses it, `best-effort` accepts it. A revoked one is always refused
    #[arg(long, value_enum, default_value_t, requires = "tls_client_crl")]
    pub tls_client_crl_mode: CrlMode,
    /// The smallest RSA key of a client certificate and its CAs, in bits. 2048 admits
    /// older smart cards, below the CNSA minimum
    #[arg(
        long,
        value_name = "BITS",
        default_value_t = 3072,
        value_parser = clap::value_parser!(u16).range(2048..),
        requires = "tls_client_ca"
    )]
    pub tls_client_min_rsa_bits: u16,
}

#[derive(clap::ValueEnum, Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ClientAuthMode {
    #[default]
    Optional,
    Required,
}

#[derive(clap::ValueEnum, Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CrlMode {
    #[default]
    Require,
    BestEffort,
}

/// The certificate and the client certificate verifier of the listener.
#[cfg(feature = "tls")]
pub type Listener = (
    std::sync::Arc<crate::tls::Certs>,
    Option<std::sync::Arc<sparkles_tls::client_auth::ClientAuth>>,
);

impl ListenerArgs {
    /// Read the certificates and CRLs, so that a broken one stops the server before it
    /// binds; `None` without `--tls-cert`.
    #[cfg(feature = "tls")]
    pub fn open(&self) -> Result<Option<Listener>> {
        use sparkles_tls::client_auth::{self, ClientAuth, ClientAuthOptions};
        let (Some(cert), Some(key)) = (&self.tls_cert, &self.tls_key) else {
            ensure!(
                self.tls_client_ca.is_none(),
                "--tls-client-ca needs --tls-cert"
            );
            return Ok(None);
        };
        let profile = sparkles_tls::client::ambient_profile()?;
        let certs = crate::tls::Certs::open(profile, cert, key)?;
        let auth = match &self.tls_client_ca {
            Some(ca) => Some(ClientAuth::open(
                ClientAuthOptions {
                    ca: ca.clone(),
                    crls: self.tls_client_crl.clone(),
                    crl_mode: match self.tls_client_crl_mode {
                        CrlMode::Require => client_auth::CrlMode::Require,
                        CrlMode::BestEffort => client_auth::CrlMode::BestEffort,
                    },
                    required: self.tls_client_auth == ClientAuthMode::Required,
                    min_rsa_bits: self.tls_client_min_rsa_bits.into(),
                },
                profile.provider(),
            )?),
            None => None,
        };
        Ok(Some((certs, auth)))
    }

    #[cfg(not(feature = "tls"))]
    pub fn open(&self) -> Result<Option<std::convert::Infallible>> {
        ensure!(
            self.tls_cert.is_none() && self.tls_key.is_none(),
            "--tls-cert: built without native TLS (cargo feature \"tls\")"
        );
        Ok(None)
    }
}
