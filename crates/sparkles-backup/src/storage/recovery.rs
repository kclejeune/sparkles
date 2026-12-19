//! A trusted inventory distinguishes even a second valid, locked manifest
//! from the one the operator intended to restore. Never delete the shadow.
use super::{ObjectLockMode, RetentionHead, retention, s3::unavailable};
use crate::{BackupError, Code, Ctl, Manifest, Repository, Result, layout, manifest};
use futures::{StreamExt, TryStreamExt};
use object_store::{GetResult, ObjectStore, ObjectStoreExt, path::Path};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use uuid::Uuid;

/// S3 version IDs and the stored manifest digest for one backup. Save this
/// record outside the writable repository while the backup is trusted.
/// An untrusted writer may itself apply retention to a replacement.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProtectedVersions {
    pub format: u32,
    pub repository_id: Uuid,
    pub name: String,
    pub backup_id: Uuid,
    pub manifest: String,
    /// SHA-256 of the exact stored bytes, including any encryption envelope.
    pub manifest_sha256: String,
    /// Blob ID to S3 version ID.
    pub blobs: BTreeMap<String, String>,
}

impl ProtectedVersions {
    fn check(&self, repo: &Repository) -> Result<()> {
        if self.format != 1 {
            return Err(BackupError::new(
                Code::IncompatibleFormat,
                "unknown Object Lock inventory format",
            ));
        }
        let valid = |v: &str| !v.is_empty() && v != "null";
        if !repo.has_object_lock()
            || self.repository_id != repo.id()
            || !layout::valid_backup_name(&self.name)
            || !valid(&self.manifest)
            || !layout::valid_blob_id(&self.manifest_sha256)
            || self
                .blobs
                .iter()
                .any(|(id, v)| !layout::valid_blob_id(id) || !valid(v))
        {
            return Err(BackupError::new(
                Code::InvalidRequest,
                "invalid Object Lock inventory for this repository",
            ));
        }
        Ok(())
    }

    pub(crate) async fn read(
        &self,
        repo: &Repository,
        security: &crate::security::Security,
    ) -> Result<Manifest> {
        self.check(repo)?;
        let (m, _, digest) = repo
            .protected_manifest(&self.name, Some(&self.manifest), security)
            .await?;
        let ids = blob_ids(&m);
        if digest != self.manifest_sha256
            || m.id != self.backup_id
            || ids.len() != self.blobs.len()
            || ids.iter().any(|id| !self.blobs.contains_key(*id))
        {
            return Err(BackupError::invalid_backup(
                "versions",
                "inventory does not match the protected manifest",
            ));
        }
        Ok(m)
    }
}

fn blob_ids(m: &Manifest) -> BTreeSet<&str> {
    m.all_files()
        .flat_map(|f| f.blobs.iter().map(|b| b.id.as_str()))
        .collect()
}

impl Repository {
    /// Capture version IDs without downloading cold blobs. Recovery checks each
    /// payload and the restored files against the selected manifest.
    pub async fn protected_versions(&self, name: &str, ctl: &Ctl) -> Result<ProtectedVersions> {
        ctl.check()?;
        if !self.has_object_lock() || !layout::valid_backup_name(name) {
            return Err(BackupError::new(
                Code::InvalidRequest,
                "expected an Object Lock repository and a valid backup name",
            ));
        }
        let security = self.security().await?;
        let (m, version, manifest_sha256) = self.protected_manifest(name, None, &security).await?;
        let blobs = futures::stream::iter(blob_ids(&m))
            .map(|id| async move {
                ctl.check()?;
                let object = self
                    .store
                    .get_opts(&layout::blob_key(id), RetentionHead::options())
                    .await?;
                Ok::<_, BackupError>((id.to_owned(), self.protected_version(&object, None)?))
            })
            .buffer_unordered(self.config.concurrency())
            .try_collect()
            .await?;
        Ok(ProtectedVersions {
            format: 1,
            repository_id: self.id(),
            name: name.into(),
            backup_id: m.id,
            manifest: version,
            manifest_sha256,
            blobs,
        })
    }

    /// Compare current version IDs to a trusted inventory. A delete marker
    /// also hides its predecessor. Never trust the current manifest for the
    /// list of blobs that must be checked.
    pub async fn shadowed_objects(
        &self,
        versions: &ProtectedVersions,
        ctl: &Ctl,
    ) -> Result<Vec<Path>> {
        versions.check(self)?;
        let keys = std::iter::once((layout::manifest_key(&versions.name), &versions.manifest))
            .chain(
                versions
                    .blobs
                    .iter()
                    .map(|(id, version)| (layout::blob_key(id), version)),
            );
        futures::stream::iter(keys)
            .map(|(key, version)| async move {
                ctl.check()?;
                let shadowed = match self.store.head(&key).await {
                    Ok(meta) => meta.version.as_ref() != Some(version),
                    Err(error) if crate::repo::is_not_found(&error) => true,
                    Err(error) => return Err(BackupError::from(error)),
                };
                Ok(shadowed.then_some(key))
            })
            .buffered(self.config.concurrency())
            .try_filter_map(|key| async move { Ok(key) })
            .try_collect()
            .await
    }

    async fn protected_manifest(
        &self,
        name: &str,
        version: Option<&String>,
        security: &crate::security::Security,
    ) -> Result<(Manifest, String, String)> {
        let mut opts = RetentionHead::options();
        opts.head = false;
        opts.version = version.cloned();
        let got = self
            .store
            .get_opts(&layout::manifest_key(name), opts)
            .await?;
        let actual = self.protected_version(&got, version)?;
        let (m, stored) = manifest::read_manifest(got, name, security).await?;
        if m.name != name || m.repository_id != self.id() {
            return Err(BackupError::invalid_backup(
                "manifest",
                "wrong protected backup name or repository",
            ));
        }
        manifest::validate_for_repo(
            &m,
            &self.marker,
            sparkles_core::formats::READABLE_INDEX_FORMATS,
        )?;
        Ok((m, actual, crate::blob::blob_id(&stored)))
    }

    pub(crate) fn protected_version(
        &self,
        got: &GetResult,
        expected: Option<&String>,
    ) -> Result<String> {
        let lock = self
            .object_lock()
            .ok_or_else(|| unavailable("Object Lock is not configured"))?;
        let (head, version) = retention(got)?;
        if expected.is_some_and(|v| *v != version)
            || !head.retained()?
            || head
                .mode()?
                .is_none_or(|mode| mode != lock.mode && mode != ObjectLockMode::Compliance)
            || (lock.legal_hold && !head.legal_hold()?)
        {
            return Err(unavailable(format!(
                "{} did not return the expected protected version",
                got.meta.location
            )));
        }
        Ok(version)
    }
}
