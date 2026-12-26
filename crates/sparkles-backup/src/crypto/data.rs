//! The blobs of a write-only repository. Each operation that writes blobs makes one
//! random data key, which exists only in its memory, and wraps that key to every
//! recipient of the active epoch. The header of each blob carries the wraps, so a host
//! without an identity cannot open a blob again, not even one it wrote itself.
//!
//! | Offset | Bytes | Field |
//! |---:|---:|---|
//! | 0 | 4 | `SPKB` |
//! | 4 | 1 | blob format, 1 |
//! | 5 | 1 | 0 |
//! | 6 | 1 | 3, a blob under a wrapped data key |
//! | 7 | 1 | format of the wrapped data key, 1 |
//! | 8 | 4 | key epoch, little-endian |
//! | 12 | 2 | length of the wraps, little-endian |
//! | 14 | 2 | 0 |
//! | 16 | 16 | salt of the blob's own key |
//! | 32 | n | the wraps, one for each recipient |
//! | 32 + n | 48 | HMAC-SHA384 of the header, the repository id and the blob id |
//!
//! A wrap is the suite's byte, the first 16 bytes of the recipient's SHA-384 fingerprint,
//! the key encapsulation, and the data key sealed under the key it establishes. The HMAC
//! key derives from the epoch's master key. The HMAC shows every handle, with or without
//! an identity, that a holder of the master key wrote the header.

use super::{
    memory::LockedKey,
    objects::{EpochKeys, MAX_PIECE_BYTES, decode_id, invalid, stored_blob_limit},
    primitive,
    recipients::{Recipient, RecipientSuite, RecoveryIdentity},
};
use crate::{BackupError, Code, Result, blob};
use sparkles_core::formats::BACKUP_DATA_KEYS;
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
};
use uuid::Uuid;

/// Byte 6 of a blob under a wrapped data key. The schemes use 1 and 2.
const MARKING: u8 = 3;
const FIXED: usize = 32;
const KEY_HASH: usize = 16;
const SEALED_KEY: usize = primitive::KEY_BYTES + primitive::TAG_BYTES;
/// The most recipients one repository has.
pub(crate) const MAX_RECIPIENTS: usize = 8;
/// How much larger a stored blob can be than [`stored_blob_limit`] allows, which already
/// counts the fixed part of the header and the tag of the content.
const EXTRA: usize = primitive::SHA384_BYTES
    + MAX_RECIPIENTS * (1 + KEY_HASH + RecipientSuite::MAX_ENCAPSULATION + SEALED_KEY);
/// The smallest stored blob: one P-384 recipient and the smallest sealed content.
pub(crate) const MIN_STORED: u64 =
    (FIXED + 1 + KEY_HASH + 97 + SEALED_KEY + primitive::SHA384_BYTES + primitive::TAG_BYTES)
        as u64;

const KEY_INFO: &[u8] = b"sparkles/f11/repo/data-key";
const HEADER_INFO: &[u8] = b"sparkles/f11/repo/blob-header";
const BLOB_INFO: &[u8] = b"sparkles/f11/repo/data-blob";

/// The size limit of a stored blob with `plain` bytes of content.
pub(crate) fn stored_limit(plain: u64) -> Result<u64> {
    Ok(stored_blob_limit(plain)? + EXTRA as u64)
}

pub(crate) fn read_capability_required(message: &str) -> BackupError {
    BackupError::new(Code::ReadCapabilityRequired, message)
}

/// The data key of one writing operation with its wraps.
pub(crate) struct DataKey {
    epoch: u32,
    secret: LockedKey,
    wraps: Vec<u8>,
}

fn suite_byte(suite: RecipientSuite) -> u8 {
    match suite {
        RecipientSuite::MlKem1024 => 1,
        RecipientSuite::P384MlKem1024 => 2,
        RecipientSuite::P384 => 3,
    }
}

/// The associated data of one wrap. `head` is its suite byte and key hash.
fn wrap_aad(repository: Uuid, epoch: u32, head: &[u8]) -> Vec<u8> {
    let mut aad = KEY_INFO.to_vec();
    aad.push(0);
    aad.extend_from_slice(repository.as_bytes());
    aad.extend_from_slice(&epoch.to_le_bytes());
    aad.extend_from_slice(head);
    aad
}

impl DataKey {
    pub fn generate(repository: Uuid, epoch: u32, recipients: &[Recipient]) -> Result<Self> {
        if recipients.is_empty() || recipients.len() > MAX_RECIPIENTS {
            return Err(invalid(
                "invalid recipient count of a write-only repository",
            ));
        }
        let secret = primitive::random_key()?;
        let mut wraps = Vec::new();
        for recipient in recipients {
            let mut head = vec![suite_byte(recipient.suite())];
            head.extend_from_slice(&recipient.digest()[..KEY_HASH]);
            let (encapsulation, kek) = recipient.encapsulate()?;
            // The encapsulation establishes a fresh key, which seals only this value.
            let sealed = primitive::seal(
                kek.as_ref(),
                [0; 12],
                &wrap_aad(repository, epoch, &head),
                secret.as_ref(),
            )?;
            wraps.extend_from_slice(&head);
            wraps.extend_from_slice(&encapsulation);
            wraps.extend_from_slice(&sealed);
        }
        Ok(Self {
            epoch,
            secret: LockedKey::new(secret)?,
            wraps,
        })
    }
}

struct Wrap<'a> {
    /// the suite byte and the key hash
    head: &'a [u8],
    suite: RecipientSuite,
    encapsulation: &'a [u8],
    sealed: &'a [u8],
}

fn parse_wraps(mut bytes: &[u8]) -> Result<Vec<Wrap<'_>>> {
    let malformed = || invalid("invalid wrapped data keys in a blob header");
    let mut wraps = Vec::new();
    while let Some(byte) = bytes.first() {
        let suite = RecipientSuite::ALL
            .into_iter()
            .find(|suite| suite_byte(*suite) == *byte)
            .ok_or_else(malformed)?;
        let length = suite.encapsulation_len();
        let (wrap, rest) = bytes
            .split_at_checked(1 + KEY_HASH + length + SEALED_KEY)
            .ok_or_else(malformed)?;
        let (head, body) = wrap.split_at(1 + KEY_HASH);
        let (encapsulation, sealed) = body.split_at(length);
        wraps.push(Wrap {
            head,
            suite,
            encapsulation,
            sealed,
        });
        bytes = rest;
    }
    if wraps.is_empty() || wraps.len() > MAX_RECIPIENTS {
        return Err(malformed());
    }
    Ok(wraps)
}

/// The header of a stored blob, whose lengths and markings are checked but which is not
/// authenticated until [`Header::verify`].
pub(crate) struct Header<'a> {
    pub epoch: u32,
    salt: &'a [u8],
    wraps: &'a [u8],
    tag: &'a [u8],
    /// everything before the tag
    tagged: &'a [u8],
    /// everything before the content
    whole: &'a [u8],
    content: &'a [u8],
}

impl<'a> Header<'a> {
    pub fn parse(stored: &'a [u8]) -> Result<Self> {
        if stored.len() < FIXED {
            return Err(invalid("truncated encrypted blob header"));
        }
        if stored[..4] != *blob::MAGIC
            || stored[4] != blob::FORMAT
            || stored[5] != 0
            || stored[6] != MARKING
        {
            return Err(invalid("invalid encrypted blob header"));
        }
        let format = u32::from(stored[7]);
        if !BACKUP_DATA_KEYS.reads(format) {
            let refusal = BACKUP_DATA_KEYS.refuse("encrypted blob", format, None);
            return Err(BackupError::new(
                Code::IncompatibleFormat,
                refusal.to_string(),
            ));
        }
        let length = usize::from(u16::from_le_bytes([stored[12], stored[13]]));
        let tagged = FIXED + length;
        let whole = tagged + primitive::SHA384_BYTES;
        if stored[14..16] != [0; 2] || stored.len() < whole + primitive::TAG_BYTES {
            return Err(invalid("invalid encrypted blob header"));
        }
        Ok(Self {
            epoch: u32::from_le_bytes(stored[8..12].try_into().expect("length checked")),
            salt: &stored[16..FIXED],
            wraps: &stored[FIXED..tagged],
            tag: &stored[tagged..whole],
            tagged: &stored[..tagged],
            whole: &stored[..whole],
            content: &stored[whole..],
        })
    }

    /// Check that a holder of the epoch's master key wrote this header for blob `id`.
    pub fn verify(&self, keys: &EpochKeys, id: &str) -> Result<()> {
        if self.epoch != keys.epoch
            || !primitive::mac384_verify(
                header_key(keys)?.as_ref(),
                &bound(self.tagged, keys, id)?,
                self.tag,
            )
        {
            return Err(invalid("an encrypted blob header failed authentication"));
        }
        Ok(())
    }
}

fn header_key(keys: &EpochKeys) -> Result<zeroize::Zeroizing<[u8; 32]>> {
    primitive::derive384(keys.master.as_ref(), &[], HEADER_INFO)
}

/// `header` with the repository and blob it belongs to.
fn bound(header: &[u8], keys: &EpochKeys, id: &str) -> Result<Vec<u8>> {
    let mut bytes = Vec::with_capacity(header.len() + 48);
    bytes.extend_from_slice(header);
    bytes.extend_from_slice(keys.repository.as_bytes());
    bytes.extend_from_slice(&decode_id(id)?);
    Ok(bytes)
}

impl EpochKeys {
    /// Seal one blob of a write-only repository under `data`.
    pub fn seal_data_blob(&self, data: &DataKey, plain: &[u8]) -> Result<blob::Encoded> {
        if data.epoch != self.epoch {
            return Err(invalid("a data key belongs to another epoch"));
        }
        let (codec, id, inner) = self.seal_inner(plain, true)?;
        let salt = primitive::random::<16>()?;
        let mut bytes = Vec::with_capacity(
            FIXED + data.wraps.len() + primitive::SHA384_BYTES + inner.len() + primitive::TAG_BYTES,
        );
        bytes.extend_from_slice(blob::MAGIC);
        bytes.extend_from_slice(&[blob::FORMAT, 0, MARKING, BACKUP_DATA_KEYS.writes as u8]);
        bytes.extend_from_slice(&self.epoch.to_le_bytes());
        let length = u16::try_from(data.wraps.len())
            .map_err(|_| invalid("the wrapped data keys exceed their limit"))?;
        bytes.extend_from_slice(&length.to_le_bytes());
        bytes.extend_from_slice(&[0; 2]);
        bytes.extend_from_slice(&salt);
        bytes.extend_from_slice(&data.wraps);
        let tag = primitive::mac384(header_key(self)?.as_ref(), &bound(&bytes, self, &id)?);
        bytes.extend_from_slice(&tag);
        let key = primitive::derive384(data.secret.as_ref(), &salt, BLOB_INFO)?;
        let content = primitive::seal(key.as_ref(), [0; 12], &bound(&bytes, self, &id)?, &inner)?;
        bytes.extend_from_slice(&content);
        Ok(blob::Encoded {
            bytes: bytes.into(),
            codec,
            id,
        })
    }

    /// Open a blob whose header is verified.
    pub fn open_data_blob(
        &self,
        header: &Header<'_>,
        data: &LockedKey,
        id: &str,
        expected: u64,
    ) -> Result<Vec<u8>> {
        if expected > MAX_PIECE_BYTES
            || header.content.len() as u64 + FIXED as u64 > stored_blob_limit(expected)?
        {
            return Err(invalid("invalid encrypted blob size"));
        }
        let key = primitive::derive384(data.as_ref(), header.salt, BLOB_INFO)?;
        let inner = primitive::open(
            key.as_ref(),
            [0; 12],
            &bound(header.whole, self, id)?,
            header.content,
        )?;
        self.open_inner(&inner, id, Some(expected))
    }
}

/// How many data keys a snapshot keeps unwrapped. One operation writes all its blobs
/// under one key, so a backup needs about as many keys as backups its blobs come from.
const OPENED: usize = 32;

/// The data keys a snapshot has unwrapped, by the hash of their wraps.
#[derive(Default)]
pub(crate) struct Opened {
    keys: Mutex<VecDeque<([u8; primitive::SHA384_BYTES], Arc<LockedKey>)>>,
    /// Fail as on a host without protected memory for another key.
    #[cfg(test)]
    pub refuse_memory: std::sync::atomic::AtomicBool,
}

impl Opened {
    /// The data key of a verified header.
    pub fn data_key(
        &self,
        header: &Header<'_>,
        repository: Uuid,
        identities: &[RecoveryIdentity],
    ) -> Result<Arc<LockedKey>> {
        let mut hashed = header.epoch.to_le_bytes().to_vec();
        hashed.extend_from_slice(header.wraps);
        let hash = primitive::sha384(&hashed);
        let find = |opened: &VecDeque<([u8; 48], Arc<LockedKey>)>| {
            opened
                .iter()
                .find(|(known, _)| *known == hash)
                .map(|(_, key)| key.clone())
        };
        if let Some(key) = find(&self.keys.lock().unwrap()) {
            return Ok(key);
        }
        let secret = unwrap(header, repository, identities)?;
        #[cfg(test)]
        if self
            .refuse_memory
            .load(std::sync::atomic::Ordering::Relaxed)
        {
            return Err(super::memory::unavailable());
        }
        let key = Arc::new(LockedKey::new(secret)?);
        let mut opened = self.keys.lock().unwrap();
        // Another reader may have unwrapped the same key meanwhile.
        if let Some(key) = find(&opened) {
            return Ok(key);
        }
        if opened.len() == OPENED {
            opened.pop_front();
        }
        opened.push_back((hash, key.clone()));
        Ok(key)
    }
}

fn unwrap(
    header: &Header<'_>,
    repository: Uuid,
    identities: &[RecoveryIdentity],
) -> Result<zeroize::Zeroizing<[u8; 32]>> {
    let wraps = parse_wraps(header.wraps)?;
    for identity in identities {
        let digest = identity.digest();
        let Some(wrap) = wraps
            .iter()
            .find(|wrap| wrap.suite == identity.suite() && wrap.head[1..] == digest[..KEY_HASH])
        else {
            continue;
        };
        // A bad encapsulation is a fault of the blob, not of this handle's keys.
        let kek = identity
            .decapsulate(wrap.encapsulation)
            .map_err(|_| invalid("a wrapped data key has an invalid key encapsulation"))?;
        let opened = primitive::open(
            kek.as_ref(),
            [0; 12],
            &wrap_aad(repository, header.epoch, wrap.head),
            wrap.sealed,
        )?;
        let mut key = zeroize::Zeroizing::new([0; 32]);
        if opened.len() != key.len() {
            return Err(invalid("invalid data key size"));
        }
        key.copy_from_slice(&opened);
        return Ok(key);
    }
    let expected: Vec<_> = wraps
        .iter()
        .map(|wrap| super::recipients::kek_id(&wrap.head[1..]))
        .collect();
    Err(
        read_capability_required("no configured recovery identity opens this backup's data key")
            .with("expectedKekIds", expected),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::generate_identity;

    #[test]
    fn an_invalid_encapsulation_is_a_fault_of_the_blob() {
        let made = generate_identity(RecipientSuite::P384).unwrap();
        let recipient = Recipient::parse("reader", made.recipient.as_bytes()).unwrap();
        let identity = RecoveryIdentity::parse("reader", &made.identity).unwrap();
        let repository = Uuid::new_v4();
        let keys = EpochKeys::new(repository, 1, primitive::random_key().unwrap()).unwrap();
        let mut data = DataKey::generate(repository, 1, &[recipient]).unwrap();
        // A holder of the writer key authenticates a malformed P-384 point.
        data.wraps[1 + KEY_HASH] = 0;
        let sealed = keys.seal_data_blob(&data, b"plain").unwrap();
        let header = Header::parse(&sealed.bytes).unwrap();
        header.verify(&keys, &sealed.id).unwrap();
        let opened = Opened::default().data_key(&header, repository, &[identity]);
        assert_eq!(opened.err().unwrap().code(), Code::InvalidBackup);
    }
}
