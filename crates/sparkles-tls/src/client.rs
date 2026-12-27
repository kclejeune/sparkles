//! The client side: how the CLI and the Rust client connect to a Sparkles server, and
//! the certificate they present when it asks for one.

use crate::Profile;
use crate::pkcs11;
use rustls::client::ResolvesClientCert;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::CryptoProvider;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName, UnixTime};
use rustls::sign::{CertifiedKey, SingleCertAndKey};
use rustls::{DigitallySignedStruct, SignatureScheme};
use std::fmt;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use zeroize::Zeroize;
pub use zeroize::Zeroizing;

/// Asks a person for the PIN of the token it names.
pub type PinPrompt = fn(token: &str) -> io::Result<Zeroizing<String>>;

/// What a client is configured with. Nothing is read until [`ClientOptions::load`].
#[derive(Clone, Default)]
pub struct ClientOptions {
    pub profile: Profile,
    /// a PEM file with CAs to trust beside the system's
    pub ca: Option<PathBuf>,
    /// a PEM file with the client's certificate, any intermediates and its private key
    pub identity: Option<PathBuf>,
    /// the private key, when it is not in `identity`
    pub identity_key: Option<PathBuf>,
    /// the PKCS#11 module that holds the client's key, and the RFC 7512 URI of the key
    pub pkcs11_module: Option<PathBuf>,
    pub pkcs11_uri: Option<String>,
    /// the user PIN of the token; the URI and `prompt` are the other sources
    pub pin: Option<Zeroizing<String>>,
    pub prompt: Option<PinPrompt>,
}

/// Leaves out the PIN, and the URI, which can hold one.
impl fmt::Debug for ClientOptions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ClientOptions")
            .field("profile", &self.profile)
            .field("identity", &self.identity)
            .field("pkcs11_module", &self.pkcs11_module)
            .finish_non_exhaustive()
    }
}

impl ClientOptions {
    /// The options in `SPARKLES_TLS_PROFILE`, `SPARKLES_TLS_IDENTITY`,
    /// `SPARKLES_TLS_PKCS11_MODULE`, `SPARKLES_TLS_PKCS11_URI` and
    /// `SPARKLES_TLS_PKCS11_PIN`. An empty variable counts as unset.
    pub fn from_env() -> io::Result<ClientOptions> {
        let path = |k| {
            std::env::var_os(k)
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
        };
        let text = |k: &str| match std::env::var(k) {
            Ok(v) if v.is_empty() => Ok(None),
            Ok(v) => Ok(Some(v)),
            Err(std::env::VarError::NotPresent) => Ok(None),
            Err(_) => Err(invalid(format!("{k} is not valid UTF-8"))),
        };
        Ok(ClientOptions {
            profile: match text("SPARKLES_TLS_PROFILE")? {
                Some(p) => p
                    .parse()
                    .map_err(|e| invalid(format!("SPARKLES_TLS_PROFILE: {e}")))?,
                None => Profile::default(),
            },
            identity: path("SPARKLES_TLS_IDENTITY"),
            ca: None,
            identity_key: None,
            pkcs11_module: path("SPARKLES_TLS_PKCS11_MODULE"),
            pkcs11_uri: text("SPARKLES_TLS_PKCS11_URI")?,
            pin: text("SPARKLES_TLS_PKCS11_PIN")?.map(Zeroizing::new),
            prompt: None,
        })
    }

    /// Read the identity. For a PKCS#11 key this logs in to the token.
    pub fn load(&self) -> io::Result<ClientTls> {
        let provider = self.profile.provider();
        let pkcs11 = self.pkcs11_module.is_some() || self.pkcs11_uri.is_some();
        let key = match &self.identity {
            Some(_) if pkcs11 => {
                return Err(invalid(
                    "a TLS identity file and a PKCS#11 key cannot be used together".into(),
                ));
            }
            Some(path) => {
                let key = self.identity_key.as_deref().unwrap_or(path);
                Some(read_identity(path, key, &provider)?)
            }
            None if pkcs11 => Some(pkcs11::load(self)?),
            None => None,
        };
        if let (Some(key), Some(scheme)) = (&key, self.profile.required_signature())
            && key.key.choose_scheme(&[scheme]).is_none()
        {
            return Err(invalid(format!(
                "the TLS profile {} needs a client certificate with a {scheme:?} key",
                self.profile
            )));
        }
        let verifier = server_verifier(self.ca.as_deref(), &provider)?;
        let builder = rustls::ClientConfig::builder_with_provider(provider)
            .with_protocol_versions(self.profile.versions())
            .map_err(|e| invalid(e.to_string()))?
            .dangerous()
            .with_custom_certificate_verifier(verifier);
        let identity = key.is_some();
        let mut config = match key {
            Some(key) => {
                let resolver: Arc<dyn ResolvesClientCert> =
                    Arc::new(SingleCertAndKey::from(Arc::new(key)));
                builder.with_client_cert_resolver(resolver)
            }
            None => builder.with_no_client_auth(),
        };
        config.alpn_protocols = if cfg!(feature = "http2") {
            vec![b"h2".to_vec(), b"http/1.1".to_vec()]
        } else {
            vec![b"http/1.1".to_vec()]
        };
        Ok(ClientTls {
            profile: self.profile,
            identity,
            config,
        })
    }
}

/// The TLS configuration of a client. A copy shares the login to a PKCS#11 token.
#[derive(Clone, Debug)]
pub struct ClientTls {
    profile: Profile,
    identity: bool,
    config: rustls::ClientConfig,
}

impl ClientTls {
    pub fn profile(&self) -> Profile {
        self.profile
    }

    /// Whether there is a client certificate to present to a server that asks for one.
    pub fn has_identity(&self) -> bool {
        self.identity
    }

    /// The configuration for `reqwest::ClientBuilder::tls_backend_preconfigured`.
    pub fn config(&self) -> rustls::ClientConfig {
        self.config.clone()
    }

    /// [`ClientTls::config`] for a server on a loopback address, which its certificate
    /// does not name. Any certificate is accepted, and the server still has to prove that
    /// it holds the certificate's key.
    pub fn loopback_config(&self) -> rustls::ClientConfig {
        let mut config = self.config();
        let verifier = AnyServer(config.crypto_provider().clone());
        config
            .dangerous()
            .set_certificate_verifier(Arc::new(verifier));
        config
    }
}

/// Accepts any certificate of a server, see [`ClientTls::loopback_config`].
#[derive(Debug)]
struct AnyServer(Arc<CryptoProvider>);

impl ServerCertVerifier for AnyServer {
    fn verify_server_cert(
        &self,
        _: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        _: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        let algorithms = &self.0.signature_verification_algorithms;
        rustls::crypto::verify_tls12_signature(message, cert, dss, algorithms)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        let algorithms = &self.0.signature_verification_algorithms;
        rustls::crypto::verify_tls13_signature(message, cert, dss, algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.signature_verification_algorithms.supported_schemes()
    }
}

// Keep the profile available after the first load without retaining a PIN or
// a URI containing pin-value for the rest of the process.
struct AmbientOptions {
    profile: Profile,
    pending: Mutex<Option<ClientOptions>>,
}

static OPTIONS: OnceLock<AmbientOptions> = OnceLock::new();

/// Set what [`ambient`] uses in place of the environment. The first call counts.
pub fn set_ambient(options: ClientOptions) {
    let _ = OPTIONS.set(AmbientOptions {
        profile: options.profile,
        pending: Mutex::new(Some(options)),
    });
}

/// The profile that [`set_ambient`] or the environment chose.
pub fn ambient_profile() -> io::Result<Profile> {
    match OPTIONS.get() {
        Some(options) => Ok(options.profile),
        None => Ok(ClientOptions::from_env()?.profile),
    }
}

/// The configuration of [`ambient`], for `tls_backend_preconfigured`.
pub fn ambient_config() -> io::Result<rustls::ClientConfig> {
    ambient().map(ClientTls::config)
}

/// The TLS configuration of this process for connections to Sparkles servers. It is
/// loaded once, on the first use, and so is its error: trying a wrong PIN again would
/// lock the token.
pub fn ambient() -> io::Result<&'static ClientTls> {
    static LOADED: OnceLock<Result<ClientTls, (io::ErrorKind, String)>> = OnceLock::new();
    LOADED
        .get_or_init(|| {
            let load = || {
                let mut options = match OPTIONS.get() {
                    Some(options) => options
                        .pending
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .take()
                        .ok_or_else(|| io::Error::other("TLS initialization was interrupted"))?,
                    None => ClientOptions::from_env()?,
                };
                let result = options.load();
                options.pkcs11_uri.zeroize();
                result
            };
            load().map_err(|e| (e.kind(), e.to_string()))
        })
        .as_ref()
        .map_err(|(kind, message)| io::Error::new(*kind, message.clone()))
}

/// The platform's trust store with the CAs of `ca`, or the bundled roots of a system
/// without either.
fn server_verifier(
    ca: Option<&Path>,
    provider: &Arc<CryptoProvider>,
) -> io::Result<Arc<dyn ServerCertVerifier>> {
    let mut extra = Vec::new();
    if let Some(path) = ca {
        extra = read_certificates(path)?;
    }
    if !extra.is_empty() || !crate::use_bundle()? {
        return platform_verifier(extra, provider.clone());
    }
    let mut roots = rustls::RootCertStore::empty();
    for der in crate::bundle() {
        roots.add(der.clone()).map_err(|e| invalid(e.to_string()))?;
    }
    let verifier =
        rustls::client::WebPkiServerVerifier::builder_with_provider(roots.into(), provider.clone())
            .build()
            .map_err(|e| invalid(e.to_string()))?;
    Ok(verifier)
}

fn platform_verifier(
    extra: Vec<CertificateDer<'static>>,
    provider: Arc<CryptoProvider>,
) -> io::Result<Arc<dyn ServerCertVerifier>> {
    #[cfg(not(target_os = "android"))]
    let verifier = rustls_platform_verifier::Verifier::new_with_extra_roots(extra, provider);
    // Android verifies through its own trust manager, which takes no other roots
    #[cfg(target_os = "android")]
    let verifier = {
        if !extra.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "on Android, a CA for Sparkles servers has to be installed in the system's \
                 trust store",
            ));
        }
        rustls_platform_verifier::Verifier::new(provider)
    };
    match verifier {
        Ok(verifier) => Ok(Arc::new(verifier)),
        Err(e) => Err(invalid(format!("loading the trusted certificates: {e}"))),
    }
}

fn read(path: &Path) -> io::Result<Zeroizing<Vec<u8>>> {
    std::fs::read(path)
        .map(Zeroizing::new)
        .map_err(|e| io::Error::new(e.kind(), format!("reading {}: {e}", path.display())))
}

fn read_certificates(path: &Path) -> io::Result<Vec<CertificateDer<'static>>> {
    let chain: Vec<CertificateDer<'static>> = CertificateDer::pem_slice_iter(&read(path)?)
        .collect::<Result<_, _>>()
        .map_err(|e| invalid(format!("{}: {e}", path.display())))?;
    if chain.is_empty() {
        return Err(invalid(format!(
            "{}: no certificate in the file",
            path.display()
        )));
    }
    Ok(chain)
}

fn read_identity(path: &Path, key: &Path, provider: &CryptoProvider) -> io::Result<CertifiedKey> {
    let shown = path.display();
    let chain = read_certificates(path)?;
    let key = PrivateKeyDer::from_pem_slice(&read(key)?)
        .map_err(|e| invalid(format!("{}: no usable private key: {e}", key.display())))?;
    CertifiedKey::from_der(chain, key, provider)
        .map_err(|e| invalid(format!("{shown}: invalid TLS identity: {e}")))
}

pub(crate) fn invalid(message: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}
