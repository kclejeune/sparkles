//! Additional dataset settings have a closed path grammar independent of replication.
use crate::{BackupError, Code, Result};
use sparkles_core::replication::registry::{BackupDisposition, dataset_config};
use sparkles_core::store::{CapturedFile, FileSource};
use std::path::Path;

pub(crate) const FEATURE: &str = "dataset-config/1";

pub(crate) fn included(path: &str) -> bool {
    dataset_config(path).is_some()
}

pub(crate) fn paused(path: &str) -> Option<String> {
    (dataset_config(path) == Some(BackupDisposition::Paused))
        .then(|| format!("restore-paused/{path}"))
}

// Validate the final selection, including any memory-backed overrides. The
// schema is a separate payload only for an uploaded (not graph-backed) setting.
fn check_json(path: &str, bytes: &[u8], schema: bool) -> Result<()> {
    if path == "git-sync.json" {
        return sparkles_core::formats::check_git_sync_backup(bytes).map_err(|e| match e {
            sparkles_core::Error::Unsupported(reason) => {
                BackupError::new(Code::IncompatibleFormat, reason)
            }
            _ => BackupError::invalid_backup(path, "invalid Git sync configuration"),
        });
    }
    let value: serde_json::Value = serde_json::from_slice(bytes)
        .map_err(|_| BackupError::invalid_backup(path, "invalid dataset settings JSON"))?;
    sparkles_core::formats::check_settings(path, &value).map_err(|e| match e {
        sparkles_core::Error::Unsupported(reason) => {
            BackupError::new(Code::IncompatibleFormat, reason)
        }
        _ => BackupError::invalid_backup(path, "invalid settings version"),
    })?;
    if path == "rdfs.json"
        && (!value.is_object()
            || match &value["graph"] {
                serde_json::Value::Null => !schema,
                serde_json::Value::String(_) => schema,
                _ => true,
            })
    {
        return Err(BackupError::invalid_backup(
            path,
            "inconsistent rdfs-schema.nt and rdfs.json",
        ));
    }
    Ok(())
}

pub(crate) fn check_capture(files: &[CapturedFile]) -> Result<()> {
    let schema = files.iter().any(|f| f.path == "rdfs-schema.nt");
    for f in files
        .iter()
        .filter(|f| included(&f.path) && f.path.ends_with(".json"))
    {
        let FileSource::Bytes(bytes) = &f.src else {
            return Err(BackupError::invalid_backup(
                &f.path,
                "expected captured settings bytes",
            ));
        };
        check_json(&f.path, bytes, schema)?;
    }
    Ok(())
}

pub(crate) fn check_download(root: &Path, files: &[crate::FileEntry]) -> Result<()> {
    let schema = files.iter().any(|f| f.path == "rdfs-schema.nt");
    for f in files
        .iter()
        .filter(|f| included(&f.path) && f.path.ends_with(".json"))
    {
        let path = paused(&f.path).unwrap_or_else(|| f.path.clone());
        let bytes = crate::run::read(root, &path)?
            .ok_or_else(|| BackupError::invalid_backup(&path, "missing settings"))?;
        check_json(&f.path, &bytes, schema)?;
    }
    Ok(())
}
