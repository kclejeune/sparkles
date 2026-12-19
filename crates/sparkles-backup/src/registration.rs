//! Storage controls belong to the operator, outside the writable repository.
//! A versioned companion to each registration lets both the CLI and the
//! runtime check the marker before using an encrypted or plaintext handle.
use crate::{BackupError, Code, RepositoryOptions, Result, layout};
use serde::{Deserialize, Serialize};
use sparkles_core::formats::BACKUP_STORAGE;
use std::path::{Path, PathBuf};

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Registration {
    format: u32,
    options: RepositoryOptions,
}

fn path(config: &Path, name: &str) -> Result<PathBuf> {
    if !layout::valid_repo_name(name) {
        return Err(BackupError::new(
            Code::InvalidName,
            "invalid repository name",
        ));
    }
    let mut file = config.as_os_str().to_owned();
    file.push(format!(".{name}.storage.json"));
    Ok(file.into())
}

impl RepositoryOptions {
    /// Read the options registered next to a TOML file or the API registry.
    pub fn registered(config: &Path, name: &str) -> Result<Self> {
        let file = path(config, name)?;
        let bytes = match std::fs::read(&file) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(e) => return Err(e.into()),
        };
        decode(&file, &bytes)
    }

    /// Store only explicitly requested options. Removing a registration also
    /// removes its requirements.
    pub fn register(&self, config: &Path, name: &str) -> Result<()> {
        let path = path(config, name)?;
        if *self == Self::default() {
            return match std::fs::remove_file(path) {
                Ok(()) => Ok(()),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Err(e) => Err(e.into()),
            };
        }
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let bytes = serde_json::to_vec_pretty(&Registration {
            format: BACKUP_STORAGE.writes,
            options: self.clone(),
        })
        .expect("storage settings serialize");
        sparkles_core::fsutil::write_atomic(&path, &bytes)?;
        Ok(())
    }
}

pub(crate) fn decode(file: &Path, bytes: &[u8]) -> Result<RepositoryOptions> {
    let pin: Registration = serde_json::from_slice(bytes)
        .map_err(|e| BackupError::new(Code::InvalidConfig, format!("{}: {e}", file.display())))?;
    if !BACKUP_STORAGE.reads(pin.format) {
        return Err(BackupError::new(
            Code::IncompatibleFormat,
            "unknown repository storage registration version",
        ));
    }
    Ok(pin.options)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn registration_binds_storage_options_and_refuses_unknown_versions() {
        let root = tempfile::tempdir().unwrap();
        let config = root.path().join("repositories.json");
        let opts = RepositoryOptions {
            content_defined_chunking: true,
            s3_policy: Some(crate::S3WritePolicy {
                storage_class: None,
                object_lock: Some(crate::ObjectLock {
                    mode: crate::ObjectLockMode::Compliance,
                    retention_days: 14,
                    legal_hold: true,
                }),
            }),
        };
        opts.register(&config, "archive").unwrap();
        assert_eq!(
            RepositoryOptions::registered(&config, "archive").unwrap(),
            opts
        );
        assert_eq!(
            RepositoryOptions::registered(&config, "other").unwrap(),
            RepositoryOptions::default()
        );
        let pin = path(&config, "archive").unwrap();
        std::fs::write(&pin, br#"{"format":2,"options":{}}"#).unwrap();
        assert_eq!(
            RepositoryOptions::registered(&config, "archive")
                .unwrap_err()
                .code(),
            Code::IncompatibleFormat
        );
        RepositoryOptions::default()
            .register(&config, "archive")
            .unwrap();
        assert!(!pin.exists());
    }
}
