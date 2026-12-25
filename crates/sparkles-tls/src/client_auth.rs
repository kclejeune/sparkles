//! Verification of client certificates for mutual TLS: the chain, revocation from CRL
//! files, and the size of RSA keys.
//!
//! rustls verifies the chain. This adds CRLs that are read again while the server runs,
//! and a check that a connection's certificate still passes, since a connection can
//! outlive both.

use crate::der::{self, Reader, explicit};
use crate::x509::Certificate;
use rustls::client::danger::HandshakeSignatureValid;
use rustls::crypto::CryptoProvider;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, CertificateRevocationListDer, UnixTime};
use rustls::server::WebPkiClientVerifier;
use rustls::server::danger::{ClientCertVerified, ClientCertVerifier};
use rustls::{
    CertificateError, DigitallySignedStruct, DistinguishedName, RootCertStore, SignatureScheme,
};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError, RwLock};
use std::time::{Duration, Instant, SystemTime};

/// The smallest RSA key accepted unless the operator allows smaller ones.
pub const DEFAULT_MIN_RSA_BITS: usize = 3072;
/// rustls verifies no RSA signature of a smaller key.
pub const MIN_RSA_BITS: usize = 2048;

/// How long a connection's certificate counts as checked.
const RECHECK: Duration = Duration::from_secs(60);

/// What a certificate without a current CRL means.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CrlMode {
    /// refuse it: every certificate below the trust anchor needs an unexpired CRL of
    /// its issuer
    #[default]
    Require,
    /// accept it: only a certificate that a CRL lists is refused
    BestEffort,
}

#[derive(Clone, Debug)]
pub struct ClientAuthOptions {
    /// a PEM bundle of the CAs that issue client certificates
    pub ca: PathBuf,
    /// CRL files in PEM or DER, and directories of them
    pub crls: Vec<PathBuf>,
    pub crl_mode: CrlMode,
    /// refuse a connection without a client certificate
    pub required: bool,
    pub min_rsa_bits: usize,
}

impl ClientAuthOptions {
    /// Optional client certificates of the CAs in `ca`, without revocation checks.
    pub fn new(ca: impl Into<PathBuf>) -> ClientAuthOptions {
        ClientAuthOptions {
            ca: ca.into(),
            crls: Vec::new(),
            crl_mode: CrlMode::default(),
            required: false,
            min_rsa_bits: DEFAULT_MIN_RSA_BITS,
        }
    }
}

/// A file read for the CRLs, with what tells a changed file from the one that was read.
type Stamp = Vec<(PathBuf, Option<SystemTime>, u64)>;

/// The client certificate verifier of a server. The CAs are read once, and the CRLs
/// again on [`ClientAuth::reload`].
#[derive(Debug)]
pub struct ClientAuth {
    options: ClientAuthOptions,
    roots: Arc<RootCertStore>,
    /// the subjects of the CAs, which let a client choose its certificate
    hints: Vec<DistinguishedName>,
    provider: Arc<CryptoProvider>,
    current: RwLock<Arc<dyn ClientCertVerifier>>,
    /// counts the changes of `current`
    generation: AtomicU64,
    stamp: Mutex<Stamp>,
}

impl ClientAuth {
    /// Read the CAs and the CRLs. With [`CrlMode::Require`], CRL paths that hold no CRL
    /// are an error, since nothing could then be checked.
    pub fn open(
        options: ClientAuthOptions,
        provider: Arc<CryptoProvider>,
    ) -> io::Result<Arc<ClientAuth>> {
        if options.min_rsa_bits < MIN_RSA_BITS {
            return Err(invalid(format!(
                "the smallest RSA key of a client certificate must be at least {MIN_RSA_BITS} bits"
            )));
        }
        let path = options.ca.display();
        let mut roots = RootCertStore::empty();
        for cert in CertificateDer::pem_file_iter(&options.ca)
            .map_err(|e| invalid(format!("reading TLS client CA bundle {path}: {e}")))?
        {
            let cert =
                cert.map_err(|e| invalid(format!("{path}: invalid PEM certificate: {e}")))?;
            roots
                .add(cert)
                .map_err(|e| invalid(format!("{path}: invalid CA certificate: {e}")))?;
        }
        if roots.is_empty() {
            return Err(invalid(format!("{path}: no CA certificates found")));
        }
        let roots = Arc::new(roots);
        let stamp = stamp(&options.crls);
        let current = verifier(&options, &roots, &provider)?;
        Ok(Arc::new(ClientAuth {
            hints: roots.subjects(),
            options,
            roots,
            provider,
            current: RwLock::new(current),
            generation: AtomicU64::new(0),
            stamp: Mutex::new(stamp),
        }))
    }

    /// Whether there are CRLs to reload.
    pub fn has_crls(&self) -> bool {
        !self.options.crls.is_empty()
    }

    /// Read the CRLs again. On an error the ones in use stay, and with
    /// [`CrlMode::Require`] they still stop counting when they expire.
    pub fn reload(&self) -> io::Result<()> {
        let stamp = stamp(&self.options.crls);
        let next = verifier(&self.options, &self.roots, &self.provider)?;
        *self.current.write().unwrap_or_else(PoisonError::into_inner) = next;
        self.generation.fetch_add(1, Ordering::Release);
        *self.stamp.lock().unwrap_or_else(PoisonError::into_inner) = stamp;
        Ok(())
    }

    /// [`reload`](Self::reload) when a CRL file was added, changed or removed.
    pub fn reload_if_changed(&self) -> Option<io::Result<()>> {
        if !self.has_crls() {
            return None;
        }
        let now = stamp(&self.options.crls);
        if *self.stamp.lock().unwrap_or_else(PoisonError::into_inner) == now {
            return None;
        }
        let r = self.reload();
        if r.is_err() {
            // a broken file is reported once, and tried again when it changes
            *self.stamp.lock().unwrap_or_else(PoisonError::into_inner) = now;
        }
        Some(r)
    }

    fn verify(
        &self,
        leaf: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        now: UnixTime,
    ) -> Result<ClientCertVerified, rustls::Error> {
        let current = self
            .current
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let verified = current.verify_client_cert(leaf, intermediates, now)?;
        for cert in std::iter::once(leaf).chain(intermediates) {
            let parsed = Certificate::parse(cert).map_err(|_| CertificateError::BadEncoding)?;
            if parsed
                .rsa_bits
                .is_some_and(|b| b < self.options.min_rsa_bits)
            {
                return Err(CertificateError::ApplicationVerificationFailure.into());
            }
        }
        Ok(verified)
    }
}

impl ClientCertVerifier for ClientAuth {
    fn client_auth_mandatory(&self) -> bool {
        self.options.required
    }

    fn root_hint_subjects(&self) -> &[DistinguishedName] {
        &self.hints
    }

    fn verify_client_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        now: UnixTime,
    ) -> Result<ClientCertVerified, rustls::Error> {
        self.verify(end_entity, intermediates, now)
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

fn verifier(
    options: &ClientAuthOptions,
    roots: &Arc<RootCertStore>,
    provider: &Arc<CryptoProvider>,
) -> io::Result<Arc<dyn ClientCertVerifier>> {
    let crls = load_crls(&options.crls)?;
    let require = options.crl_mode == CrlMode::Require;
    if require && !options.crls.is_empty() && crls.is_empty() {
        return Err(invalid(
            "the client CRL paths hold no CRL, so no certificate could be checked".into(),
        ));
    }
    let mut b = WebPkiClientVerifier::builder_with_provider(roots.clone(), provider.clone())
        .with_crls(crls);
    b = if require {
        b.enforce_revocation_expiration()
    } else {
        b.allow_unknown_revocation_status()
    };
    b.build()
        .map_err(|e| invalid(format!("building the TLS client certificate verifier: {e}")))
}

/// The files that `paths` name: files themselves, and the `.crl`, `.pem` and `.der`
/// files of directories.
fn crl_files(paths: &[PathBuf]) -> io::Result<Vec<PathBuf>> {
    let mut files = Vec::new();
    for p in paths {
        let context = |e: io::Error| io::Error::new(e.kind(), format!("{}: {e}", p.display()));
        if !std::fs::metadata(p).map_err(context)?.is_dir() {
            files.push(p.clone());
            continue;
        }
        let mut found = Vec::new();
        for entry in std::fs::read_dir(p).map_err(context)? {
            let path = entry.map_err(context)?.path();
            let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
            if ["crl", "pem", "der"]
                .iter()
                .any(|x| ext.eq_ignore_ascii_case(x))
                && path.is_file()
            {
                found.push(path);
            }
        }
        found.sort();
        files.extend(found);
    }
    Ok(files)
}

fn stamp(paths: &[PathBuf]) -> Stamp {
    let files = crl_files(paths).unwrap_or_else(|_| paths.to_vec());
    files
        .into_iter()
        .map(|p| {
            let m = std::fs::metadata(&p).ok();
            let len = m.as_ref().map_or(0, std::fs::Metadata::len);
            (p, m.and_then(|m| m.modified().ok()), len)
        })
        .collect()
}

/// Every CRL of `paths`, the most recently issued first. The verifier asks the first
/// CRL that covers a certificate, so an old copy beside a new one must not come first.
fn load_crls(paths: &[PathBuf]) -> io::Result<Vec<CertificateRevocationListDer<'static>>> {
    let mut crls = Vec::new();
    for path in crl_files(paths)? {
        for crl in read_crls(&path)? {
            let issued = this_update(&crl)
                .ok_or_else(|| invalid(format!("{}: invalid CRL", path.display())))?;
            crls.push((issued, crl));
        }
    }
    crls.sort_by_key(|(issued, _)| std::cmp::Reverse(*issued));
    Ok(crls.into_iter().map(|(_, c)| c).collect())
}

fn read_crls(path: &Path) -> io::Result<Vec<CertificateRevocationListDer<'static>>> {
    let context = |e: String| invalid(format!("reading the CRL {}: {e}", path.display()));
    let bytes = std::fs::read(path).map_err(|e| context(e.to_string()))?;
    if bytes.first() == Some(&der::SEQUENCE) {
        return Ok(vec![CertificateRevocationListDer::from(bytes)]);
    }
    let crls: Vec<_> = CertificateRevocationListDer::pem_slice_iter(&bytes)
        .collect::<Result<_, _>>()
        .map_err(|e| context(e.to_string()))?;
    if crls.is_empty() {
        return Err(context("no CRL in the file".into()));
    }
    Ok(crls)
}

/// The `thisUpdate` of a CRL in Unix seconds.
fn this_update(crl: &[u8]) -> Option<i64> {
    let mut tbs = Reader::new(crl, "CRL")
        .enter(der::SEQUENCE)
        .ok()?
        .enter(der::SEQUENCE)
        .ok()?;
    tbs.optional(der::INTEGER).ok()?; // version
    tbs.expect(der::SEQUENCE).ok()?; // signature algorithm
    tbs.expect(der::SEQUENCE).ok()?; // issuer
    let t = tbs.any().ok()?;
    if t.tag == explicit(0) {
        return None;
    }
    der::time(t)
}

fn invalid(message: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

/// The certificate a connection was authenticated with. The TLS handshake proved that
/// the client holds its key.
#[derive(Debug)]
pub struct VerifiedCert {
    pub cert: Certificate,
    /// the CA certificates the client sent with it
    pub presented: Vec<Certificate>,
    chain: Vec<CertificateDer<'static>>,
    verifier: Arc<ClientAuth>,
    /// the generation of the CRLs and the time of the last check, and its answer
    checked: Mutex<(u64, Instant, bool)>,
}

impl VerifiedCert {
    /// The chain of a finished handshake that `verifier` accepted; `None` when it is
    /// empty or cannot be read, which ends the connection.
    pub fn new(
        chain: &[CertificateDer<'_>],
        verifier: Arc<ClientAuth>,
    ) -> Option<Arc<VerifiedCert>> {
        // the CRLs may have changed since the handshake, so the first use checks again
        let stale = verifier.generation.load(Ordering::Acquire).wrapping_sub(1);
        let (leaf, rest) = chain.split_first()?;
        Some(Arc::new(VerifiedCert {
            cert: Certificate::parse(leaf).ok()?,
            presented: rest
                .iter()
                .map(|c| Certificate::parse(c).ok())
                .collect::<Option<_>>()?,
            chain: chain.iter().map(|c| c.clone().into_owned()).collect(),
            verifier,
            checked: Mutex::new((stale, Instant::now(), false)),
        }))
    }

    /// Whether the certificate still passes: it has not expired, and the CRLs in use
    /// now do not refuse it. The chain is verified again after the CRLs change, and
    /// otherwise once a minute at most.
    pub fn valid(&self) -> bool {
        let generation = self.verifier.generation.load(Ordering::Acquire);
        let mut c = self.checked.lock().unwrap_or_else(PoisonError::into_inner);
        if c.0 != generation || c.1.elapsed() >= RECHECK {
            let ok = self
                .verifier
                .verify(&self.chain[0], &self.chain[1..], UnixTime::now())
                .is_ok();
            *c = (generation, Instant::now(), ok);
        }
        c.2
    }
}
