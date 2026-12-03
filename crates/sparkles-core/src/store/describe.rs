//! A dataset's DESCRIBE setting: the [`DescribeOptions`] its queries use unless a request
//! asks for others. A persistent store keeps a setting other than the defaults in
//! `describe.json`, and an in-memory store keeps it in memory.

use super::{Store, sync_dir, write_atomic};
use crate::error::{Error, Result};
use crate::sparql::describe::DescribeOptions;
use std::path::Path;

/// The file in the dataset directory that holds the dataset's DESCRIBE setting.
pub const DESCRIBE_FILE: &str = "describe.json";

impl Store {
    /// The dataset's DESCRIBE setting (the defaults without one).
    pub fn describe_settings(&self) -> DescribeOptions {
        self.describe.read().clone()
    }

    /// Replace the dataset's DESCRIBE setting (`None` or the defaults: remove it). A
    /// persistent store writes `describe.json` before the setting applies.
    pub fn set_describe_settings(&self, s: Option<DescribeOptions>) -> Result<()> {
        let s = s.unwrap_or_default();
        let mut cur = self.describe.write();
        if let Some(root) = &self.root {
            let path = root.join(DESCRIBE_FILE);
            if s.is_default() {
                match std::fs::remove_file(&path) {
                    Ok(()) => sync_dir(root)?,
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(e) => return Err(e.into()),
                }
            } else {
                write_atomic(&path, &settings_bytes(&s))?;
            }
        }
        *cur = s;
        self.bump_query_config_revision();
        Ok(())
    }
}

/// The contents of `describe.json` for setting `s`.
pub(crate) fn settings_bytes(s: &DescribeOptions) -> Vec<u8> {
    let mut v = serde_json::to_value(s).expect("settings serialize");
    v.as_object_mut()
        .expect("an object")
        .insert("format".into(), 1.into());
    let mut bytes = serde_json::to_vec_pretty(&v).expect("json serializes");
    bytes.push(b'\n');
    bytes
}

/// Read a dataset's `describe.json` (the defaults without one).
pub(crate) fn read_settings(root: &Path) -> Result<DescribeOptions> {
    match std::fs::read(root.join(DESCRIBE_FILE)) {
        Ok(b) => {
            let v: serde_json::Value = serde_json::from_slice(&b)
                .map_err(|e| Error::Corrupt(format!("{DESCRIBE_FILE}: {e}")))?;
            crate::formats::check_settings(DESCRIBE_FILE, &v)?;
            DescribeOptions::from_json(&v)
                .map_err(|e| Error::Corrupt(format!("{DESCRIBE_FILE}: {e}")))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(DescribeOptions::default()),
        Err(e) => Err(e.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_newer_describe_file_is_unsupported() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(DESCRIBE_FILE), br#"{"format": 2}"#).unwrap();
        let e = read_settings(dir.path()).expect_err("refused");
        assert!(matches!(e, Error::Unsupported(_)), "{e:?}");
    }
}
