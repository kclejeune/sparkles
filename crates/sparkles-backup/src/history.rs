//! F06 retention is opt-in. The writer callback opens all old generations at
//! the same cut as CURRENT and the catalog. Their open descriptors survive a
//! subsequent collection, even if a pin is removed during the upload.

use crate::{BackupError, Code, Manifest, Result, Source};
use sparkles_core::store::{BackupCapture, CapturedFile, FileKind, FileSource, Store};
use std::fs::{self, File};

pub(crate) const FEATURE: &str = "retained-history/1";

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Generation {
    pub name: String,
    pub base_seq: u64,
    pub end_seq: u64,
}

fn inventory(store: &Store) -> Vec<Generation> {
    store
        .backup_generation_ranges()
        .into_iter()
        .map(|(name, base_seq, end_seq)| Generation {
            name,
            base_seq,
            end_seq,
        })
        .collect()
}

impl Source {
    /// Capture main, including its retained generations, policies and named snapshots.
    pub fn with_history(
        store: &Store,
        label: &str,
        control: &sparkles_core::guard::WriteOptions,
    ) -> Result<Self> {
        let (capture, retained) = Retained::capture(store, label, control, &mut || {
            store.capture_import_journal()
        })?;
        Ok(retained.into_source(capture))
    }
}

/// Additional files and ranges taken under the same writer as a dataset capture.
#[doc(hidden)]
pub struct Retained {
    files: Vec<CapturedFile>,
    generations: Vec<Generation>,
}

impl Retained {
    pub fn capture(
        store: &Store,
        label: &str,
        control: &sparkles_core::guard::WriteOptions,
        metadata: &mut dyn FnMut() -> sparkles_core::Result<Option<CapturedFile>>,
    ) -> Result<(BackupCapture, Self)> {
        let root = store.root().filter(|_| !store.is_branch()).ok_or_else(|| {
            BackupError::new(
                Code::BackupUnsupported,
                "retained history requires a persistent main dataset",
            )
        })?;
        let mut retained = Vec::new();
        let mut files = Vec::new();
        let mut pending = Vec::new();
        let capture = store.backup_capture_with_metadata(label, control, &mut || {
            // CURRENT may have switched after the previous attempt. Resample
            // the complete inventory and discard all descriptors from that cut.
            files.clear();
            pending.clear();
            retained = inventory(store);
            let snapshot = store.snapshot();
            let current = &snapshot.generation.name;
            let mut open = |path: String, kind| -> sparkles_core::Result<()> {
                let absolute = root.join(&path);
                if !fs::symlink_metadata(&absolute)?.is_file() {
                    return Err(sparkles_core::Error::Corrupt(format!(
                        "invalid history file {path}"
                    )));
                }
                let file = File::open(absolute)?;
                files.push(CapturedFile {
                    path,
                    kind,
                    len: file.metadata()?.len(),
                    src: FileSource::File(file),
                });
                Ok(())
            };
            // An absent file denotes the default retention and zero pins.
            // Encode that state explicitly so losing a metadata entry is
            // distinguishable from backing up a dataset without any pins.
            match fs::symlink_metadata(root.join("history.json")) {
                Ok(_) => open("history.json".into(), FileKind::Meta)?,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e.into()),
            }

            for g in retained.iter().filter(|g| &g.name != current) {
                let dir = root.join(&g.name);
                if !crate::layout::valid_generation(&g.name)
                    || !fs::symlink_metadata(&dir)?.is_dir()
                {
                    return Err(sparkles_core::Error::Corrupt(
                        "invalid retained directory".into(),
                    ));
                }
                let mut cold = std::collections::HashSet::new();
                if let Some(names) = BackupCapture::partitioned_members(
                    &dir,
                    None,
                    || control.check(),
                    |name, pin| {
                        cold.insert(name.to_owned());
                        pending.push((format!("{}/{name}", g.name), pin));
                        Ok(())
                    },
                )? {
                    for name in names {
                        if !cold.contains(&name) {
                            open(format!("{}/{name}", g.name), FileKind::Immutable)?;
                        }
                    }
                    continue;
                }
                for entry in fs::read_dir(dir)? {
                    control.check()?;
                    let entry = entry?;
                    let name = entry.file_name().into_string().map_err(|_| {
                        sparkles_core::Error::Corrupt("invalid generation filename".into())
                    })?;
                    if BackupCapture::include_generation_file(&name) && !entry.file_type()?.is_dir()
                    {
                        open(format!("{}/{name}", g.name), FileKind::Immutable)?;
                    }
                }
            }
            metadata()
        })?;
        // The cut and all local descriptors are fixed. A failed GET now
        // abandons the entire capture without publishing a partial inventory.
        for (path, pin) in pending {
            control.check()?;
            let file = pin.open()?;
            files.push(CapturedFile {
                path,
                kind: FileKind::Immutable,
                len: file.metadata()?.len(),
                src: FileSource::File(file),
            });
        }
        Ok((
            capture,
            Self {
                files,
                generations: retained,
            },
        ))
    }

    pub fn into_source(self, capture: BackupCapture) -> Source {
        let mut source = Source::from(capture);
        let mut files = self.files;
        if !files.iter().any(|f| f.path == "history.json") {
            let bytes = serde_json::to_vec_pretty(
                &serde_json::json!({"format":1,"datasetId":source.dataset_id}),
            )
            .expect("history metadata serializes");
            files.push(CapturedFile {
                path: "history.json".into(),
                kind: FileKind::Meta,
                len: bytes.len() as u64,
                src: FileSource::Bytes(bytes.into()),
            });
        }
        files.sort_by(|a, b| a.path.cmp(&b.path));
        source.files.extend(files);
        source.retained = self.generations;
        source
    }
}

pub(crate) fn validate(m: &Manifest) -> Result<()> {
    let required = m.requires.iter().any(|s| s == FEATURE);
    if !required && m.retained.is_empty() {
        return Ok(());
    }
    let bad =
        || BackupError::invalid_backup("retained", "inconsistent retained generation inventory");
    if !required
        || !m.files.iter().any(|f| f.path == "history.json")
        || m.dataset.kind != "persistent"
        || m.dataset.branch.is_some()
        || m.retained
            .last()
            .is_none_or(|g| g.name != m.generation || g.end_seq != m.commit.seq)
    {
        return Err(bad());
    }
    let mut previous = 0;
    for g in &m.retained {
        let n: u32 = g
            .name
            .strip_prefix("gen-")
            .and_then(|s| s.parse().ok())
            .ok_or_else(bad)?;
        if n <= previous
            || g.name != format!("gen-{n:04}")
            || g.base_seq > g.end_seq
            || g.end_seq > m.commit.seq
        {
            return Err(bad());
        }
        for name in ["commit.json", "meta.json"] {
            let path = format!("{}/{name}", g.name);
            if !m.files.iter().any(|f| f.path == path) {
                return Err(bad());
            }
        }
        previous = n;
    }
    Ok(())
}

pub(crate) fn check_restored(store: &Store, expected: &[Generation]) -> Result<()> {
    if !expected.is_empty()
        && (inventory(store) != expected || store.snapshots().iter().any(|p| !p.reconstructable))
    {
        return Err(BackupError::new(
            Code::RestoreMismatch,
            "restored generations or pins do not match the backup",
        ));
    }
    Ok(())
}
