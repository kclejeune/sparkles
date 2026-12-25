//! Private files under `<data>/auth/` (directory 0700, files 0600) and time helpers.

use anyhow::{Context, Result, bail};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde::ser::{Serialize, SerializeMap, Serializer};
use std::io::Write;
use std::path::Path;

/// An issuance or authentication overlapped an exclusive authority update, so
/// its result belongs to a generation that no longer holds. The caller retries.
#[derive(Debug)]
pub struct AuthorityChanged;

impl std::fmt::Display for AuthorityChanged {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("authorization changed during authentication")
    }
}

impl std::error::Error for AuthorityChanged {}

/// Unix seconds.
pub fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

pub fn rfc3339(secs: i64) -> String {
    chrono::DateTime::from_timestamp(secs, 0)
        .unwrap_or_default()
        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

pub fn parse_rfc3339(s: &str) -> Option<i64> {
    chrono::DateTime::parse_from_rfc3339(s)
        .ok()
        .map(|d| d.timestamp())
}

/// Create `dir` (and parents) with mode 0700.
pub fn private_dir(dir: &Path) -> Result<()> {
    std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
            .with_context(|| format!("chmod 700 {}", dir.display()))?;
    }
    Ok(())
}

/// Replace `path` durably with mode 0600: a temporary file created 0600 before any byte
/// is written, synced, renamed over `path`, then the directory synced.
pub fn write_private(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    let tmp = std::path::PathBuf::from(tmp);
    let _ = std::fs::remove_file(&tmp);
    {
        let mut o = std::fs::OpenOptions::new();
        o.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            o.mode(0o600);
        }
        let mut f = o
            .open(&tmp)
            .with_context(|| format!("creating {}", tmp.display()))?;
        f.write_all(bytes)?;
        f.sync_all()?;
    }
    std::fs::rename(&tmp, path).with_context(|| format!("writing {}", path.display()))?;
    crate::state::sync_dir(
        path.parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new(".")),
    )
}

/// The member that holds the records of a format 2 file.
const RECORDS: &str = "records";

/// The records of a token or session file. Format 1 holds them in `member`. Format 2 is
/// written when a client certificate owns one of them, a kind of identity that earlier
/// releases do not know. Those releases parse `member` before they look at the format, so
/// format 2 leaves it empty and holds the records in [`RECORDS`], and they refuse the file
/// by its format instead of calling it corrupt.
struct RecordFile<'a, T> {
    member: &'static str,
    records: &'a [T],
    certs: bool,
}

impl<T: Serialize> Serialize for RecordFile<'_, T> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(None)?;
        if self.certs {
            let none: &[T] = &[];
            map.serialize_entry("format", &2)?;
            map.serialize_entry(self.member, none)?;
            map.serialize_entry(RECORDS, self.records)?;
        } else {
            map.serialize_entry("format", &1)?;
            map.serialize_entry(self.member, self.records)?;
        }
        map.end()
    }
}

/// Write `records` in the lowest format that holds them. `certs` says whether a client
/// certificate owns one of them.
pub fn write_records<T: Serialize>(
    path: &Path,
    member: &'static str,
    records: &[T],
    certs: bool,
) -> Result<()> {
    let file = RecordFile {
        member,
        records,
        certs,
    };
    write_private(path, &serde_json::to_vec_pretty(&file)?)
}

#[derive(Deserialize)]
struct Format {
    format: u64,
}

/// The members of a token or session file, in either format.
#[derive(Deserialize)]
struct Members<T> {
    tokens: Option<Vec<T>>,
    sessions: Option<Vec<T>>,
    records: Option<Vec<T>>,
}

/// The records that [`write_records`] wrote, or none when there is no file. The format is
/// checked before the records are parsed. A corrupt file is an error. The records are
/// parsed from the text and not from a [`serde_json::Value`], which keeps the last of two
/// members with one name, so that the next write would lose the first.
pub fn read_records<T: DeserializeOwned>(path: &Path, member: &str) -> Result<Vec<T>> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
    };
    let corrupt = || format!("{} is corrupt", path.display());
    let Format { format } = serde_json::from_slice(&bytes).with_context(corrupt)?;
    if !matches!(format, 1 | 2) {
        bail!(
            "{}: unknown format {format}, written by a newer release",
            path.display()
        );
    }
    let file: Members<T> = serde_json::from_slice(&bytes).with_context(corrupt)?;
    let named = match member {
        "tokens" => file.tokens,
        "sessions" => file.sessions,
        _ => None,
    };
    let records = match (format, named, file.records) {
        (1, Some(records), None) => Some(records),
        (2, Some(none), Some(records)) if none.is_empty() => Some(records),
        _ => None,
    };
    records.with_context(corrupt)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn private_files() {
        let d = tempfile::tempdir().unwrap();
        let dir = d.path().join("auth");
        private_dir(&dir).unwrap();
        let f = dir.join("x.json");
        write_private(&f, b"{}").unwrap();
        write_private(&f, b"[]").unwrap();
        assert_eq!(std::fs::read(&f).unwrap(), b"[]");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(&f), 0o600);
            assert_eq!(mode(&dir), 0o700);
        }
        assert_eq!(parse_rfc3339(&rfc3339(1_800_000_000)), Some(1_800_000_000));
    }

    #[test]
    fn record_files_have_the_lowest_format() {
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join("tokens.json");
        let read = || read_records::<u32>(&f, "tokens");
        assert!(read().unwrap().is_empty());
        let json = || -> serde_json::Value {
            serde_json::from_slice(&std::fs::read(&f).unwrap()).unwrap()
        };
        write_records(&f, "tokens", &[1, 2], false).unwrap();
        assert_eq!(json(), serde_json::json!({ "format": 1, "tokens": [1, 2] }));
        assert_eq!(read().unwrap(), [1, 2]);
        write_records(&f, "tokens", &[1, 2], true).unwrap();
        // an earlier release needs `tokens` before it refuses the format
        assert_eq!(
            json(),
            serde_json::json!({ "format": 2, "tokens": [], "records": [1, 2] })
        );
        assert_eq!(read().unwrap(), [1, 2]);

        // the format is refused before records that this release cannot parse
        std::fs::write(&f, r#"{"format": 3, "tokens": ["new"]}"#).unwrap();
        let e = read().unwrap_err().to_string();
        assert!(e.contains("unknown format 3"), "{e}");
        for corrupt in [
            "{not json",
            "[]",
            "{}",
            r#"{"format": 1}"#,
            r#"{"format": 2, "tokens": [1]}"#,
        ] {
            std::fs::write(&f, corrupt).unwrap();
            let e = read().unwrap_err().to_string();
            assert!(e.contains("is corrupt"), "{corrupt}: {e}");
        }

        // a repeated member would lose records with the next write
        #[derive(Debug, Deserialize)]
        #[allow(dead_code)]
        struct Record {
            id: u32,
        }
        for (json, valid) in [
            (r#"{"format": 1, "tokens": [{"id": 1}]}"#, true),
            (r#"{"format": 1, "format": 1, "tokens": []}"#, false),
            (
                r#"{"format": 1, "tokens": [{"id": 1}], "tokens": []}"#,
                false,
            ),
            (r#"{"format": 1, "tokens": [{"id": 1, "id": 2}]}"#, false),
            (
                r#"{"format": 1, "tokens": [], "records": [{"id": 1}]}"#,
                false,
            ),
            (
                r#"{"format": 2, "tokens": [], "records": [{"id": 1}]}"#,
                true,
            ),
            (
                r#"{"format": 1, "format": 2, "tokens": [], "records": []}"#,
                false,
            ),
            (
                r#"{"format": 2, "tokens": [], "records": [{"id": 1}], "records": []}"#,
                false,
            ),
            (
                r#"{"format": 2, "tokens": [], "tokens": [], "records": []}"#,
                false,
            ),
            (
                r#"{"format": 2, "tokens": [], "records": [{"id": 1, "id": 2}]}"#,
                false,
            ),
            (
                r#"{"format": 2, "tokens": [{"id": 1}], "records": []}"#,
                false,
            ),
            (r#"{"format": 2, "records": [{"id": 1}]}"#, false),
        ] {
            std::fs::write(&f, json).unwrap();
            match read_records::<Record>(&f, "tokens") {
                Ok(records) => assert!(valid && records.len() == 1, "{json}: {records:?}"),
                Err(e) => assert!(
                    !valid && e.to_string().contains("is corrupt"),
                    "{json}: {e}"
                ),
            }
        }
        for name in ["tokens.json", "sessions.json"] {
            assert_eq!(sparkles::formats::settings_file(name).unwrap().writes, 2);
        }
    }
}
