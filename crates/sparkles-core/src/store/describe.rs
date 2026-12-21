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
    let format = if matches!(s.mode, crate::sparql::describe::DescribeMode::Query(_)) {
        2
    } else {
        1
    };
    v.as_object_mut()
        .expect("an object")
        .insert("format".into(), format.into());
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
            let format = crate::formats::check_settings(DESCRIBE_FILE, &v)?;
            let options = DescribeOptions::from_json(&v)
                .map_err(|e| Error::Corrupt(format!("{DESCRIBE_FILE}: {e}")))?;
            if format == 1
                && matches!(
                    options.mode,
                    crate::sparql::describe::DescribeMode::Query(_)
                )
            {
                return Err(Error::Corrupt(
                    "query handlers require describe.json format 2".into(),
                ));
            }
            Ok(options)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(DescribeOptions::default()),
        Err(e) => Err(e.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn describe_versions_preserve_builtin_and_query_modes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(DESCRIBE_FILE);
        for (mode, version) in [("cbd", 1), ("query:custom", 2)] {
            let settings = DescribeOptions {
                mode: crate::sparql::describe::DescribeMode::parse(mode).unwrap(),
                ..Default::default()
            };
            let bytes = settings_bytes(&settings);
            let json: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(json["format"], version);
            std::fs::write(&path, bytes).unwrap();
            assert_eq!(read_settings(dir.path()).unwrap(), settings);
        }
        std::fs::write(path, br#"{"format":1,"mode":"query:custom"}"#).unwrap();
        assert!(read_settings(dir.path()).is_err());
    }

    #[test]
    fn a_newer_describe_file_is_unsupported() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(DESCRIBE_FILE), br#"{"format": 3}"#).unwrap();
        let e = read_settings(dir.path()).expect_err("refused");
        assert!(matches!(e, Error::Unsupported(_)), "{e:?}");
    }
}
