//! Files tied to a source load by a digest in its commit annotation.

use super::Store;
use std::fs;
use std::io;
use std::path::Path;

use crate::{Error, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::sync::Arc;

pub const CURRENT: &str = "source-current.json";
pub const MAX_BYTES: usize = 4 << 20;
const MAX_INDEX: u64 = 16 << 20;

/// Only the digest bindings needed at the oldest readable cut outlive the
/// annotation log. The original manifest bytes remain immutable.
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Current {
    format: u32,
    pub through: u64,
    pub broken: Option<u64>,
    pub bindings: BTreeMap<u64, String>,
}

impl Default for Current {
    fn default() -> Self {
        Self {
            format: crate::formats::CURRENT_SOURCES.writes,
            through: 0,
            broken: None,
            bindings: BTreeMap::new(),
        }
    }
}

fn invalid() -> Error {
    Error::Corrupt("invalid source provenance checkpoint or load manifest".into())
}

fn hash(bytes: &[u8]) -> String {
    crate::annotations::hex(&Sha256::digest(bytes))
}

impl Current {
    pub fn open(root: &Path, head: u64) -> Result<Self> {
        let file = match fs::File::open(root.join(CURRENT)) {
            Ok(f) => f,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(e) => return Err(e.into()),
        };
        let mut bytes = Vec::new();
        file.take(MAX_INDEX + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > MAX_INDEX {
            return Err(invalid());
        }
        #[derive(Deserialize)]
        struct Header {
            format: u32,
        }
        let Header { format } = serde_json::from_slice(&bytes).map_err(|_| invalid())?;
        crate::formats::CURRENT_SOURCES.check(CURRENT, format, None)?;
        let current: Self = serde_json::from_slice(&bytes).map_err(|_| invalid())?;
        if current.through > head
            || current.broken.is_some_and(|s| s > current.through)
            || current.bindings.iter().any(|(seq, digest)| {
                *seq > current.through
                    || digest.len() != 64
                    || !digest.bytes().all(|b| b.is_ascii_hexdigit())
            })
        {
            return Err(invalid());
        }
        Ok(current)
    }

    pub fn encode(&self) -> Result<Vec<u8>> {
        let bytes = serde_json::to_vec(self).map_err(|_| invalid())?;
        if bytes.len() as u64 > MAX_INDEX {
            return Err(invalid());
        }
        Ok(bytes)
    }
}

pub(crate) fn document(bytes: &[u8], digest: &str) -> Result<serde_json::Value> {
    if bytes.len() > MAX_BYTES || hash(bytes) != digest {
        return Err(invalid());
    }
    let doc: serde_json::Value = serde_json::from_slice(bytes).map_err(|_| invalid())?;
    if doc["format"] != 1
        || doc["kind"] != "load-manifest"
        || doc["plan"]["files"].as_array().is_none_or(Vec::is_empty)
    {
        return Err(invalid());
    }
    Ok(doc)
}

pub(super) type SnapshotSources = (Current, Arc<[u8]>);

impl Store {
    /// The digest may come from a retained commit or the last verified
    /// replacement of a graph before the retention boundary.
    #[doc(hidden)]
    pub fn source_manifest_digest(&self, seq: u64) -> Option<String> {
        self.annotations.lock().source_digest(seq)
    }

    #[doc(hidden)]
    pub fn memory_source_manifest(&self, seq: u64) -> Option<Arc<[u8]>> {
        self.annotations.lock().memory_sources.get(&seq).cloned()
    }

    #[doc(hidden)]
    pub fn stage_memory_source(&self, seq: u64, bytes: Option<Arc<[u8]>>) {
        let mut a = self.annotations.lock();
        if let Some(bytes) = bytes {
            a.memory_sources.insert(seq, bytes);
        } else {
            a.memory_sources.remove(&seq);
        }
    }

    pub(super) fn source_bytes(&self, seq: u64) -> Result<Arc<[u8]>> {
        if let Some(root) = self.root() {
            let mut bytes = Vec::new();
            fs::File::open(root.join(DIRECTORY).join(format!("{seq}.json")))?
                .take(MAX_BYTES as u64 + 1)
                .read_to_end(&mut bytes)?;
            Ok(bytes.into())
        } else {
            self.memory_source_manifest(seq).ok_or_else(invalid)
        }
    }

    /// A checkpoint spans the pruned gap. Preserve actual provenance breaks
    /// within it, without treating ordinary retention as a merge or replay.
    #[doc(hidden)]
    pub fn source_provenance_break(&self, through: u64) -> Option<u64> {
        let latest = self.latest_provenance_break(0, through);
        let Some(boundary) = latest else {
            return self
                .annotations
                .lock()
                .current
                .broken
                .filter(|&b| b <= through);
        };
        let first = self.catalog.lock().first()?.seq;
        if first == 0 || boundary != first - 1 || through < first {
            return latest;
        }
        let a = self.annotations.lock();
        if a.current.through < boundary {
            return latest;
        }
        a.current.broken
    }

    pub(super) fn checkpoint_sources(&self, cutoff: u64) -> Result<Option<Current>> {
        if !self.has_source_manifest(cutoff) {
            return Ok(None);
        }
        let mut current = Current {
            through: cutoff,
            broken: self.source_provenance_break(cutoff),
            ..Default::default()
        };
        self.walk_sources(cutoff, |seq, digest, _, _| {
            current.bindings.insert(seq, digest);
            Ok(())
        })?;
        Ok(Some(current))
    }

    /// Visit each contributing manifest once, newest first, retaining only
    /// graphs not replaced by a later load at this cut.
    fn walk_sources(
        &self,
        cut: u64,
        mut visit: impl FnMut(u64, String, serde_json::Value, BTreeSet<String>) -> Result<()>,
    ) -> Result<()> {
        let mut covered = BTreeSet::new();
        let mut through = cut;
        loop {
            let commits = self.source_manifest_commits(through, 128);
            if commits.is_empty() {
                return Ok(());
            }
            for seq in commits {
                let digest = self.source_manifest_digest(seq).ok_or_else(invalid)?;
                let doc = document(&self.source_bytes(seq)?, &digest)?;
                let mut graphs = BTreeSet::new();
                for file in doc["plan"]["files"].as_array().ok_or_else(invalid)? {
                    let graph = file["graph"].as_str().ok_or_else(invalid)?;
                    if covered.insert(graph.to_owned()) {
                        graphs.insert(graph.to_owned());
                    }
                }
                if !graphs.is_empty() {
                    visit(seq, digest, doc, graphs)?;
                }
                let Some(next) = seq.checked_sub(1) else {
                    return Ok(());
                };
                through = next;
            }
        }
    }

    /// A snapshot clone starts at zero. Bind one recipe containing just the
    /// copied graphs' winning inputs. Never carry an excluded graph's files.
    pub(super) fn clone_sources(
        &self,
        cut: u64,
        opts: &super::CloneOptions,
    ) -> Result<Option<SnapshotSources>> {
        if !self.has_source_manifest(cut) {
            return Ok(None);
        }
        let mut inputs = Vec::new();
        let mut files = Vec::new();
        let boundary = self.source_provenance_break(cut);
        let mut broken = None;
        self.walk_sources(cut, |seq, _, doc, mut graphs| {
            graphs.retain(|g| {
                opts.graphs.as_ref().is_none_or(|v| v.allows_named_iri(g))
                    && !opts
                        .exclude_graphs
                        .iter()
                        .any(|excluded| excluded.as_str() == g)
            });
            if graphs.is_empty() {
                return Ok(());
            }
            if boundary.is_some_and(|b| seq <= b) {
                broken = Some(0);
            }
            for (source, target) in [
                (&doc["recipe"]["inputs"], &mut inputs),
                (&doc["plan"]["files"], &mut files),
            ] {
                for item in source.as_array().ok_or_else(invalid)? {
                    if graphs.contains(item["graph"].as_str().ok_or_else(invalid)?) {
                        target.push(item.clone());
                    }
                }
            }
            if inputs.len() > 256 || files.len() > 256 {
                return Err(Error::invalid("clone source recipe exceeds catalog limits"));
            }
            Ok(())
        })?;
        if files.is_empty() {
            return Ok(None);
        }
        files.sort_by(|a, b| a["graph"].as_str().cmp(&b["graph"].as_str()));
        let bytes = serde_json::to_vec(&serde_json::json!({
            "format":1, "kind":"load-manifest", "id":uuid::Uuid::new_v4(),
            "datasetId":self.dataset_id(), "by":"snapshot-clone", "reloadedFrom":null,
            "recipe":{"format":1, "kind":"recipe", "inputs":inputs},
            "plan":{"format":1, "kind":"load-plan", "files":files,
                    "prefixes":{}, "recommendedIndexes":{}}
        }))
        .map_err(|_| invalid())?;
        if bytes.len() > MAX_BYTES {
            return Err(Error::invalid("clone source manifest exceeds 4 MiB"));
        }
        let current = Current {
            bindings: BTreeMap::from([(0, hash(&bytes))]),
            broken,
            ..Default::default()
        };
        Ok(Some((current, bytes.into())))
    }
}

pub const DIRECTORY: &str = "source-manifests";
pub const ANNOTATION: &str = "source manifest sha256:";

pub fn file_seq(name: &str) -> Option<u64> {
    let stem = name.strip_suffix(".json")?;
    let seq: u64 = stem.parse().ok()?;
    (seq.to_string() == stem).then_some(seq)
}

fn temporary(name: &str) -> bool {
    name.strip_suffix(".tmp").is_some_and(|stem| {
        stem.parse::<u64>()
            .is_ok_and(|seq| seq != 0 && seq.to_string() == stem)
    })
}

pub(crate) fn has_reference(a: &crate::annotations::Annotation) -> bool {
    a.message
        .as_deref()
        .is_some_and(|m| m.starts_with(ANNOTATION))
}

/// The writer and annotations have recovered. Replay can tolerate missing annotations,
/// so keep sidecars for retained commits until there is evidence they are unreferenced.
pub(super) fn sweep(store: &Store, root: &Path, head: u64) -> io::Result<()> {
    let dir = root.join(DIRECTORY);
    let entries = match fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    let first = store.catalog.lock().first().map_or(0, |commit| commit.seq);
    let mut removed = false;
    for entry in entries {
        let entry = entry?;
        if !entry.file_type()?.is_file() {
            continue;
        }
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let unreferenced = file_seq(&name).is_some_and(|seq| {
            seq > head
                || (store.source_manifest_digest(seq).is_none()
                    && (seq < first || store.annotation(seq).is_some()))
        });
        if unreferenced || temporary(&name) {
            fs::remove_file(entry.path())?;
            removed = true;
        }
    }
    if removed {
        crate::fsutil::sync_dir(&dir)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::guard::WriteOptions;
    use crate::io::Source;
    use crate::store::{ReplaceTarget, StoreOptions};

    #[test]
    fn a_future_source_checkpoint_refuses_open_before_cleanup() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        drop(Store::open(root, StoreOptions::default()).unwrap());
        let future = br#"{"format":2,"future":true}"#;
        fs::write(root.join(CURRENT), future).unwrap();
        let orphan = root.join(DIRECTORY).join("99.json");
        fs::create_dir_all(root.join(DIRECTORY)).unwrap();
        fs::write(&orphan, b"untouched").unwrap();
        let error = Store::open(root, StoreOptions::default()).err().unwrap();
        assert!(matches!(error, Error::Unsupported(_)), "{error}");
        assert_eq!(fs::read(root.join(CURRENT)).unwrap(), future);
        assert_eq!(fs::read(orphan).unwrap(), b"untouched");
    }

    #[test]
    fn recovery_keeps_a_retained_manifest_when_its_annotation_is_missing() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let store = Store::open(root, StoreOptions::default()).unwrap();
        let input = Source::from_bytes(
            b"<urn:s> <urn:p> <urn:o> .".to_vec(),
            oxrdfio::RdfFormat::NTriples,
            None,
        );
        let opts = WriteOptions {
            message: Some(format!("{ANNOTATION}{}", "0".repeat(64)).into()),
            ..Default::default()
        };
        store
            .replace_with(
                ReplaceTarget::Default,
                &[input],
                crate::commit::CommitKind::Load,
                &opts,
            )
            .unwrap();
        let seq = store.head_commit().seq;
        store
            .load(&[Source::from_bytes(
                b"<urn:s2> <urn:p> <urn:o> .".to_vec(),
                oxrdfio::RdfFormat::NTriples,
                None,
            )])
            .unwrap();
        assert!(store.annotation(seq).is_some());
        drop(store);
        fs::remove_file(root.join(crate::annotations::FILE)).unwrap();

        let manifests = root.join(DIRECTORY);
        fs::create_dir(&manifests).unwrap();
        let retained = manifests.join(format!("{seq}.json"));
        let unpublished = manifests.join(format!("{}.json", seq + 2));
        fs::write(&retained, b"retained").unwrap();
        fs::write(&unpublished, b"unpublished").unwrap();
        let reopened = Store::open(root, StoreOptions::default()).unwrap();
        assert_eq!(reopened.head_commit().seq, seq + 1);
        assert!(reopened.annotation(seq).is_none());
        assert_eq!(fs::read(retained).unwrap(), b"retained");
        assert!(!unpublished.exists());
    }
}
