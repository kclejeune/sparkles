//! One coherent repository encryption snapshot per operation. Plain repositories
//! retain their existing object encoding and SHA256 IDs.
use crate::{Repository, Result, blob};
use bytes::Bytes;
use object_store::PutPayload;
#[cfg(feature = "encryption")]
use std::sync::Arc;

#[derive(Clone, Default)]
pub(crate) enum KeyOptions {
    #[default]
    None,
    #[cfg(feature = "encryption")]
    Local(Arc<crate::crypto::KeyState>),
}

#[derive(Clone, Default)]
pub(crate) struct Security {
    #[cfg(feature = "encryption")]
    pub sealed: Option<Arc<crate::crypto::Snapshot>>,
    /// The data key under which this operation writes blobs of a write-only repository,
    /// made when it writes the first one.
    #[cfg(feature = "encryption")]
    data: Arc<std::sync::Mutex<Option<Arc<crate::crypto::data::DataKey>>>>,
}

pub(crate) enum IdHasher {
    Plain(blob::Hasher),
    #[cfg(feature = "encryption")]
    Sealed(Box<aws_lc_rs::hmac::Context>),
}
impl IdHasher {
    pub fn update(&mut self, bytes: &[u8]) {
        match self {
            Self::Plain(h) => h.update(bytes),
            #[cfg(feature = "encryption")]
            Self::Sealed(h) => h.update(bytes),
        }
    }
    pub fn finish(self) -> String {
        match self {
            Self::Plain(h) => h.finish(),
            #[cfg(feature = "encryption")]
            Self::Sealed(h) => crate::crypto::objects::id_hex((*h).sign().as_ref()),
        }
    }
}
impl Security {
    pub fn encrypted(&self) -> bool {
        #[cfg(feature = "encryption")]
        {
            self.sealed.is_some()
        }
        #[cfg(not(feature = "encryption"))]
        {
            false
        }
    }
    pub fn epoch(&self) -> Option<u32> {
        #[cfg(feature = "encryption")]
        {
            self.sealed.as_ref().map(|keys| keys.descriptor.active())
        }
        #[cfg(not(feature = "encryption"))]
        {
            None
        }
    }
    pub(crate) fn manifest_encryption(&self) -> Option<serde_json::Value> {
        #[cfg(feature = "encryption")]
        if let Some(keys) = &self.sealed {
            let active = keys.active();
            return Some(serde_json::json!({"scheme":active.scheme.name(),"epoch":active.epoch}));
        }
        None
    }

    pub fn id_hasher(&self) -> IdHasher {
        #[cfg(feature = "encryption")]
        if let Some(keys) = &self.sealed {
            return IdHasher::Sealed(Box::new(aws_lc_rs::hmac::Context::with_key(
                &aws_lc_rs::hmac::Key::new(
                    keys.active().scheme.id_algorithm(),
                    keys.active().id.as_ref(),
                ),
            )));
        }
        IdHasher::Plain(blob::Hasher::new())
    }
    pub fn blob_id(&self, plain: &[u8]) -> String {
        let mut hash = self.id_hasher();
        hash.update(plain);
        hash.finish()
    }
    /// Refuse a handle that can write a write-only repository but not read its blobs.
    pub fn check_read(&self) -> Result<()> {
        #[cfg(feature = "encryption")]
        if let Some(keys) = &self.sealed {
            return keys.check_read();
        }
        Ok(())
    }
    /// Whether this handle can read back the blobs that it writes.
    pub fn reads_active_epoch(&self) -> bool {
        #[cfg(feature = "encryption")]
        if let Some(keys) = &self.sealed {
            return keys.reads_active_epoch();
        }
        true
    }
    #[cfg(feature = "encryption")]
    fn data_key(
        &self,
        keys: &crate::crypto::Snapshot,
    ) -> Result<Arc<crate::crypto::data::DataKey>> {
        let mut data = self.data.lock().unwrap();
        if let Some(key) = data.as_ref() {
            return Ok(key.clone());
        }
        Ok(data.insert(Arc::new(keys.data_key()?)).clone())
    }
    pub fn encode(&self, plain: Bytes) -> Result<PutPayload> {
        #[cfg(feature = "encryption")]
        if let Some(keys) = &self.sealed {
            if keys.write_only() {
                let data = self.data_key(keys)?;
                return Ok(PutPayload::from(
                    keys.active().seal_data_blob(&data, &plain)?.bytes,
                ));
            }
            return Ok(PutPayload::from(
                keys.active().seal_blob(&plain, true)?.bytes,
            ));
        }
        Ok(crate::create::encode(plain))
    }
    pub fn decode(&self, stored: &[u8], id: &str, size: u64) -> Result<Vec<u8>> {
        let id = crate::layout::content_id(id);
        #[cfg(feature = "encryption")]
        if let Some(keys) = &self.sealed {
            return keys.open_blob(stored, id, size);
        }
        blob::decode(stored, id, size).map_err(Into::into)
    }
    pub fn blob_limit(&self, size: u64) -> Result<u64> {
        #[cfg(feature = "encryption")]
        if let Some(keys) = &self.sealed {
            return keys.stored_limit(size);
        }
        Ok(blob::HEADER_LEN as u64 + size + size / 64 + 4096)
    }
    pub fn plausible_size(&self, plain: u64, stored: u64) -> bool {
        if self.encrypted() {
            #[cfg(feature = "encryption")]
            let least = match &self.sealed {
                Some(keys) if keys.write_only() => crate::crypto::data::MIN_STORED,
                _ => 48,
            };
            #[cfg(not(feature = "encryption"))]
            let least = 48;
            self.blob_limit(plain)
                .is_ok_and(|limit| stored >= least && stored <= limit)
        } else {
            crate::verify::plausible_size(plain, stored)
        }
    }
    pub fn manifest_limit(&self) -> u64 {
        #[cfg(feature = "encryption")]
        if self.encrypted() {
            return crate::crypto::objects::MAX_STORED_MANIFEST_BYTES;
        }
        crate::layout::MAX_MANIFEST_BYTES
    }
    pub fn seal_manifest(&self, name: &str, plain: Vec<u8>) -> Result<Vec<u8>> {
        #[cfg(feature = "encryption")]
        if let Some(keys) = &self.sealed {
            return keys.active().seal_manifest(name, &plain);
        }
        let _ = name;
        Ok(plain)
    }
    pub fn open_manifest(&self, name: &str, stored: &[u8]) -> Result<crate::Manifest> {
        if !self.encrypted() {
            return self.check_manifest(name, crate::manifest::parse(stored)?, None);
        }
        let (plain, epoch) = self.open_part(name, stored)?;
        let m = crate::manifest::parse(&plain).map_err(|_| {
            crate::BackupError::invalid_backup("manifest", "decrypted manifest does not parse")
        })?;
        self.check_manifest(name, m, epoch)
    }

    pub fn open_part(
        &self,
        name: &str,
        stored: &[u8],
    ) -> Result<(zeroize::Zeroizing<Vec<u8>>, Option<u32>)> {
        #[cfg(feature = "encryption")]
        if let Some(keys) = &self.sealed {
            let epoch = crate::crypto::objects::Envelope::parse(stored)?.epoch;
            return Ok((keys.key(epoch)?.open_manifest(name, stored)?, Some(epoch)));
        }
        let _ = name;
        Ok((zeroize::Zeroizing::new(stored.to_vec()), None))
    }

    pub fn check_manifest(
        &self,
        name: &str,
        manifest: crate::Manifest,
        epoch: Option<u32>,
    ) -> Result<crate::Manifest> {
        #[cfg(feature = "encryption")]
        if let Some(keys) = &self.sealed {
            let epoch = epoch
                .ok_or_else(|| crate::BackupError::invalid_backup("encryption", "missing epoch"))?;
            let key = keys.key(epoch)?;
            if manifest.name != name
                || manifest.repository_id != key.repository
                || manifest
                    .encryption
                    .as_ref()
                    .and_then(|e| e.get("epoch"))
                    .and_then(|e| e.as_u64())
                    != Some(epoch as u64)
                || manifest
                    .encryption
                    .as_ref()
                    .and_then(|e| e.get("scheme"))
                    .and_then(|e| e.as_str())
                    != Some(key.scheme.name())
            {
                return Err(crate::BackupError::invalid_backup(
                    "encryption",
                    "manifest identity, epoch or scheme does not match envelope",
                ));
            }
            return Ok(manifest);
        }
        let _ = epoch;
        let m = manifest;
        if m.is_run() && m.name != name {
            return Err(crate::BackupError::invalid_backup(
                "name",
                "run name differs from its key",
            ));
        }
        if m.encryption.as_ref().is_some_and(|e| !e.is_null()) {
            return Err(crate::BackupError::invalid_backup(
                "encryption",
                "encrypted metadata in a plaintext repository",
            ));
        }
        Ok(m)
    }
}

impl Repository {
    /// Check that this handle can read the content of backups. A write-only repository
    /// opened without a recovery identity writes, lists, checks the presence of and
    /// deletes backups, but answers `read-capability-required` here and to restores,
    /// copies from it and content verification.
    pub async fn check_read_capability(&self) -> Result<()> {
        self.security().await?.check_read()
    }
    /// The snapshot of an operation that stores blobs, taken under the repository's lock.
    /// A write-only repository is refused here when a recipient's key slot is missing.
    pub(crate) async fn sealing_security(&self) -> Result<Security> {
        #[cfg(feature = "encryption")]
        if let KeyOptions::Local(keys) = &self.key_options {
            let dir = self.cache.dir.as_deref();
            let sealed = keys.sealing_snapshot(&self.store, self.marker.id, dir);
            return Ok(Security {
                sealed: Some(sealed.await?),
                ..Security::default()
            });
        }
        self.security().await
    }
    pub(crate) async fn security(&self) -> Result<Security> {
        let _ = &self.key_options;
        #[cfg(feature = "encryption")]
        if let KeyOptions::Local(keys) = &self.key_options {
            return Ok(Security {
                sealed: Some(
                    keys.snapshot(&self.store, self.marker.id, self.cache.dir.as_deref())
                        .await?,
                ),
                ..Security::default()
            });
        }
        Ok(Security::default())
    }
}
