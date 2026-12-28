//! Advisory, non-installable server run metadata. No free-form deployment
//! strings, paths, URIs, secret names or hashes of sensitive inputs enter it.
use crate::{BackupError, Code, Result, SecretSealer, blob};
use serde::{Deserialize, Serialize};
use sparkles_core::store::{CapturedFile, FileSource};

pub(crate) const FEATURE: &str = "config-provenance/1";
pub(crate) const PATH: &str = "config-provenance.json";
pub(crate) const LIMIT: u64 = 64 << 10;

/// Positive projection of the accepted server generation. Absent for offline runs.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ConfigSnapshot {
    pub generation: u64,
    /// Digest of a fixed projection of non-secret policy and limits.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub configuration_digest: Option<String>,
    pub read_only: bool,
    pub auth_enabled: bool,
    pub backup_declared: bool,
    pub settings_file: bool,
    pub models_file: bool,
    pub declared_datasets: usize,
    pub server_locks: usize,
    pub pending_restart: bool,
    pub sealed: bool,
}

impl ConfigSnapshot {
    fn validate(&self) -> Result<()> {
        if self
            .configuration_digest
            .as_deref()
            .is_some_and(|d| !crate::layout::valid_blob_id(d))
        {
            return Err(BackupError::invalid_backup(
                PATH,
                "invalid configuration digest",
            ));
        }
        Ok(())
    }
}

/// The sealer handles are used only to identify the keys of captured ciphertext.
#[derive(Default)]
pub struct RunConfig {
    pub effective: Option<ConfigSnapshot>,
    pub sealers: Vec<SecretSealer>,
}

impl RunConfig {
    pub(crate) fn key_set(&self) -> std::collections::BTreeSet<String> {
        self.sealers.iter().map(SecretSealer::fingerprint).collect()
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfigProvenance {
    format: u32,
    effective: Option<ConfigSnapshot>,
    runtime_files: usize,
    sealed_values: usize,
    required_key_fingerprints: Option<Vec<String>>,
    // A stable comparison of non-sensitive facts, never an input document digest.
    environment: String,
}

fn environment() -> String {
    blob::blob_id(
        format!(
            "sparkles/config-provenance/1/{}/{}/{}",
            env!("CARGO_PKG_VERSION"),
            std::env::consts::OS,
            std::env::consts::ARCH
        )
        .as_bytes(),
    )
}

pub(crate) fn encode(config: RunConfig, files: &[CapturedFile]) -> Result<Vec<u8>> {
    if let Some(snapshot) = &config.effective {
        snapshot.validate()?;
    }
    let mut keys = std::collections::BTreeSet::new();
    let mut sealed_values = 0;
    for f in files {
        let Some(name) = f.path.strip_prefix("secrets/") else {
            continue;
        };
        sealed_values += 1;
        if config.effective.is_some() || !config.sealers.is_empty() {
            let FileSource::Bytes(bytes) = &f.src else {
                unreachable!("server capture owns its bytes")
            };
            let key = config
                .sealers
                .iter()
                .find(|key| key.open(name, bytes).is_ok())
                .ok_or_else(|| {
                    BackupError::new(
                        Code::InvalidRequest,
                        "captured secrets do not match the accepted keys",
                    )
                })?;
            keys.insert(key.fingerprint());
        }
    }
    let known = sealed_values == 0 || !keys.is_empty();
    let bytes = serde_json::to_vec(&ConfigProvenance {
        format: 1,
        effective: config.effective,
        runtime_files: files.len() - sealed_values,
        sealed_values,
        required_key_fingerprints: known.then(|| keys.into_iter().collect()),
        environment: environment(),
    })
    .expect("typed provenance");
    if bytes.len() as u64 > LIMIT {
        return Err(BackupError::new(
            Code::InvalidRequest,
            "oversized provenance",
        ));
    }
    Ok(bytes)
}

/// Only render recognized facts. A mismatch never prevents recovery.
pub(crate) fn decode(bytes: &[u8]) -> Result<ConfigProvenance> {
    let p: ConfigProvenance = serde_json::from_slice(bytes)
        .map_err(|_| BackupError::invalid_backup(PATH, "invalid configuration provenance"))?;
    if p.format != 1 {
        return Err(BackupError::new(
            Code::IncompatibleFormat,
            "unsupported configuration provenance version",
        ));
    }
    if let Some(snapshot) = &p.effective {
        snapshot.validate()?;
    }
    if !crate::layout::valid_blob_id(&p.environment)
        || p.required_key_fingerprints
            .iter()
            .flatten()
            .any(|k| !crate::layout::valid_blob_id(k))
    {
        return Err(BackupError::invalid_backup(
            PATH,
            "invalid provenance identifier",
        ));
    }
    Ok(p)
}

impl ConfigProvenance {
    /// Compare only known facts. Offline targets may have no accepted generation.
    pub fn checklist(&self, target: Option<&ConfigSnapshot>) -> Vec<String> {
        let p = self;
        let mut lines = Vec::new();
        if p.environment != environment()
            || matches!((&p.effective, target), (Some(a), Some(b)) if a != b)
        {
            lines.push("Warning: target configuration differs from the backup. Review declarations before startup.".into());
        }
        if let Some(s) = &p.effective {
            lines.push(format!("Check source generation {} with {} declared datasets and {} server locks. Authentication enabled = {}, read-only = {}, backup configuration supplied = {}.", s.generation, s.declared_datasets, s.server_locks, s.auth_enabled, s.read_only, s.backup_declared));
            if let Some(digest) = &s.configuration_digest {
                lines.push(format!(
                    "Compare source configuration digest {digest} with the target policy."
                ));
            }
            if target.is_none() {
                lines.push("Target settings are unknown offline. Compare the archived declarations before startup.".into());
            }
        } else {
            lines.push("Source declarations are unknown offline. Recover the original deployment configuration separately.".into());
        }
        if let Some(keys) = &p.required_key_fingerprints {
            for key in keys {
                lines.push(format!("Provide sealing key {key} before startup."));
            }
        } else {
            lines.push(
                "Required sealing keys are unknown. Check the historical keys before startup."
                    .into(),
            );
        }
        lines
    }
}

impl crate::Repository {
    /// Read just the authenticated or checksummed advisory file, without extracting a run.
    pub async fn config_provenance(
        &self,
        manifest: &crate::Manifest,
        ctl: &crate::Ctl,
    ) -> Result<Option<ConfigProvenance>> {
        if !manifest.is_run() {
            return Ok(None);
        }
        crate::manifest::validate_for_repo(
            manifest,
            &self.marker,
            sparkles_core::formats::READABLE_INDEX_FORMATS,
            ctl,
        )?;
        let Some(file) = manifest.files.iter().find(|f| f.path == PATH) else {
            return Ok(None);
        };
        let security = self.security().await?;
        security.check_read()?;
        let mut bytes = Vec::with_capacity(file.size as usize);
        for b in &file.blobs {
            bytes.extend(self.fetch_blob(&b.id, b.size, PATH, ctl, &security).await?);
        }
        if blob::blob_id(&bytes) != file.sha256 {
            return Err(BackupError::invalid_backup(
                PATH,
                "provenance checksum mismatch",
            ));
        }
        decode(&bytes).map(Some)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn configuration_digest_is_checked_and_compared_without_echoing_input() {
        let mut source = ConfigSnapshot {
            configuration_digest: Some("1".repeat(64)),
            ..Default::default()
        };
        let run = |snapshot| RunConfig {
            effective: Some(snapshot),
            ..Default::default()
        };
        let bytes = encode(run(source.clone()), &[]).unwrap();
        let p = decode(&bytes).unwrap();
        source.configuration_digest = Some("2".repeat(64));
        assert!(p.checklist(Some(&source)).join(" ").contains("differs"));
        let uri = "https://private:password@host/?token=secret";
        source.configuration_digest = Some(uri.into());
        let error = encode(run(source), &[]).unwrap_err();
        assert!(!error.message().contains("password"));
        let mut doc = serde_json::to_value(p).unwrap();
        doc["effective"]["configurationDigest"] = uri.into();
        let error = decode(&serde_json::to_vec(&doc).unwrap()).unwrap_err();
        assert!(!error.message().contains("password"));
    }

    #[test]
    fn additive_fields_are_ignored_and_never_echoed() {
        let bytes = encode(Default::default(), &[]).unwrap();
        let mut doc: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        doc["future"] = "https://user:password@example.org/?token=private".into();
        doc["environment"] = "0".repeat(64).into();
        let p = decode(&serde_json::to_vec(&doc).unwrap()).unwrap();
        assert!(
            p.checklist(None)
                .iter()
                .any(|line| line.contains("differs"))
        );
        assert!(!serde_json::to_string(&p).unwrap().contains("private"));
        doc["format"] = 2.into();
        assert_eq!(
            decode(&serde_json::to_vec(&doc).unwrap())
                .unwrap_err()
                .code(),
            Code::IncompatibleFormat
        );
    }
}
