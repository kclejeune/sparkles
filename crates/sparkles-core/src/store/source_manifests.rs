//! Files tied to a source load by a digest in its commit annotation.

use super::Store;
use std::fs;
use std::io;
use std::path::Path;

use crate::annotations::Annotations;
use crate::commit::Catalog;
use crate::{Error, Result};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::sync::{Arc, Weak};

pub(crate) const READER: u32 = 14;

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
    /// A clone without a verifiable source document cannot attribute
    /// restrictions to individual graphs. Keep that uncertainty durable.
    #[serde(default)]
    pub unknown: bool,
    pub bindings: BTreeMap<u64, String>,
}

impl Default for Current {
    fn default() -> Self {
        Self {
            format: crate::formats::CURRENT_SOURCES.writes,
            through: 0,
            broken: None,
            unknown: false,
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

type BackupSources = (Current, BTreeMap<u64, Arc<[u8]>>);

pub(super) type SnapshotSources = (Current, Option<Arc<[u8]>>);

fn unknown_clone() -> SnapshotSources {
    (
        Current {
            unknown: true,
            ..Current::default()
        },
        None,
    )
}

#[derive(Default, Clone)]
pub(super) struct MainSources {
    annotations: Weak<Mutex<Annotations>>,
    catalog: Weak<Mutex<Catalog>>,
    root: Option<std::path::PathBuf>,
    dataset: uuid::Uuid,
}

impl MainSources {
    pub(super) fn new(store: &Store) -> Self {
        Self {
            annotations: Arc::downgrade(&store.annotations),
            catalog: Arc::downgrade(&store.catalog),
            root: store.root().map(Path::to_owned),
            dataset: store.dataset_id(),
        }
    }

    pub(super) fn clone_at(
        &self,
        cut: u64,
        merged: Option<u64>,
        unresolved: bool,
        includes: &dyn Fn(&str) -> Result<bool>,
    ) -> Result<Option<SnapshotSources>> {
        let catalog = self.catalog.upgrade().ok_or(Error::Poisoned)?;
        let annotations = self.annotations.upgrade().ok_or(Error::Poisoned)?;
        let catalog = catalog.lock();
        let a = annotations.lock();
        let first = catalog.first().map_or(0, |c| c.seq);
        let latest = catalog.latest_provenance_break(0, cut).max(merged);
        drop(catalog);
        if cut < first && a.saw_source_manifest() {
            return Ok(Some(unknown_clone()));
        }
        let boundary = if unresolved {
            Some(cut)
        } else {
            resolved_break(latest, first, cut, &a.current)
        };
        SourceView {
            root: self.root.as_deref(),
            annotations: &a,
        }
        .clone_at(cut, boundary, self.dataset, includes)
    }
}

fn resolved_break(latest: Option<u64>, first: u64, through: u64, current: &Current) -> Option<u64> {
    let previous = current.broken.filter(|&b| b <= through);
    match latest {
        Some(boundary)
            if first > 0
                && boundary == first - 1
                && through >= first
                && current.through >= boundary
                && current.broken.is_none_or(|b| b <= through) =>
        {
            previous
        }
        _ => latest.max(previous),
    }
}

struct SourceView<'a> {
    root: Option<&'a Path>,
    annotations: &'a Annotations,
}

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

    #[doc(hidden)]
    pub fn source_provenance_unknown(&self) -> bool {
        self.annotations.lock().current.unknown
    }

    #[doc(hidden)]
    pub fn source_provenance_unknown_at(&self, through: u64) -> bool {
        self.annotations.lock().source_unknown_at(through)
    }

    /// The reader fence must reach stable storage before a checkpoint
    /// allows a writer to remove any original annotations.
    pub(super) fn publish_source_checkpoint(&self, current: Current) -> Result<()> {
        let root = self.root().expect("persistent checkpoint");
        let bytes = current.encode()?;
        crate::commit::require_reader(root, READER)?;
        super::write_atomic(&root.join(CURRENT), &bytes)?;
        self.annotations.lock().install_sources(current);
        Ok(())
    }

    #[doc(hidden)]
    pub fn source_provenance_break(&self, through: u64) -> Option<u64> {
        let latest = self.latest_provenance_break(0, through);
        let first = self.catalog.lock().first()?.seq;
        resolved_break(latest, first, through, &self.annotations.lock().current)
    }

    pub(super) fn checkpoint_sources(&self, cutoff: u64) -> Result<Option<Current>> {
        if !self.has_source_manifest(cutoff) {
            return Ok(None);
        }
        let mut current = Current {
            through: cutoff,
            broken: self.source_provenance_break(cutoff),
            unknown: self.source_provenance_unknown(),
            ..Default::default()
        };
        let a = self.annotations.lock();
        SourceView {
            root: self.root(),
            annotations: &a,
        }
        .walk_sources(cutoff, |seq, digest, _, _| {
            current.bindings.insert(seq, digest);
            Ok(())
        })?;
        Ok(Some(current))
    }

    // A standalone branch restore has no upstream. Pin its inherited
    // sources at sequence zero, as for a clone, but retain the backup head.
    // Native captures may expose historical graphs. Materialized captures
    // carry only winning source records represented in the snapshot.
    pub(super) fn backup_sources(
        &self,
        snap: &super::Snapshot,
        materialized: bool,
        control: &crate::guard::WriteOptions,
    ) -> Result<Option<BackupSources>> {
        let includes = |graph: &str| {
            control.check()?;
            if !materialized {
                return Ok(true);
            }
            let Some(id) = snap.lookup_iri(graph) else {
                return Ok(false);
            };
            Ok(snap.count(super::Perm::Gspo, &[id.0])? > 0)
        };
        if self.is_branch() {
            let Some((mut current, bytes)) = self.snapshot_sources(snap.commit, &includes)? else {
                return Ok(None);
            };
            current.through = snap.commit;
            return Ok(Some((current, bytes.into_iter().map(|b| (0, b)).collect())));
        }
        // A persistent main already has its own annotations and sidecars.
        if self.root().is_some() || !self.has_source_manifest(snap.commit) {
            return Ok(None);
        }
        let mut current = Current {
            through: snap.commit,
            broken: self.source_provenance_break(snap.commit),
            unknown: self.source_provenance_unknown(),
            ..Default::default()
        };
        let a = self.annotations.lock();
        let mut records = BTreeMap::new();
        SourceView {
            root: None,
            annotations: &a,
        }
        .walk_sources(snap.commit, |seq, _, doc, mut graphs| {
            control.check()?;
            let Some(mut doc) = doc else {
                current.unknown = true;
                return Ok(());
            };
            for g in graphs.clone() {
                if !includes(&g)? {
                    graphs.remove(&g);
                }
            }
            if graphs.is_empty() {
                return Ok(());
            }
            let mut filtered = false;
            for (section, key) in [("recipe", "inputs"), ("plan", "files")] {
                let items = doc[section][key].as_array_mut().ok_or_else(invalid)?;
                let len = items.len();
                items.retain(|item| item["graph"].as_str().is_some_and(|g| graphs.contains(g)));
                filtered |= len != items.len();
            }
            let bytes: Arc<[u8]> = if filtered {
                serde_json::to_vec(&doc).map_err(|_| invalid())?.into()
            } else {
                a.memory_sources.get(&seq).ok_or_else(invalid)?.clone()
            };
            current.bindings.insert(seq, hash(&bytes));
            records.insert(seq, bytes);
            Ok(())
        })?;
        Ok(Some((current, records)))
    }

    pub(super) fn clone_sources(
        &self,
        cut: u64,
        opts: &super::CloneOptions,
    ) -> Result<Option<SnapshotSources>> {
        self.snapshot_sources(cut, &|g| {
            Ok(opts.graphs.as_ref().is_none_or(|v| v.allows_named_iri(g))
                && !opts
                    .exclude_graphs
                    .iter()
                    .any(|excluded| excluded.as_str() == g))
        })
    }

    fn snapshot_sources(
        &self,
        cut: u64,
        includes: &dyn Fn(&str) -> Result<bool>,
    ) -> Result<Option<SnapshotSources>> {
        if let Some(from) = self.branch_from() {
            let set = self.branching.set().ok_or(Error::Poisoned)?;
            let unresolved = self.latest_provenance_break(from.seq, cut).is_some();
            return set.inherited_sources(from, unresolved, includes);
        }
        if !self.has_source_manifest(cut) {
            return Ok(None);
        }
        let boundary = self.source_provenance_break(cut);
        let a = self.annotations.lock();
        SourceView {
            root: self.root(),
            annotations: &a,
        }
        .clone_at(cut, boundary, self.dataset_id(), includes)
    }
}

impl SourceView<'_> {
    fn source_bytes(&self, seq: u64) -> Result<Option<Arc<[u8]>>> {
        if let Some(root) = self.root {
            let mut bytes = Vec::new();
            let file = match fs::File::open(root.join(DIRECTORY).join(format!("{seq}.json"))) {
                Ok(file) => file,
                // Streaming replication carries the digest but no sidecar.
                // Preserve its binding on prune. Never infer an empty graph set.
                Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
                Err(e) => return Err(e.into()),
            };
            file.take(MAX_BYTES as u64 + 1).read_to_end(&mut bytes)?;
            Ok(Some(bytes.into()))
        } else {
            Ok(self.annotations.memory_sources.get(&seq).cloned())
        }
    }

    /// Visit each contributing manifest once, newest first, retaining only
    /// graphs not replaced by a later load at this cut.
    fn walk_sources(
        &self,
        cut: u64,
        mut visit: impl FnMut(u64, String, Option<serde_json::Value>, BTreeSet<String>) -> Result<()>,
    ) -> Result<()> {
        let mut covered = BTreeSet::new();
        let mut through = cut;
        loop {
            let commits = self.annotations.source_manifest_commits(through, 128);
            if commits.is_empty() {
                return Ok(());
            }
            for seq in commits {
                let digest = self.annotations.source_digest(seq).ok_or_else(invalid)?;
                let Some(bytes) = self.source_bytes(seq)? else {
                    visit(seq, digest, None, BTreeSet::new())?;
                    let Some(next) = seq.checked_sub(1) else {
                        return Ok(());
                    };
                    through = next;
                    continue;
                };
                let doc = document(&bytes, &digest)?;
                let mut graphs = BTreeSet::new();
                for file in doc["plan"]["files"].as_array().ok_or_else(invalid)? {
                    let graph = file["graph"].as_str().ok_or_else(invalid)?;
                    if covered.insert(graph.to_owned()) {
                        graphs.insert(graph.to_owned());
                    }
                }
                if !graphs.is_empty() {
                    visit(seq, digest, Some(doc), graphs)?;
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
    fn clone_at(
        &self,
        cut: u64,
        boundary: Option<u64>,
        dataset: uuid::Uuid,
        includes: &dyn Fn(&str) -> Result<bool>,
    ) -> Result<Option<SnapshotSources>> {
        let mut inputs = Vec::new();
        let mut files = Vec::new();
        let mut unknown = self.annotations.source_unknown_at(cut);
        let mut broken = None;
        self.walk_sources(cut, |seq, _, doc, mut graphs| {
            let Some(doc) = doc else {
                unknown = true;
                return Ok(());
            };
            for g in graphs.clone() {
                if !includes(&g)? {
                    graphs.remove(&g);
                }
            }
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
        if unknown {
            return Ok(Some(unknown_clone()));
        }
        if files.is_empty() {
            return Ok(None);
        }
        files.sort_by(|a, b| a["graph"].as_str().cmp(&b["graph"].as_str()));
        let bytes = serde_json::to_vec(&serde_json::json!({
            "format":1, "kind":"load-manifest", "id":uuid::Uuid::new_v4(),
            "datasetId":dataset, "by":"snapshot-clone", "reloadedFrom":null,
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
        Ok(Some((current, Some(bytes.into()))))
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
    fn newer_break_cannot_clear_an_evicted_break_at_a_historical_cut() {
        let current = Current {
            through: 6,
            broken: Some(6),
            ..Default::default()
        };
        assert_eq!(resolved_break(Some(2), 3, 4, &current), Some(2));
        assert_eq!(resolved_break(Some(2), 3, 6, &current), Some(6));
    }

    fn memory_load(store: &Store, graphs: &[(&str, &str)]) -> u64 {
        let seq = store.head_commit().seq + 1;
        let inputs: Vec<_> = graphs
            .iter()
            .map(|(graph, resource)| {
                serde_json::json!({
                    "graph": graph, "source": {"resource": resource, "version": "1"}
                })
            })
            .collect();
        let bytes: Arc<[u8]> = serde_json::to_vec(&serde_json::json!({
            "format": 1, "kind": "load-manifest",
            "recipe": {"inputs": inputs}, "plan": {"files": inputs}
        }))
        .unwrap()
        .into();
        let message = format!("{ANNOTATION}{}", hash(&bytes));
        store.stage_memory_source(seq, Some(bytes));
        let sources: Vec<_> = graphs
            .iter()
            .map(|(graph, _)| {
                Source::from_bytes(
                    format!("<urn:s> <urn:p> <urn:v{seq}> .").into_bytes(),
                    oxrdfio::RdfFormat::NTriples,
                    Some(crate::store::named(graph)),
                )
            })
            .collect();
        store
            .replace_with(
                ReplaceTarget::Graphs(sources.iter().map(|s| s.graph.clone()).collect()),
                &sources,
                crate::commit::CommitKind::Load,
                &WriteOptions {
                    message: Some(message.into()),
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(store.head_commit().seq, seq);
        seq
    }

    #[test]
    fn a_memory_clone_pins_its_sources_before_the_writer_reopens() {
        let store = Store::in_memory(StoreOptions {
            memory_commit_ring: 2,
            ..Default::default()
        });
        let seq = memory_load(&store, &[("urn:a", "restricted")]);
        store.set_failpoint(
            "clone-captured",
            Some(Arc::new(move |s| {
                for _ in 0..4 {
                    memory_load(s, &[("urn:a", "replacement")]);
                }
                assert!(s.source_manifest_digest(seq).is_none());
            })),
        );
        let (clone, _) = store
            .clone_to_memory(&Default::default(), StoreOptions::default())
            .unwrap();
        let doc = document(
            &clone.memory_source_manifest(0).unwrap(),
            &clone.source_manifest_digest(0).unwrap(),
        )
        .unwrap();
        assert_eq!(doc["plan"]["files"][0]["source"]["resource"], "restricted");
        assert!(clone.snapshot().lookup_iri("urn:v1").is_some());
    }

    #[test]
    fn memory_backup_filters_replaced_graphs_in_a_shared_manifest() {
        let store = Store::in_memory(StoreOptions::default());
        let seq = memory_load(&store, &[("urn:a", "restricted"), ("urn:b", "other")]);
        memory_load(&store, &[("urn:a", "open")]);
        let dir = tempfile::tempdir().unwrap();
        let capture = store
            .memory_backup_capture(
                "filtered",
                &crate::store::MemoryCaptureOptions {
                    tmp_dir: dir.path().into(),
                    ..Default::default()
                },
            )
            .unwrap();
        let bytes = |path: &str| {
            let file = capture.file(path).unwrap();
            let mut bytes = vec![0; file.len as usize];
            file.read_exact_at(0, &mut bytes).unwrap();
            bytes
        };
        let metadata: serde_json::Value = serde_json::from_slice(&bytes("dataset.json")).unwrap();
        assert_eq!(metadata["minimumReader"], crate::builder::binary::READER);
        let current: Current = serde_json::from_slice(&bytes(CURRENT)).unwrap();
        let record = bytes(&format!("{DIRECTORY}/{seq}.json"));
        let doc = document(&record, &current.bindings[&seq]).unwrap();
        assert!(!String::from_utf8(record).unwrap().contains("restricted"));
        for items in [&doc["plan"]["files"], &doc["recipe"]["inputs"]] {
            assert_eq!(items.as_array().unwrap().len(), 1);
            assert_eq!(items[0]["graph"], "urn:b");
        }
    }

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
