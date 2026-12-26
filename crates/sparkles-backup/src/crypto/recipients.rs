//! Public-key recovery recipients. A host that holds only a recipient's public key can
//! wrap a repository master key to it, and only the holder of the matching identity can
//! unwrap it.
//!
//! A wrap runs one or two key establishments and derives one AES-256 key from their
//! secrets with HKDF-SHA384:
//!
//! | Suite | Key establishment |
//! |---|---|
//! | `ml-kem-1024` | ML-KEM-1024 (FIPS 203) |
//! | `p384-ml-kem-1024` | ML-KEM-1024 and ephemeral ECDH on P-384, both needed to unwrap |
//! | `p384` | ephemeral ECDH on P-384 |
//!
//! The HKDF input is the ML-KEM secret followed by the ECDH secret. Its `info` holds the
//! SHA-384 hash of the suite name, the recipient's public key and the encapsulation, so
//! the derived key is bound to all three.
//!
//! Anyone can wrap a key of their own choosing to a public key. A slot opened with an
//! identity therefore says nothing about who wrote it, and [`super::EncryptionOptions`]
//! makes such a handle read-only, so that no backup is sealed under a planted key.

use super::{
    memory::LockedKey,
    primitive,
    slots::{check_label, config},
};
use crate::{BackupError, Code, Result};
use aws_lc_rs::{
    agreement,
    encoding::{AsBigEndian, EcPrivateKeyBin},
    kem,
};
use base64::{Engine, engine::general_purpose::STANDARD};
use std::sync::Arc;
use zeroize::Zeroizing;

const MLKEM_PUBLIC: usize = 1568;
const MLKEM_SECRET: usize = 3168;
const MLKEM_CIPHERTEXT: usize = 1568;
/// An uncompressed SEC 1 point.
const P384_PUBLIC: usize = 97;
const P384_SECRET: usize = 48;

/// The first word of a key file is its family and format version.
const RECIPIENT_FAMILY: &str = "sparkles-recipient/";
const IDENTITY_FAMILY: &str = "sparkles-identity/";
const INFO: &[u8] = b"sparkles/f11/recipient/1/";

/// The largest recipient or identity file a reader needs to accept.
pub const MAX_RECIPIENT_KEY_BYTES: usize = 16 * 1024;

/// How a master key is wrapped to a recipient.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RecipientSuite {
    /// Post-quantum only: ML-KEM-1024, the key establishment of CNSA 2.0.
    #[default]
    MlKem1024,
    /// Hybrid: ML-KEM-1024 together with ECDH on P-384.
    P384MlKem1024,
    /// Classical only: ECDH on P-384. A quantum computer could break it.
    P384,
}

impl RecipientSuite {
    pub const ALL: [Self; 3] = [Self::MlKem1024, Self::P384MlKem1024, Self::P384];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::MlKem1024 => "ml-kem-1024",
            Self::P384MlKem1024 => "p384-ml-kem-1024",
            Self::P384 => "p384",
        }
    }
    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|suite| suite.as_str() == name)
    }
    /// Whether the wrap resists an attacker with a quantum computer.
    pub fn post_quantum(self) -> bool {
        self.has_mlkem()
    }
    fn has_mlkem(self) -> bool {
        !matches!(self, Self::P384)
    }
    fn has_p384(self) -> bool {
        !matches!(self, Self::MlKem1024)
    }
    fn length(self, mlkem: usize, p384: usize) -> usize {
        usize::from(self.has_mlkem()) * mlkem + usize::from(self.has_p384()) * p384
    }
    fn public_len(self) -> usize {
        self.length(MLKEM_PUBLIC, P384_PUBLIC)
    }
    fn secret_len(self) -> usize {
        self.length(MLKEM_SECRET, P384_SECRET)
    }
    /// The length of the hybrid suite's encapsulation, which is the longest.
    pub(super) const MAX_ENCAPSULATION: usize = MLKEM_CIPHERTEXT + P384_PUBLIC;
    /// The length of an encapsulation: the ML-KEM ciphertext, then the ephemeral point.
    pub(super) fn encapsulation_len(self) -> usize {
        self.length(MLKEM_CIPHERTEXT, P384_PUBLIC)
    }
    /// The ML-KEM part of a joined value and its P-384 part. Either may be empty.
    fn split(self, bytes: &[u8], mlkem: usize) -> (&[u8], &[u8]) {
        bytes.split_at(usize::from(self.has_mlkem()) * mlkem)
    }
}

/// The public key of a recovery recipient.
#[derive(Clone)]
pub struct Recipient {
    pub label: String,
    suite: RecipientSuite,
    public: Vec<u8>,
}

impl std::fmt::Debug for Recipient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Recipient")
            .field("label", &self.label)
            .field("suite", &self.suite)
            .field("kek_id", &self.kek_id())
            .finish()
    }
}

impl Recipient {
    /// Parse the text of a recipient file.
    pub fn parse(label: impl Into<String>, text: &[u8]) -> Result<Self> {
        let [suite, public] = fields(text, RECIPIENT_FAMILY, "recipient file")?;
        let suite = parse_suite(suite)?;
        Self::new(label.into(), suite, decode(public, suite.public_len())?)
    }
    /// A recipient from the public key that a write-only repository's slot holds.
    pub(super) fn from_slot(label: &str, suite: RecipientSuite, public: &str) -> Result<Self> {
        Self::new(label.into(), suite, decode(public, suite.public_len())?)
    }
    /// The base64 public key, as a recipient file holds it.
    pub(super) fn public(&self) -> String {
        STANDARD.encode(&self.public)
    }
    fn new(label: String, suite: RecipientSuite, public: Vec<u8>) -> Result<Self> {
        check_label(&label)?;
        check_public(suite, &public)?;
        Ok(Self {
            label,
            suite,
            public,
        })
    }
    pub fn suite(&self) -> RecipientSuite {
        self.suite
    }
    /// The public fingerprint that a slot for this recipient shows.
    pub fn kek_id(&self) -> String {
        kek_id(&self.digest())
    }
    /// The full fingerprint, of which [`Self::kek_id`] shows the first bytes.
    /// The full fingerprint, which a write-only repository's descriptor lists.
    pub(super) fn fingerprint(&self) -> String {
        crate::blob::hex(&self.digest())
    }
    pub(super) fn digest(&self) -> [u8; primitive::SHA384_BYTES] {
        digest(self.suite, &self.public)
    }

    /// A fresh encapsulation and the wrapping key it establishes.
    pub(super) fn encapsulate(&self) -> Result<(Vec<u8>, Zeroizing<[u8; 32]>)> {
        let (mlkem, p384) = self.suite.split(&self.public, MLKEM_PUBLIC);
        let mut encapsulation = Vec::with_capacity(self.suite.encapsulation_len());
        let mut shared = shared_buffer();
        if self.suite.has_mlkem() {
            let key = kem::EncapsulationKey::new(&kem::ML_KEM_1024, mlkem).map_err(|_| failed())?;
            let (ciphertext, secret) = key.encapsulate().map_err(|_| failed())?;
            encapsulation.extend_from_slice(ciphertext.as_ref());
            shared.extend_from_slice(secret.as_ref());
        }
        if self.suite.has_p384() {
            let ephemeral =
                agreement::PrivateKey::generate(&agreement::ECDH_P384).map_err(|_| failed())?;
            let point = ephemeral.compute_public_key().map_err(|_| failed())?;
            encapsulation.extend_from_slice(point.as_ref());
            agree(&ephemeral, p384, &mut shared)?;
        }
        let kek = combine(self.suite, &self.public, &encapsulation, &shared)?;
        Ok((encapsulation, kek))
    }
}

/// The private key of a recovery recipient. It opens repositories read-only.
#[derive(Clone)]
pub struct RecoveryIdentity {
    pub label: String,
    suite: RecipientSuite,
    public: Vec<u8>,
    secret: Arc<LockedKey>,
}

impl std::fmt::Debug for RecoveryIdentity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RecoveryIdentity")
            .field("label", &self.label)
            .field("suite", &self.suite)
            .field("kek_id", &self.kek_id())
            .field("secret", &"[redacted]")
            .finish()
    }
}

impl RecoveryIdentity {
    /// Parse the text of an identity file, and check that its private key belongs to
    /// its public key.
    pub fn parse(label: impl Into<String>, text: &[u8]) -> Result<Self> {
        let [suite, public, secret] = fields(text, IDENTITY_FAMILY, "identity file")?;
        let suite = parse_suite(suite)?;
        let recipient = Recipient::new(label.into(), suite, decode(public, suite.public_len())?)?;
        let secret = Zeroizing::new(decode(secret, suite.secret_len())?);
        let identity = Self {
            label: recipient.label.clone(),
            suite,
            public: recipient.public.clone(),
            secret: Arc::new(LockedKey::from_bytes(secret)?),
        };
        let (encapsulation, kek) = recipient.encapsulate()?;
        if *identity.decapsulate(&encapsulation)? != *kek {
            return Err(config("the identity's private and public keys disagree"));
        }
        Ok(identity)
    }
    pub fn suite(&self) -> RecipientSuite {
        self.suite
    }
    pub fn kek_id(&self) -> String {
        kek_id(&self.digest())
    }
    /// The full fingerprint, which a write-only repository's descriptor lists.
    pub(super) fn fingerprint(&self) -> String {
        crate::blob::hex(&self.digest())
    }
    pub(super) fn digest(&self) -> [u8; primitive::SHA384_BYTES] {
        digest(self.suite, &self.public)
    }

    /// The wrapping key that `encapsulation` establishes with this identity.
    pub(super) fn decapsulate(&self, encapsulation: &[u8]) -> Result<Zeroizing<[u8; 32]>> {
        if encapsulation.len() != self.suite.encapsulation_len() {
            return Err(config("invalid key encapsulation size"));
        }
        let (ciphertext, point) = self.suite.split(encapsulation, MLKEM_CIPHERTEXT);
        let (mlkem, p384) = self
            .suite
            .split(self.secret.as_ref().as_ref(), MLKEM_SECRET);
        let mut shared = shared_buffer();
        if self.suite.has_mlkem() {
            let key = kem::DecapsulationKey::new(&kem::ML_KEM_1024, mlkem).map_err(|_| failed())?;
            let secret = key
                .decapsulate(kem::Ciphertext::from(ciphertext))
                .map_err(|_| failed())?;
            shared.extend_from_slice(secret.as_ref());
        }
        if self.suite.has_p384() {
            let key = agreement::PrivateKey::from_private_key(&agreement::ECDH_P384, p384)
                .map_err(|_| failed())?;
            agree(&key, point, &mut shared)?;
        }
        combine(self.suite, &self.public, encapsulation, &shared)
    }
}

/// A new recovery key pair in its file forms.
pub struct GeneratedIdentity {
    /// The text of the identity file. It holds the private key.
    pub identity: Zeroizing<Vec<u8>>,
    /// The text of the recipient file, which is public.
    pub recipient: String,
    pub kek_id: String,
}

impl std::fmt::Debug for GeneratedIdentity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GeneratedIdentity")
            .field("identity", &"[redacted]")
            .field("kek_id", &self.kek_id)
            .finish_non_exhaustive()
    }
}

/// Generate a recovery key pair.
pub fn generate_identity(suite: RecipientSuite) -> Result<GeneratedIdentity> {
    let mut public = Vec::with_capacity(suite.public_len());
    let mut secret = Zeroizing::new(Vec::with_capacity(suite.secret_len()));
    if suite.has_mlkem() {
        let key = kem::DecapsulationKey::generate(&kem::ML_KEM_1024).map_err(|_| failed())?;
        let encapsulation = key.encapsulation_key().map_err(|_| failed())?;
        public.extend_from_slice(encapsulation.key_bytes().map_err(|_| failed())?.as_ref());
        secret.extend_from_slice(key.key_bytes().map_err(|_| failed())?.as_ref());
    }
    if suite.has_p384() {
        let key = agreement::PrivateKey::generate(&agreement::ECDH_P384).map_err(|_| failed())?;
        public.extend_from_slice(key.compute_public_key().map_err(|_| failed())?.as_ref());
        let scalar: EcPrivateKeyBin<'static> = key.as_be_bytes().map_err(|_| failed())?;
        secret.extend_from_slice(scalar.as_ref());
    }
    if public.len() != suite.public_len() || secret.len() != suite.secret_len() {
        return Err(failed());
    }
    let name = suite.as_str();
    let encoded = STANDARD.encode(&public);
    let recipient = format!("{RECIPIENT_FAMILY}1 {name} {encoded}\n");
    let head = format!("{IDENTITY_FAMILY}1 {name} {encoded} ");
    let private = Zeroizing::new(STANDARD.encode(secret.as_slice()));
    let mut identity = Zeroizing::new(Vec::with_capacity(head.len() + private.len() + 1));
    identity.extend_from_slice(head.as_bytes());
    identity.extend_from_slice(private.as_bytes());
    identity.push(b'\n');
    Ok(GeneratedIdentity {
        identity,
        recipient,
        kek_id: kek_id(&digest(suite, &public)),
    })
}

/// The `N` words after the family and version of a one-line key file. The errors never
/// repeat the file's content, since an identity may be given where a recipient belongs.
fn fields<'a, const N: usize>(text: &'a [u8], family: &str, what: &str) -> Result<[&'a str; N]> {
    let malformed = || config(&format!("invalid {what}"));
    if text.len() > MAX_RECIPIENT_KEY_BYTES {
        return Err(malformed());
    }
    let mut words = std::str::from_utf8(text)
        .map_err(|_| malformed())?
        .trim_ascii_end()
        .split(' ');
    let version = words
        .next()
        .and_then(|word| word.strip_prefix(family))
        .ok_or_else(malformed)?;
    let kind = &sparkles_core::formats::BACKUP_RECIPIENTS;
    let version = version
        .parse::<u32>()
        .ok()
        .filter(|parsed| parsed.to_string() == version)
        .ok_or_else(malformed)?;
    if !kind.reads(version) {
        let refusal = kind.refuse(what, version, None);
        return Err(BackupError::new(Code::InvalidConfig, refusal.to_string()));
    }
    let mut out = [""; N];
    for slot in &mut out {
        *slot = words
            .next()
            .filter(|word| !word.is_empty())
            .ok_or_else(malformed)?;
    }
    if words.next().is_some() {
        return Err(malformed());
    }
    Ok(out)
}

fn parse_suite(name: &str) -> Result<RecipientSuite> {
    RecipientSuite::parse(name).ok_or_else(|| config("unsupported recipient suite"))
}

fn decode(value: &str, length: usize) -> Result<Vec<u8>> {
    // Decode into a buffer that is zeroized on every early return, since this also
    // reads private keys.
    let mut bytes = Zeroizing::new(vec![0; length + 3]);
    let decoded = STANDARD
        .decode_slice(value, &mut bytes)
        .map_err(|_| config("invalid recipient key encoding"))?;
    if decoded != length {
        return Err(config("invalid recipient key size"));
    }
    bytes.truncate(length);
    Ok(std::mem::take(&mut *bytes))
}

fn check_public(suite: RecipientSuite, public: &[u8]) -> Result<()> {
    let (_, point) = suite.split(public, MLKEM_PUBLIC);
    if public.len() != suite.public_len() || (suite.has_p384() && point.first() != Some(&4)) {
        return Err(config("invalid recipient public key"));
    }
    Ok(())
}

fn digest(suite: RecipientSuite, public: &[u8]) -> [u8; primitive::SHA384_BYTES] {
    let mut bytes = suite.as_str().as_bytes().to_vec();
    bytes.push(0);
    bytes.extend_from_slice(public);
    primitive::sha384(&bytes)
}

/// The short form of a recipient's fingerprint.
pub(super) fn kek_id(digest: &[u8]) -> String {
    format!("recipient:{}", crate::blob::hex(&digest[..6]))
}

/// Room for both shared secrets, so that adding one never leaves an old copy behind.
fn shared_buffer() -> Zeroizing<Vec<u8>> {
    Zeroizing::new(Vec::with_capacity(32 + P384_SECRET))
}

fn agree(private: &agreement::PrivateKey, peer: &[u8], shared: &mut Vec<u8>) -> Result<()> {
    if peer.len() != P384_PUBLIC || peer[0] != 4 {
        return Err(failed());
    }
    agreement::agree(
        private,
        agreement::UnparsedPublicKey::new(&agreement::ECDH_P384, peer),
        failed(),
        |secret| {
            shared.extend_from_slice(secret);
            Ok(())
        },
    )
}

fn combine(
    suite: RecipientSuite,
    public: &[u8],
    encapsulation: &[u8],
    shared: &[u8],
) -> Result<Zeroizing<[u8; 32]>> {
    let mut transcript = Vec::new();
    for part in [suite.as_str().as_bytes(), public, encapsulation] {
        transcript.extend_from_slice(&(part.len() as u32).to_le_bytes());
        transcript.extend_from_slice(part);
    }
    let mut info = INFO.to_vec();
    info.extend_from_slice(&primitive::sha384(&transcript));
    primitive::derive384(shared, &[], &info)
}

fn failed() -> BackupError {
    config("recipient key establishment failed")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Written by `recipient-vectors.mjs` with Node's OpenSSL, not by this module.
    const VECTORS: &str = include_str!("testdata/recipient-vectors.json");

    #[test]
    fn every_suite_round_trips_and_binds_its_encapsulation() {
        for suite in RecipientSuite::ALL {
            let made = generate_identity(suite).unwrap();
            let recipient = Recipient::parse("offline", made.recipient.as_bytes()).unwrap();
            let identity = RecoveryIdentity::parse("offline", &made.identity).unwrap();
            assert_eq!(recipient.suite(), suite);
            assert_eq!(recipient.kek_id(), made.kek_id);
            assert_eq!(identity.kek_id(), made.kek_id);
            let (encapsulation, kek) = recipient.encapsulate().unwrap();
            assert_eq!(encapsulation.len(), suite.encapsulation_len());
            assert_eq!(*identity.decapsulate(&encapsulation).unwrap(), *kek);
            assert_ne!(recipient.encapsulate().unwrap().0, encapsulation);
            for at in [0, encapsulation.len() - 1] {
                let mut changed = encapsulation.clone();
                changed[at] ^= 1;
                assert!(identity.decapsulate(&changed).map_or(true, |k| *k != *kek));
            }
            assert!(identity.decapsulate(&encapsulation[1..]).is_err());
            let other = generate_identity(suite).unwrap();
            let other = RecoveryIdentity::parse("other", &other.identity).unwrap();
            assert!(
                other
                    .decapsulate(&encapsulation)
                    .map_or(true, |k| *k != *kek)
            );
        }
        assert_eq!(RecipientSuite::default(), RecipientSuite::MlKem1024);
    }

    #[test]
    fn independent_vectors_open() {
        let vectors: serde_json::Value = serde_json::from_str(VECTORS).unwrap();
        for vector in vectors["suites"].as_array().unwrap() {
            let text = |name: &str| vector[name].as_str().unwrap();
            let suite = RecipientSuite::parse(text("suite")).unwrap();
            let identity = RecoveryIdentity::parse("v", text("identity").as_bytes()).unwrap();
            let recipient = Recipient::parse("v", text("recipient").as_bytes()).unwrap();
            assert_eq!(identity.suite(), suite);
            assert_eq!(recipient.kek_id(), text("kekId"));
            assert_eq!(identity.kek_id(), text("kekId"));
            let encapsulation = STANDARD.decode(text("encapsulation")).unwrap();
            let kek = identity.decapsulate(&encapsulation).unwrap();
            assert_eq!(crate::blob::hex(kek.as_ref()), text("kek"));
        }
    }

    #[test]
    fn malformed_and_unknown_files_are_refused_without_their_content() {
        let made = generate_identity(RecipientSuite::P384).unwrap();
        let other = generate_identity(RecipientSuite::P384).unwrap();
        let identity = String::from_utf8(made.identity.to_vec()).unwrap();
        let secret = identity.trim_end().rsplit(' ').next().unwrap();
        // An identity is not accepted as a recipient, and the error does not show it.
        let error = Recipient::parse("x", identity.as_bytes()).unwrap_err();
        assert!(!error.to_string().contains(secret));
        assert!(!format!("{made:?}").contains(secret));
        let parsed = RecoveryIdentity::parse("x", identity.as_bytes()).unwrap();
        assert!(!format!("{parsed:?}").contains(secret));

        let newer = made.recipient.replacen("/1 ", "/2 ", 1);
        let error = Recipient::parse("x", newer.as_bytes()).unwrap_err();
        assert!(error.to_string().contains("newer release"), "{error}");
        for bad in [
            made.recipient.replacen("/1 ", "/01 ", 1),
            made.recipient.replacen("/1 ", "/x ", 1),
            made.recipient.replacen("p384", "p256", 1),
            made.recipient.replacen("p384", "ml-kem-1024", 1),
            format!("{} extra", made.recipient.trim_end()),
            "sparkles-recipient/1 p384".into(),
            String::new(),
        ] {
            assert!(Recipient::parse("x", bad.as_bytes()).is_err(), "{bad}");
        }
        // The private key of one pair with the public key of another.
        let other = String::from_utf8(other.identity.to_vec()).unwrap();
        let mixed = other.trim_end().rsplit_once(' ').unwrap().0.to_owned() + " " + secret;
        let error = RecoveryIdentity::parse("x", mixed.as_bytes()).unwrap_err();
        assert!(error.to_string().contains("disagree"), "{error}");
    }
}
