use super::{
    objects::{EpochKeys, Scheme},
    primitive,
    recipients::{Recipient, RecipientSuite, RecoveryIdentity},
};
use crate::{BackupError, Code, Result};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use uuid::Uuid;
use zeroize::Zeroizing;

pub const MAX_SLOTS: usize = 32;
pub const MAX_SLOT_BYTES: usize = 16384;
/// The slot format written for new slots of an ordinary repository. Format 3 names the
/// repository scheme and may hold a key encapsulation for a recipient. Format 2 has
/// neither and is still read. A format 1 slot of a pre-release repository is refused with
/// the dump-and-reload message, as every pre-release form is (spec X16 Phase 1).
pub const SLOT_FORMAT: u32 = 3;
/// The format of every slot of a write-only repository. It binds the slot to that kind of
/// repository, and a recipient's slot holds the public key that writers wrap data keys to.
pub const WRITE_ONLY_SLOT_FORMAT: u32 = sparkles_core::formats::BACKUP_SLOTS.writes;

/// The format of a repository's new slots.
pub(super) fn slot_format(write_only: bool) -> u32 {
    if write_only {
        WRITE_ONLY_SLOT_FORMAT
    } else {
        SLOT_FORMAT
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum LocalKeySource {
    File,
    Env,
    Credential,
    Command,
}
impl LocalKeySource {
    fn name(self) -> &'static str {
        match self {
            Self::File => "file",
            Self::Env => "env",
            Self::Credential => "credential",
            Self::Command => "command",
        }
    }
}

/// An explicit resolved KEK; provider lookup is never inferred from HTTP input.
#[derive(Clone)]
pub struct LocalKey {
    pub label: String,
    pub source: LocalKeySource,
    pub(crate) secret: std::sync::Arc<super::memory::LockedKey>,
}
impl std::fmt::Debug for LocalKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LocalKey")
            .field("label", &self.label)
            .field("source", &self.source)
            .field("secret", &"[redacted]")
            .finish()
    }
}
impl LocalKey {
    /// Pass a [`Zeroizing`] buffer to avoid leaving an unzeroized copy of the key
    /// with the caller. A plain array is accepted for compatibility and tests.
    pub fn new(
        label: impl Into<String>,
        source: LocalKeySource,
        key: impl Into<Zeroizing<[u8; 32]>>,
    ) -> Result<Self> {
        let key = key.into();
        let label = label.into();
        check_label(&label)?;
        Ok(Self {
            label,
            source,
            secret: std::sync::Arc::new(super::memory::LockedKey::new(key)?),
        })
    }
}

#[derive(Clone)]
pub struct Passphrase {
    pub label: String,
    secret: std::sync::Arc<super::memory::LockedKey>,
}
impl std::fmt::Debug for Passphrase {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Passphrase")
            .field("label", &self.label)
            .field("secret", &"[redacted]")
            .finish()
    }
}
impl Passphrase {
    pub fn new(label: impl Into<String>, passphrase: Vec<u8>) -> Result<Self> {
        let secret = Zeroizing::new(passphrase);
        let label = label.into();
        check_label(&label)?;
        if secret.is_empty() || secret.len() > 4096 {
            return Err(config("passphrase length must be 1..4096 bytes"));
        }
        Ok(Self {
            label,
            secret: std::sync::Arc::new(super::memory::LockedKey::from_bytes(secret)?),
        })
    }
}

/// The algorithms a handle accepts for a repository and its key slots. A policy limits
/// algorithm choices. It does not claim compliance, which also depends on a validated
/// module and on how keys are managed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum KeyPolicy {
    /// Every supported scheme, key input and recipient suite.
    #[default]
    Standard,
    /// Refuse a recipient suite without a post-quantum part.
    PostQuantum,
    /// Only the algorithms of CNSA 2.0: scheme 2 with SHA-384, 256-bit symmetric keys
    /// and ML-KEM-1024 recipients. Passphrases, hybrid and classical recipients are
    /// refused.
    Cnsa2,
}
impl KeyPolicy {
    pub const ALL: [Self; 3] = [Self::Standard, Self::PostQuantum, Self::Cnsa2];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Standard => "standard",
            Self::PostQuantum => "post-quantum",
            Self::Cnsa2 => "cnsa-2.0",
        }
    }
    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|policy| policy.as_str() == name)
    }
    /// Whether some slot of a readable format can fail [`Self::check_slot`].
    pub(crate) fn restricts_slots(self) -> bool {
        self != Self::Standard
    }
    fn refuse(self, what: &str) -> BackupError {
        config(&format!("the {} key policy refuses {what}", self.as_str()))
    }
    pub(crate) fn check_scheme(self, scheme: Scheme) -> Result<()> {
        if self == Self::Cnsa2 && scheme != Scheme::V2 {
            return Err(self.refuse("a repository of scheme sparkles-repo-v1"));
        }
        Ok(())
    }
    pub(crate) fn check_passphrase(self) -> Result<()> {
        if self == Self::Cnsa2 {
            return Err(self.refuse("a passphrase"));
        }
        Ok(())
    }
    pub(crate) fn check_suite(self, suite: RecipientSuite) -> Result<()> {
        let allowed = match self {
            Self::Standard => true,
            Self::PostQuantum => suite.post_quantum(),
            Self::Cnsa2 => suite == RecipientSuite::MlKem1024,
        };
        if allowed {
            return Ok(());
        }
        Err(self.refuse(&format!("the recipient suite {}", suite.as_str())))
    }
    pub(crate) fn check_slot(self, slot: &Slot) -> Result<()> {
        if slot.is_passphrase() {
            self.check_passphrase()?;
        }
        if let Some(kem) = &slot.kem {
            self.check_suite(kem.suite()?)?;
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Default)]
pub struct EncryptionOptions {
    pub keys: Vec<LocalKey>,
    pub passphrases: Vec<Passphrase>,
    /// Public keys that initialization and rotation also wrap the master key to. They
    /// open nothing.
    pub recipients: Vec<Recipient>,
    /// Private keys of recipients. Alone they open a repository read-only. In a
    /// write-only repository a key or passphrase can stand beside them. It then opens
    /// the repository, and the identities only read blobs.
    pub identities: Vec<RecoveryIdentity>,
    /// Initialize a repository whose blobs only the holders of the recipients' identities
    /// can read, and refuse to open one that is not write-only. A write-only repository
    /// also opens without this.
    pub write_only: bool,
    /// The algorithms this handle accepts.
    pub policy: KeyPolicy,
    /// Explicitly accept initializing with just one recovery slot.
    pub single_key_ok: bool,
}
impl EncryptionOptions {
    pub fn check(&self, initializing: bool) -> Result<()> {
        let symmetric = self.keys.len() + self.passphrases.len();
        let total = symmetric + self.recipients.len() + self.identities.len();
        if total == 0 {
            return Err(required());
        }
        if total > 8 {
            return Err(config("at most 8 explicit key inputs are supported"));
        }
        let mut labels = HashSet::new();
        for label in self
            .keys
            .iter()
            .map(|k| &k.label)
            .chain(self.passphrases.iter().map(|k| &k.label))
            .chain(self.recipients.iter().map(|k| &k.label))
            .chain(self.identities.iter().map(|k| &k.label))
        {
            check_label(label)?;
            if !labels.insert(label) {
                return Err(config("key labels must be unique"));
            }
        }
        if !self.passphrases.is_empty() {
            self.policy.check_passphrase()?;
        }
        for suite in self
            .recipients
            .iter()
            .map(Recipient::suite)
            .chain(self.identities.iter().map(RecoveryIdentity::suite))
        {
            self.policy.check_suite(suite)?;
        }
        if self.recovery_only() {
            if total != self.identities.len() {
                return Err(config(
                    "a recovery identity cannot be combined with recipients unless a key or passphrase is also supplied",
                ));
            }
            if initializing {
                return Err(config(
                    "a recovery identity is read-only and cannot initialize a repository",
                ));
            }
            return Ok(());
        }
        if symmetric == 0 {
            return Err(config(
                "a recipient's public key opens nothing; a key or passphrase is also required",
            ));
        }
        if !initializing {
            return Ok(());
        }
        if self.write_only {
            if self.recipients.is_empty() {
                return Err(config(
                    "a write-only repository requires a recipient, whose identity reads its backups",
                ));
            }
            if self.recipients.len() == 1 && !self.single_key_ok {
                return Err(config(
                    "one recipient of a write-only repository requires explicit single_key_ok",
                ));
            }
            check_distinct(&self.recipients)?;
        } else if !self.identities.is_empty() {
            return Err(mixed_identity());
        }
        if total == 1 && !self.single_key_ok {
            return Err(config("one slot requires explicit single_key_ok"));
        }
        Ok(())
    }
    /// Whether these inputs open a repository through recovery identities. Anyone who
    /// can write to the bucket can wrap a key of their own to a public key, so such a
    /// handle never writes. A key or passphrase beside the identities opens every slot
    /// itself, which authenticates the repository.
    pub fn recovery_only(&self) -> bool {
        !self.identities.is_empty() && self.keys.is_empty() && self.passphrases.is_empty()
    }
}

/// The refusal of an identity beside a key outside a write-only repository.
pub(super) fn mixed_identity() -> BackupError {
    config(
        "a recovery identity cannot be combined with other key inputs unless the repository is write-only",
    )
}

pub(super) fn check_distinct(recipients: &[Recipient]) -> Result<()> {
    let mut seen = HashSet::new();
    if recipients.iter().all(|key| seen.insert(key.digest())) {
        return Ok(());
    }
    Err(config(
        "the recipients of a write-only repository must differ",
    ))
}

/// The descriptor's list of recipients.
pub(super) fn recipient_list(recipients: &[Recipient]) -> Vec<String> {
    recipients.iter().map(Recipient::fingerprint).collect()
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Descriptor {
    pub scheme: String,
    pub cipher: String,
    pub ids: String,
    pub kdf: String,
    pub epochs: Vec<Epoch>,
    pub padding: String,
    /// Whether blobs are sealed under data keys that only recipients can unwrap.
    pub write_only: bool,
    /// The SHA-384 fingerprints of the active epoch's recipients in a write-only
    /// repository. A writer wraps data keys to exactly these, so nobody without the
    /// master key can add a reader or remove one by changing key slots.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub recipients: Vec<String>,
    /// The scheme's HMAC over the repository id and every other descriptor field, under
    /// a subkey of the active epoch's master key. Scheme 1 descriptors written before
    /// this field existed have none. They are accepted until this host has seen an
    /// authenticated descriptor for the repository. Scheme 2 always requires it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mac: Option<String>,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Epoch {
    pub epoch: u32,
    pub state: String,
    pub created: String,
}
impl Descriptor {
    pub fn new() -> Self {
        Self::with_scheme(Scheme::CURRENT)
    }
    pub fn with_scheme(scheme: Scheme) -> Self {
        Self {
            scheme: scheme.name().into(),
            cipher: "aes-256-gcm".into(),
            ids: scheme.ids().into(),
            kdf: scheme.kdf().into(),
            epochs: vec![Epoch {
                epoch: 1,
                state: "active".into(),
                created: crate::now_rfc3339(),
            }],
            padding: "padme".into(),
            write_only: false,
            recipients: Vec::new(),
            mac: None,
        }
    }
    pub fn parse(value: &serde_json::Value) -> Result<Self> {
        let value: Self = serde_json::from_value(value.clone()).map_err(|_| incompatible())?;
        let mut ids = HashSet::new();
        let scheme = Scheme::parse(&value.scheme).ok_or_else(incompatible)?;
        if value.cipher != "aes-256-gcm"
            || value.ids != scheme.ids()
            || value.kdf != scheme.kdf()
            || value.padding != "padme"
            || (value.write_only && scheme != Scheme::V2)
            || value.write_only == value.recipients.is_empty()
            || value.recipients.len() > super::data::MAX_RECIPIENTS
            || value.recipients.iter().collect::<HashSet<_>>().len() != value.recipients.len()
            || value
                .recipients
                .iter()
                .any(|hash| hash.len() != 2 * primitive::SHA384_BYTES || !is_lower_hex(hash))
            || value.epochs.is_empty()
            || value.epochs.len() > MAX_SLOTS
            || value.epochs.iter().filter(|e| e.state == "active").count() != 1
            || value.epochs.iter().any(|e| {
                e.epoch == 0
                    || !ids.insert(e.epoch)
                    || !matches!(e.state.as_str(), "active" | "retired")
                    || chrono::DateTime::parse_from_rfc3339(&e.created).is_err()
            })
            || value
                .mac
                .as_ref()
                .is_some_and(|mac| mac.len() != scheme.mac_hex() || !is_lower_hex(mac))
        {
            return Err(incompatible());
        }
        // Rotation always activates a new highest epoch and retirement never removes
        // the active one, so an older epoch can never legitimately become active again.
        if value.active() != value.max_epoch() {
            return Err(tampered("the active key epoch is not the newest epoch"));
        }
        Ok(value)
    }
    /// The scheme of a parsed descriptor.
    pub fn scheme(&self) -> Scheme {
        Scheme::parse(&self.scheme).expect("descriptor checked")
    }
    pub fn active(&self) -> u32 {
        self.epochs
            .iter()
            .find(|e| e.state == "active")
            .expect("descriptor checked")
            .epoch
    }
    pub fn max_epoch(&self) -> u32 {
        self.epochs.iter().map(|e| e.epoch).max().unwrap_or(0)
    }
    /// The same descriptor without its authentication tag.
    pub fn unsigned(&self) -> Self {
        Self {
            mac: None,
            ..self.clone()
        }
    }
    fn signed_bytes(&self, repository: Uuid) -> Vec<u8> {
        let mut bytes = DESCRIPTOR_INFO.to_vec();
        bytes.push(0);
        bytes.extend_from_slice(repository.as_bytes());
        bytes.extend_from_slice(&serde_json::to_vec(&self.unsigned()).expect("serializes"));
        bytes
    }
    fn mac_key(keys: &EpochKeys) -> Result<Zeroizing<[u8; 32]>> {
        keys.scheme
            .derive(keys.master.as_ref(), &[], DESCRIPTOR_INFO)
    }
    /// Authenticate the descriptor under the active epoch's master key.
    pub fn sign(&mut self, keys: &EpochKeys) -> Result<()> {
        if keys.epoch != self.active() || keys.scheme != self.scheme() {
            return Err(config("descriptor must be signed by its active epoch"));
        }
        let key = Self::mac_key(keys)?;
        let bytes = self.signed_bytes(keys.repository);
        self.mac = Some(match keys.scheme {
            Scheme::V1 => crate::blob::hex(&primitive::mac(key.as_ref(), &bytes)),
            Scheme::V2 => crate::blob::hex(&primitive::mac384(key.as_ref(), &bytes)),
        });
        Ok(())
    }
    /// Check the tag under the active epoch's master key. A scheme 1 descriptor without
    /// a tag is a legacy one, and the caller decides whether to accept it.
    pub fn verify(&self, keys: &EpochKeys) -> Result<()> {
        let Some(mac) = &self.mac else {
            return match self.scheme() {
                Scheme::V1 => Ok(()),
                Scheme::V2 => Err(tampered("repository key epoch metadata has no tag")),
            };
        };
        let tag = parse_hex(mac).ok_or_else(incompatible)?;
        let key = Self::mac_key(keys)?;
        let bytes = self.signed_bytes(keys.repository);
        let verified = match keys.scheme {
            Scheme::V1 => primitive::mac_verify(key.as_ref(), &bytes, &tag),
            Scheme::V2 => primitive::mac384_verify(key.as_ref(), &bytes, &tag),
        };
        if keys.epoch != self.active() || keys.scheme != self.scheme() || !verified {
            return Err(tampered(
                "repository key epoch metadata failed authentication",
            ));
        }
        Ok(())
    }
}

const DESCRIPTOR_INFO: &[u8] = b"sparkles/f07/repo/descriptor";

fn parse_hex(value: &str) -> Option<Vec<u8>> {
    value
        .as_bytes()
        .chunks(2)
        .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok())
        .collect()
}

fn is_lower_hex(value: &str) -> bool {
    value
        .bytes()
        .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Argon {
    pub algorithm: String,
    pub memory_kib: u32,
    pub passes: u32,
    pub lanes: u32,
    pub salt: String,
}
impl Argon {
    fn new() -> Result<Self> {
        Ok(Self {
            algorithm: "argon2id".into(),
            memory_kib: 65536,
            passes: 3,
            lanes: 4,
            salt: STANDARD.encode(primitive::random::<16>()?),
        })
    }
    fn derive(&self, phrase: &[u8]) -> Result<Zeroizing<[u8; 32]>> {
        // Validate BEFORE any expensive allocation. Only the scheme1 KDF profile is
        // accepted in this slice, so hostile metadata cannot amplify resource use.
        if self.algorithm != "argon2id"
            || self.memory_kib != 65536
            || self.passes != 3
            || self.lanes != 4
        {
            return Err(config("unsupported or excessive passphrase KDF parameters"));
        }
        let salt = super::objects::decode_bounded(&self.salt, 16)?;
        if salt.len() != 16 {
            return Err(config("invalid passphrase salt"));
        }
        let params = argon2::Params::new(self.memory_kib, self.passes, self.lanes, Some(32))
            .map_err(|_| config("invalid passphrase KDF parameters"))?;
        let mut key = Zeroizing::new([0; 32]);
        argon2::Argon2::new(argon2::Algorithm::Argon2id, argon2::Version::V0x13, params)
            .hash_password_into(phrase, &salt, key.as_mut())
            .map_err(|_| config("passphrase KDF failed"))?;
        Ok(key)
    }
}

/// The key establishment of a recipient's slot.
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Kem {
    pub suite: String,
    /// The base64 encapsulation, whose length the suite fixes.
    pub enc: String,
}
impl Kem {
    pub fn suite(&self) -> Result<RecipientSuite> {
        RecipientSuite::parse(&self.suite)
            .ok_or_else(|| config("unsupported key slot recipient suite"))
    }
    fn encapsulation(&self) -> Result<Vec<u8>> {
        let length = self.suite()?.encapsulation_len();
        let bytes = super::objects::decode_bounded(&self.enc, length)?;
        if bytes.len() != length {
            return Err(config("invalid key encapsulation size"));
        }
        Ok(bytes)
    }
}

/// The `source` of a slot that wraps to a recipient.
const RECIPIENT_SOURCE: &str = "recipient";

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Slot {
    pub kind: String,
    pub format: u32,
    pub id: Uuid,
    pub epoch: u32,
    pub label: String,
    pub created: String,
    pub source: String,
    pub kek_id: String,
    pub nonce: String,
    pub ct: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kdf: Option<Argon>,
    /// The repository's scheme, from format 3.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scheme: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kem: Option<Kem>,
    /// The base64 public key of a recipient, from format 4.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub public: Option<String>,
    /// HMAC-SHA384 over a recipient's slot under a subkey of the master key it wraps.
    /// It shows a holder of the master key that another holder made the slot, which a
    /// wrap to a public key does not show by itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tag: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct KeySlotSummary {
    pub id: Uuid,
    pub epoch: u32,
    pub label: String,
    pub created: String,
    pub source: String,
    pub kek_id: String,
}
impl Slot {
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        if bytes.len() > MAX_SLOT_BYTES {
            return Err(config("key slot exceeds limit"));
        }
        let slot: Self =
            serde_json::from_slice(bytes).map_err(|_| config("invalid key slot metadata"))?;
        if !sparkles_core::formats::BACKUP_SLOTS.reads(slot.format) {
            let refusal =
                sparkles_core::formats::BACKUP_SLOTS.refuse("key slot", slot.format, None);
            return Err(BackupError::new(Code::InvalidConfig, refusal.to_string()));
        }
        check_label(&slot.label)?;
        let (source, fingerprint) = slot
            .kek_id
            .split_once(':')
            .ok_or_else(|| config("invalid key fingerprint"))?;
        if slot.kind != "sparkles-key-slot"
            || slot.id.is_nil()
            || slot.epoch == 0
            || chrono::DateTime::parse_from_rfc3339(&slot.created).is_err()
            || !matches!(
                slot.source.as_str(),
                "file" | "env" | "credential" | "command" | "passphrase" | RECIPIENT_SOURCE
            )
            || source != slot.source
            || fingerprint.len() != 12
            || !is_lower_hex(fingerprint)
            || (slot.source == "passphrase") != slot.kdf.is_some()
            || (slot.source == RECIPIENT_SOURCE) != slot.kem.is_some()
            || slot.kem.is_some() != slot.tag.is_some()
            || (slot.format >= 3) != slot.scheme.is_some()
            || (slot.format < 3 && slot.kem.is_some())
            || (slot.write_only() && slot.kem.is_some()) != slot.public.is_some()
            || slot
                .tag
                .as_ref()
                .is_some_and(|tag| tag.len() != 2 * primitive::SHA384_BYTES || !is_lower_hex(tag))
        {
            return Err(config("unsupported key slot metadata"));
        }
        if super::objects::decode_bounded(&slot.nonce, 12)?.len() != 12
            || super::objects::decode_bounded(&slot.ct, 48)?.len() != 48
        {
            return Err(config("invalid wrapped key size"));
        }
        slot.scheme()?;
        if let Some(kem) = &slot.kem {
            kem.encapsulation()?;
        }
        if let Some(recipient) = slot.write_only_recipient()?
            && recipient.kek_id() != slot.kek_id
        {
            return Err(config(
                "a key slot's public key differs from its fingerprint",
            ));
        }
        // Validate KDF profile before attempting supplied passphrases.
        if let Some(kdf) = &slot.kdf
            && (kdf.algorithm != "argon2id"
                || kdf.memory_kib != 65536
                || kdf.passes != 3
                || kdf.lanes != 4
                || super::objects::decode_bounded(&kdf.salt, 16)?.len() != 16)
        {
            return Err(config("unsupported or excessive passphrase KDF parameters"));
        }
        Ok(slot)
    }
    /// The repository scheme. Format 2 predates scheme 2 and names none.
    pub fn scheme(&self) -> Result<Scheme> {
        match &self.scheme {
            None => Ok(Scheme::V1),
            Some(name) => Scheme::parse(name).ok_or_else(|| config("unsupported key slot scheme")),
        }
    }
    /// Whether this is a slot of a write-only repository.
    pub fn write_only(&self) -> bool {
        self.format == WRITE_ONLY_SLOT_FORMAT
    }
    /// The recipient whose public key this slot holds.
    pub fn write_only_recipient(&self) -> Result<Option<Recipient>> {
        match (&self.kem, &self.public) {
            (Some(kem), Some(public)) => {
                Recipient::from_slot(&self.label, kem.suite()?, public).map(Some)
            }
            _ => Ok(None),
        }
    }
    pub fn local(keys: &EpochKeys, key: &LocalKey, format: u32) -> Result<Self> {
        let (source, kek) = (key.source.name(), key.secret.as_ref().as_ref());
        let kek_id = fingerprint(format, source, kek);
        Self::wrap(keys, format, &key.label, source, kek_id, kek, None, None)
    }
    pub fn passphrase(keys: &EpochKeys, key: &Passphrase, format: u32) -> Result<Self> {
        let kdf = Argon::new()?;
        let kek = kdf.derive(key.secret.as_ref().as_ref())?;
        let source = "passphrase";
        let kek_id = fingerprint(format, source, kek.as_ref());
        Self::wrap(
            keys,
            format,
            &key.label,
            source,
            kek_id,
            kek.as_ref(),
            Some(kdf),
            None,
        )
    }
    pub fn recipient(keys: &EpochKeys, key: &Recipient, format: u32) -> Result<Self> {
        let (encapsulation, kek) = key.encapsulate()?;
        let kem = Kem {
            suite: key.suite().as_str().into(),
            enc: STANDARD.encode(encapsulation),
        };
        let public = (format == WRITE_ONLY_SLOT_FORMAT).then(|| key.public());
        let mut slot = Self::wrap(
            keys,
            format,
            &key.label,
            RECIPIENT_SOURCE,
            key.kek_id(),
            kek.as_ref(),
            None,
            Some((kem, public)),
        )?;
        let tag = primitive::mac384(
            Self::tag_key(keys)?.as_ref(),
            &slot.tagged_bytes(keys.repository),
        );
        slot.tag = Some(crate::blob::hex(&tag));
        Ok(slot)
    }
    #[allow(clippy::too_many_arguments)]
    fn wrap(
        keys: &EpochKeys,
        format: u32,
        label: &str,
        source: &str,
        kek_id: String,
        kek: &[u8],
        kdf: Option<Argon>,
        recipient: Option<(Kem, Option<String>)>,
    ) -> Result<Self> {
        check_label(label)?;
        let (kem, public) = recipient.map_or((None, None), |(kem, public)| (Some(kem), public));
        let nonce = primitive::random::<12>()?;
        let mut slot = Self {
            kind: "sparkles-key-slot".into(),
            format,
            id: Uuid::new_v4(),
            epoch: keys.epoch,
            label: label.into(),
            created: crate::now_rfc3339(),
            source: source.into(),
            kek_id,
            nonce: STANDARD.encode(nonce),
            ct: String::new(),
            kdf,
            scheme: Some(keys.scheme.name().into()),
            kem,
            public,
            tag: None,
        };
        let ct = primitive::seal(kek, nonce, &slot.aad(keys.repository), keys.master.as_ref())?;
        slot.ct = STANDARD.encode(ct);
        Ok(slot)
    }
    /// Associated data of the wrap: the repository, epoch and slot id, and from format
    /// 2 the label, creation time, source, `kekId` and KDF parameters as well, so they
    /// cannot be edited without the slot failing to open. Format 3 adds the scheme and
    /// the encapsulation, and format 4 the public key. Format 1 bound only the first three and is no longer read.
    fn aad(&self, repository: Uuid) -> Vec<u8> {
        let mut bytes = repository.as_bytes().to_vec();
        bytes.extend_from_slice(&self.epoch.to_le_bytes());
        bytes.extend_from_slice(self.id.as_bytes());
        if self.format >= 2 {
            let kdf = self
                .kdf
                .as_ref()
                .map(|kdf| serde_json::to_vec(kdf).expect("serializes"))
                .unwrap_or_default();
            let kem = self
                .kem
                .as_ref()
                .map(|kem| serde_json::to_vec(kem).expect("serializes"))
                .unwrap_or_default();
            let mut fields = vec![
                self.label.as_bytes(),
                self.created.as_bytes(),
                self.source.as_bytes(),
                self.kek_id.as_bytes(),
                &kdf,
            ];
            if self.format == 2 {
                bytes.extend_from_slice(b"sparkles/f07/slot-metadata");
            } else {
                bytes.extend_from_slice(if self.write_only() {
                    b"sparkles/f11/slot-metadata/4"
                } else {
                    b"sparkles/f11/slot-metadata/3"
                });
                fields.push(self.scheme.as_deref().unwrap_or_default().as_bytes());
                fields.push(&kem);
                if self.write_only() {
                    fields.push(self.public.as_deref().unwrap_or_default().as_bytes());
                }
            }
            for field in fields {
                bytes.extend_from_slice(&(field.len() as u32).to_le_bytes());
                bytes.extend_from_slice(field);
            }
        }
        bytes
    }
    fn tag_key(keys: &EpochKeys) -> Result<Zeroizing<[u8; 32]>> {
        primitive::derive384(keys.master.as_ref(), &[], b"sparkles/f11/slot-tag")
    }
    fn tagged_bytes(&self, repository: Uuid) -> Vec<u8> {
        let mut bytes = self.aad(repository);
        for field in [&self.nonce, &self.ct] {
            bytes.extend_from_slice(&(field.len() as u32).to_le_bytes());
            bytes.extend_from_slice(field.as_bytes());
        }
        bytes
    }
    /// Check that a recipient's slot was made by a holder of its epoch's master key.
    /// Other slots prove that with their wrap and have no tag.
    pub fn check_tag(&self, keys: &EpochKeys) -> Result<()> {
        if self.kem.is_none() {
            return Ok(());
        }
        let tag = self.tag.as_deref().and_then(parse_hex).unwrap_or_default();
        if self.epoch != keys.epoch
            || !primitive::mac384_verify(
                Self::tag_key(keys)?.as_ref(),
                &self.tagged_bytes(keys.repository),
                &tag,
            )
        {
            return Err(tampered("a recipient's key slot failed authentication"));
        }
        Ok(())
    }
    pub fn is_passphrase(&self) -> bool {
        self.kdf.is_some()
    }
    pub fn open(&self, repository: Uuid, options: &EncryptionOptions) -> Result<Option<EpochKeys>> {
        if let Some(kem) = &self.kem {
            // A key or passphrase opens the repository itself, so that an identity beside
            // it cannot make this handle accept a master key someone else chose.
            if !options.recovery_only() {
                return Ok(None);
            }
            let suite = kem.suite()?;
            let Some(identity) = options
                .identities
                .iter()
                .find(|input| input.suite() == suite && input.kek_id() == self.kek_id)
            else {
                return Ok(None);
            };
            let kek = identity.decapsulate(&kem.encapsulation()?)?;
            let keys = self.unwrap_master(repository, kek.as_ref())?;
            self.check_tag(&keys)?;
            return Ok(Some(keys));
        }
        let mut keks = Vec::new();
        if let Some(kdf) = &self.kdf {
            // Explicit passphrase labels identify their slot, bounding expensive KDF
            // attempts and avoiding evaluation of unrelated untrusted slots.
            for input in &options.passphrases {
                if input.label == self.label {
                    keks.push(kdf.derive(input.secret.as_ref().as_ref())?);
                }
            }
        } else {
            for input in &options.keys {
                // Provider metadata records provenance, not permission to use
                // resolved bytes. Match fingerprints with the stored prefix below
                // so a file/env/credential migration preserves existing wraps.
                let mut kek = Zeroizing::new([0; 32]);
                kek.copy_from_slice(input.secret.as_ref().as_ref());
                keks.push(kek);
            }
        }
        for kek in keks {
            if fingerprint(self.format, &self.source, kek.as_ref()) == self.kek_id {
                return Ok(Some(self.unwrap_master(repository, kek.as_ref())?));
            }
        }
        Ok(None)
    }
    fn unwrap_master(&self, repository: Uuid, kek: &[u8]) -> Result<EpochKeys> {
        let nonce = super::objects::decode_bounded(&self.nonce, 12)?;
        let nonce: [u8; 12] = nonce
            .try_into()
            .map_err(|_| config("invalid key slot nonce"))?;
        let ct = super::objects::decode_bounded(&self.ct, 48)?;
        let opened = primitive::open(kek, nonce, &self.aad(repository), &ct)?;
        if opened.len() != 32 {
            return Err(config("invalid repository master key"));
        }
        let mut master = Zeroizing::new([0; 32]);
        master.copy_from_slice(&opened);
        EpochKeys::with_scheme(self.scheme()?, repository, self.epoch, master)
    }
    pub fn summary(&self) -> KeySlotSummary {
        KeySlotSummary {
            id: self.id,
            epoch: self.epoch,
            label: self.label.clone(),
            created: self.created.clone(),
            source: self.source.clone(),
            kek_id: self.kek_id.clone(),
        }
    }
}

/// The public fingerprint of a symmetric wrapping key.
fn fingerprint(format: u32, source: &str, key: &[u8]) -> String {
    const INFO: &[u8] = b"sparkles/f07/kek-id";
    let id = if format == 2 {
        crate::blob::hex(&primitive::mac(key, INFO)[..6])
    } else {
        crate::blob::hex(&primitive::mac384(key, INFO)[..6])
    };
    format!("{source}:{id}")
}
pub(super) fn check_label(label: &str) -> Result<()> {
    if label.is_empty() || label.len() > 128 || label.chars().any(char::is_control) {
        return Err(config("invalid key slot label"));
    }
    Ok(())
}
pub(crate) fn required() -> BackupError {
    BackupError::new(Code::RepositoryKeyRequired, "repository key is required")
}
pub(crate) fn config(message: &str) -> BackupError {
    BackupError::new(Code::InvalidConfig, message)
}
/// Repository key metadata that fails authentication or consistency checks.
pub(crate) fn tampered(message: &str) -> BackupError {
    BackupError::invalid_backup("encryption", message)
}
pub(super) fn other_kind() -> BackupError {
    config("a key slot does not belong to this kind of repository")
}
pub(super) fn missing_recipients() -> BackupError {
    tampered("the recipients' key slots do not match the repository's recipients")
}
pub(crate) fn incompatible() -> BackupError {
    BackupError::new(
        Code::IncompatibleRepository,
        "unsupported encrypted repository scheme or metadata",
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn local_slots_authenticate_repository_epoch_identity_and_hide_keys() {
        let repo = Uuid::new_v4();
        let master = EpochKeys::new(repo, 1, Zeroizing::new([5; 32])).unwrap();
        let key = LocalKey::new("ops", LocalKeySource::File, [9; 32]).unwrap();
        let slot = Slot::local(&master, &key, SLOT_FORMAT).unwrap();
        let opts = EncryptionOptions {
            keys: vec![key.clone()],
            single_key_ok: true,
            ..Default::default()
        };
        assert_eq!(
            slot.open(repo, &opts).unwrap().unwrap().master.as_ref(),
            master.master.as_ref()
        );
        assert!(slot.open(Uuid::new_v4(), &opts).is_err());
        let mut bad = slot.clone();
        bad.epoch += 1;
        assert!(bad.open(repo, &opts).is_err());
        let bytes = serde_json::to_vec(&slot).unwrap();
        assert!(!String::from_utf8(bytes).unwrap().contains(&"05".repeat(32)));
        assert!(!format!("{key:?}").contains(&"09".repeat(32)));
        let wrong = EncryptionOptions {
            keys: vec![LocalKey::new("wrong", LocalKeySource::File, [3; 32]).unwrap()],
            single_key_ok: true,
            ..Default::default()
        };
        assert!(slot.open(repo, &wrong).unwrap().is_none());
    }
    #[test]
    fn new_slots_bind_their_metadata_and_legacy_slots_are_refused() {
        let repo = Uuid::new_v4();
        let master = EpochKeys::new(repo, 1, Zeroizing::new([6; 32])).unwrap();
        let key = LocalKey::new("ops", LocalKeySource::File, Zeroizing::new([8; 32])).unwrap();
        let opts = EncryptionOptions {
            keys: vec![key.clone()],
            single_key_ok: true,
            ..Default::default()
        };
        let slot = Slot::local(&master, &key, SLOT_FORMAT).unwrap();
        assert_eq!(slot.format, SLOT_FORMAT);
        assert!(slot.open(repo, &opts).unwrap().is_some());
        for edit in [
            (|s: &mut Slot| s.label = "relabeled".into()) as fn(&mut Slot),
            |s| s.created = "2001-01-01T00:00:00Z".into(),
            |s| s.format = 1,
            |s| s.scheme = Some(Scheme::V1.name().into()),
        ] {
            let mut bad = slot.clone();
            edit(&mut bad);
            assert!(bad.open(repo, &opts).is_err());
        }
        // Format 2 computes another fingerprint, so a downgraded slot matches no key.
        let mut downgraded = slot.clone();
        downgraded.format = 2;
        assert!(!matches!(downgraded.open(repo, &opts), Ok(Some(_))));
        // A format 1 slot of a pre-release repository is refused by name with the
        // dump-and-reload message, before its wrap is tried.
        let mut legacy = slot.clone();
        legacy.format = 1;
        let Err(refused) = Slot::parse(&serde_json::to_vec(&legacy).unwrap()) else {
            panic!("a format 1 slot is refused");
        };
        assert!(
            refused.to_string().contains("backup-slots version 1"),
            "{refused}"
        );
        assert!(refused.to_string().contains("sparkles dump"), "{refused}");
        let mut newer = slot.clone();
        newer.format = sparkles_core::formats::BACKUP_SLOTS.writes + 1;
        let Err(refused) = Slot::parse(&serde_json::to_vec(&newer).unwrap()) else {
            panic!("a slot of a newer format is refused");
        };
        assert!(refused.to_string().contains("newer release"), "{refused}");
    }
    #[test]
    fn descriptor_tags_bind_repository_and_epochs() {
        let repo = Uuid::new_v4();
        let keys = EpochKeys::new(repo, 1, Zeroizing::new([4; 32])).unwrap();
        let mut descriptor = Descriptor::new();
        descriptor.sign(&keys).unwrap();
        let parsed = Descriptor::parse(&serde_json::to_value(&descriptor).unwrap()).unwrap();
        parsed.verify(&keys).unwrap();
        let other = EpochKeys::new(Uuid::new_v4(), 1, Zeroizing::new([4; 32])).unwrap();
        assert!(parsed.verify(&other).is_err());
        let mut changed = parsed.clone();
        changed.epochs[0].created = "2001-01-01T00:00:00Z".into();
        assert!(changed.verify(&keys).is_err());
        let mut older_active = descriptor.unsigned();
        older_active.epochs[0].state = "retired".into();
        older_active.epochs.push(Epoch {
            epoch: 2,
            state: "active".into(),
            created: crate::now_rfc3339(),
        });
        assert!(Descriptor::parse(&serde_json::to_value(&older_active).unwrap()).is_ok());
        older_active.epochs[0].state = "active".into();
        older_active.epochs[1].state = "retired".into();
        assert!(Descriptor::parse(&serde_json::to_value(&older_active).unwrap()).is_err());
    }
    #[test]
    fn each_scheme_fixes_its_descriptor_fields_and_tag() {
        let repo = Uuid::new_v4();
        for scheme in [Scheme::V1, Scheme::V2] {
            let master = Zeroizing::new([4; 32]);
            let keys = EpochKeys::with_scheme(scheme, repo, 1, master).unwrap();
            let mut descriptor = Descriptor::with_scheme(scheme);
            // Only scheme 1 has descriptors from before the tag existed.
            assert_eq!(descriptor.verify(&keys).is_ok(), scheme == Scheme::V1);
            descriptor.sign(&keys).unwrap();
            assert_eq!(descriptor.mac.as_ref().unwrap().len(), scheme.mac_hex());
            let value = serde_json::to_value(&descriptor).unwrap();
            Descriptor::parse(&value).unwrap().verify(&keys).unwrap();
            for (field, other) in [
                ("scheme", "sparkles-repo-v3"),
                ("ids", "hmac-sha512"),
                ("kdf", "hkdf-sha512"),
                ("cipher", "aes-128-gcm"),
                ("mac", "00"),
            ] {
                let mut changed = value.clone();
                changed[field] = other.into();
                assert!(Descriptor::parse(&changed).is_err(), "{field}");
            }
        }
        // The fields of one scheme with the name of the other.
        let mut mixed = serde_json::to_value(Descriptor::with_scheme(Scheme::V1)).unwrap();
        mixed["scheme"] = Scheme::V2.name().into();
        assert!(Descriptor::parse(&mixed).is_err());
    }
    /// Objects that `recipient-vectors.mjs` made with Node's OpenSSL. They include what
    /// earlier releases wrote: scheme 1 and a format 2 slot.
    #[test]
    fn independent_repository_vectors_open() {
        let vectors: serde_json::Value =
            serde_json::from_str(include_str!("testdata/recipient-vectors.json")).unwrap();
        let text = |value: &serde_json::Value| value.as_str().unwrap().to_owned();
        let bytes = |value: &serde_json::Value| parse_hex(value.as_str().unwrap()).unwrap();
        let repo = Uuid::parse_str(&text(&vectors["repository"])).unwrap();
        let master: [u8; 32] = bytes(&vectors["master"]).try_into().unwrap();
        for objects in vectors["repositories"].as_array().unwrap() {
            let descriptor = Descriptor::parse(&objects["descriptor"]).unwrap();
            let keys = EpochKeys::with_scheme(descriptor.scheme(), repo, 1, Zeroizing::new(master))
                .unwrap();
            descriptor.verify(&keys).unwrap();
            let manifest = serde_json::to_vec(&objects["manifest"]).unwrap();
            let opened = keys.open_manifest("nightly", &manifest).unwrap();
            assert_eq!(opened.as_slice(), b"{}");
            let blob = STANDARD.decode(text(&objects["blob"]["bytes"])).unwrap();
            let id = text(&objects["blob"]["id"]);
            assert_eq!(keys.blob_id(b"piece"), id);
            assert_eq!(keys.open_blob(&blob, &id, 5).unwrap(), b"piece");
        }
        let kek: [u8; 32] = bytes(&vectors["kek"]).try_into().unwrap();
        let symmetric = EncryptionOptions {
            keys: vec![LocalKey::new("primary", LocalKeySource::File, kek).unwrap()],
            ..Default::default()
        };
        for (value, format, scheme) in [
            (&vectors["slots"][0], 2, Scheme::V1),
            (&vectors["slots"][1], 3, Scheme::V1),
            (&vectors["slots"][2], 3, Scheme::V2),
        ] {
            let slot = Slot::parse(&serde_json::to_vec(value).unwrap()).unwrap();
            assert_eq!(slot.format, format);
            let opened = slot.open(repo, &symmetric).unwrap().unwrap();
            assert_eq!(opened.master.as_ref(), master);
            assert_eq!(opened.scheme, scheme);
        }
        for suite in vectors["suites"].as_array().unwrap() {
            let slot = Slot::parse(&serde_json::to_vec(&suite["slot"]).unwrap()).unwrap();
            let identity =
                RecoveryIdentity::parse("offline", text(&suite["identity"]).as_bytes()).unwrap();
            let recovery = EncryptionOptions {
                identities: vec![identity],
                ..Default::default()
            };
            let opened = slot.open(repo, &recovery).unwrap().unwrap();
            assert_eq!(opened.master.as_ref(), master);
        }
    }
    #[test]
    fn recipient_slots_open_only_with_their_identity_and_bind_every_field() {
        let repo = Uuid::new_v4();
        let master = EpochKeys::new(repo, 1, Zeroizing::new([17; 32])).unwrap();
        for suite in RecipientSuite::ALL {
            let made = super::super::generate_identity(suite).unwrap();
            let recipient = Recipient::parse("offline", made.recipient.as_bytes()).unwrap();
            let identity = RecoveryIdentity::parse("restore", &made.identity).unwrap();
            let slot = Slot::recipient(&master, &recipient, SLOT_FORMAT).unwrap();
            let slot = Slot::parse(&serde_json::to_vec(&slot).unwrap()).unwrap();
            assert_eq!(slot.source, "recipient");
            assert_eq!(slot.kek_id, made.kek_id);
            slot.check_tag(&master).unwrap();
            let opts = EncryptionOptions {
                identities: vec![identity],
                ..Default::default()
            };
            opts.check(false).unwrap();
            let opened = slot.open(repo, &opts).unwrap().unwrap();
            assert_eq!(opened.master.as_ref(), master.master.as_ref());
            assert!(slot.open(Uuid::new_v4(), &opts).is_err());
            for edit in [
                (|s: &mut Slot| s.label = "relabeled".into()) as fn(&mut Slot),
                |s| s.epoch = 2,
                |s| s.scheme = Some(Scheme::V1.name().into()),
                |s| s.tag = Some("00".repeat(48)),
                |s| s.tag = None,
                |s| {
                    let enc = &mut s.kem.as_mut().unwrap().enc;
                    let first = if enc.starts_with('A') { "B" } else { "A" };
                    enc.replace_range(..1, first);
                },
            ] {
                let mut bad = slot.clone();
                edit(&mut bad);
                assert!(bad.open(repo, &opts).is_err());
                assert!(bad.check_tag(&master).is_err());
            }
            for edit in [
                (|s: &mut Slot| s.kem.as_mut().unwrap().suite = "ml-kem-2048".into())
                    as fn(&mut Slot),
                |s| s.kem.as_mut().unwrap().enc = "AAAA".into(),
                |s| s.kem = None,
                |s| s.tag = None,
                |s| s.scheme = None,
                |s| s.scheme = Some("sparkles-repo-v3".into()),
                |s| s.source = "file".into(),
                |s| s.format = 2,
            ] {
                let mut bad = slot.clone();
                edit(&mut bad);
                assert!(Slot::parse(&serde_json::to_vec(&bad).unwrap()).is_err());
            }
            let other = super::super::generate_identity(suite).unwrap();
            let other = EncryptionOptions {
                identities: vec![RecoveryIdentity::parse("restore", &other.identity).unwrap()],
                ..Default::default()
            };
            assert!(slot.open(repo, &other).unwrap().is_none());
            // A slot that anyone made for the public key does not carry the tag of the
            // repository's own master key.
            let forger = EpochKeys::new(repo, 1, Zeroizing::new([18; 32])).unwrap();
            let planted = Slot::recipient(&forger, &recipient, SLOT_FORMAT).unwrap();
            assert!(planted.check_tag(&master).is_err());
        }
    }
    #[test]
    fn policies_and_input_combinations_are_checked() {
        let key = LocalKey::new("ops", LocalKeySource::File, [1; 32]).unwrap();
        let input = |suite| {
            let made = super::super::generate_identity(suite).unwrap();
            (
                Recipient::parse("offline", made.recipient.as_bytes()).unwrap(),
                RecoveryIdentity::parse("offline", &made.identity).unwrap(),
            )
        };
        for policy in KeyPolicy::ALL {
            assert_eq!(KeyPolicy::parse(policy.as_str()), Some(policy));
            for suite in RecipientSuite::ALL {
                let allowed = match policy {
                    KeyPolicy::Standard => true,
                    KeyPolicy::PostQuantum => suite != RecipientSuite::P384,
                    KeyPolicy::Cnsa2 => suite == RecipientSuite::MlKem1024,
                };
                let (recipient, identity) = input(suite);
                let writer = EncryptionOptions {
                    keys: vec![key.clone()],
                    recipients: vec![recipient],
                    policy,
                    ..Default::default()
                };
                assert_eq!(writer.check(true).is_ok(), allowed, "{policy:?} {suite:?}");
                let reader = EncryptionOptions {
                    identities: vec![identity],
                    policy,
                    ..Default::default()
                };
                assert_eq!(reader.check(false).is_ok(), allowed);
                assert!(reader.check(true).is_err());
            }
            let phrase = EncryptionOptions {
                passphrases: vec![Passphrase::new("phrase", b"words".to_vec()).unwrap()],
                policy,
                ..Default::default()
            };
            assert_eq!(phrase.check(false).is_ok(), policy != KeyPolicy::Cnsa2);
            assert_eq!(
                policy.check_scheme(Scheme::V1).is_ok(),
                policy != KeyPolicy::Cnsa2
            );
        }
        let (recipient, identity) = input(RecipientSuite::MlKem1024);
        // A public key alone opens nothing, and an identity stands alone.
        let mut only = EncryptionOptions {
            recipients: vec![recipient],
            ..Default::default()
        };
        assert!(only.check(false).is_err());
        only.keys.push(key.clone());
        only.check(true).unwrap();
        only.recipients[0].label = "ops".into();
        assert!(only.check(false).is_err());
        // Only a write-only repository accepts a key beside an identity, which the
        // descriptor decides when an existing repository is opened.
        let mut mixed = EncryptionOptions {
            keys: vec![key],
            identities: vec![identity],
            single_key_ok: true,
            ..Default::default()
        };
        mixed.check(false).unwrap();
        assert!(!mixed.recovery_only());
        assert!(mixed.check(true).is_err());
        mixed.write_only = true;
        assert!(mixed.check(true).is_err());
        only.recipients[0].label = "offline".into();
        mixed.recipients = only.recipients;
        mixed.identities[0].label = "restore".into();
        mixed.check(true).unwrap();
        mixed.single_key_ok = false;
        assert!(mixed.check(true).is_err());
        let mut again = mixed.recipients[0].clone();
        again.label = "again".into();
        mixed.recipients.push(again);
        assert!(mixed.check(true).is_err());
    }
    #[test]
    fn malicious_argon_parameters_are_rejected_before_derivation() {
        let kdf = Argon {
            algorithm: "argon2id".into(),
            memory_kib: u32::MAX,
            passes: u32::MAX,
            lanes: 4,
            salt: STANDARD.encode([0; 16]),
        };
        assert!(kdf.derive(b"passphrase").is_err());
    }
}
