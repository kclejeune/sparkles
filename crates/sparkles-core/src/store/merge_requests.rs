//! C31 proposals are dataset definitions. Copies keep the review history, but
//! identities in a copy never authorize publication in its new lineage.
use super::{DefinitionFile, RequiredSuite, Store, definitions};
use crate::{Error, Result};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, path::Path, sync::Arc};
use uuid::Uuid;

pub(super) const KIND: &str = "merge-request";
const MAX_BYTES: usize = 16 << 20;
const MAX_REQUESTS: usize = 4096;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Status {
    Draft,
    Review,
    Approved,
    Rejected,
    Merged,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Review {
    pub by: String,
    pub at: String,
    pub verdict: String,
    pub body: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MergeRequest {
    pub format: u32,
    pub id: Uuid,
    pub revision: u64,
    pub dataset_id: Uuid,
    pub source: String,
    pub source_id: Uuid,
    pub source_head: u64,
    pub target: String,
    pub target_id: Uuid,
    pub target_head: u64,
    pub title: String,
    pub description: String,
    pub author: String,
    pub created: String,
    pub status: Status,
    pub reviews: Vec<Review>,
    pub suites: Vec<RequiredSuite>,
    pub gate: Option<serde_json::Value>,
    pub commit: Option<u64>,
}

#[derive(Default)]
pub(super) struct Requests {
    entries: BTreeMap<Uuid, (Arc<MergeRequest>, usize)>,
    bytes: usize,
}

fn kind() -> &'static crate::formats::DefinitionKind {
    crate::formats::definition_kind(KIND).unwrap()
}

pub(super) fn decode(path: &str, bytes: &[u8]) -> Result<MergeRequest> {
    if bytes.len() as u64 > crate::formats::MAX_DEFINITION_BYTES {
        return Err(Error::invalid("merge request exceeds 1 MiB"));
    }
    let value =
        serde_json::from_slice(bytes).map_err(|e| Error::Corrupt(format!("{path}: {e}")))?;
    crate::formats::check_settings(kind().file, &value)?;
    let r: MergeRequest =
        serde_json::from_value(value).map_err(|e| Error::Corrupt(format!("{path}: {e}")))?;
    if r.format != 1
        || r.revision == 0
        || r.revision == u64::MAX
        || r.target_head == u64::MAX
        || kind().path(&r.id.to_string()) != path
        || r.source_id == r.target_id
        || r.commit.is_some() != (r.status == Status::Merged)
    {
        return Err(Error::Corrupt(format!("invalid merge request at {path}")));
    }
    Ok(r)
}

impl Requests {
    pub(super) fn load(root: &Path) -> Result<Self> {
        let mut requests = Self::default();
        for d in files(root)? {
            requests.insert(decode(&d.path, &d.bytes)?, d.bytes.len());
        }
        Ok(requests)
    }

    fn insert(&mut self, request: MergeRequest, bytes: usize) {
        self.bytes += bytes;
        if let Some((_, old)) = self.entries.insert(request.id, (Arc::new(request), bytes)) {
            self.bytes -= old;
        }
    }
}

pub(super) fn files(root: &Path) -> Result<Vec<DefinitionFile>> {
    let parent = root.join(kind().dir);
    if super::reject_symlink_if_exists(&parent, kind().dir)?.is_none() {
        return Ok(Vec::new());
    }
    let mut files = Vec::new();
    let mut total = 0;
    for entry in std::fs::read_dir(parent)? {
        let entry = entry?;
        if !entry.file_type()?.is_dir() {
            return Err(Error::Corrupt("invalid merge request directory".into()));
        }
        let path = kind().path(&entry.file_name().to_string_lossy());
        let Some(bytes) =
            definitions::read(&root.join(&path), crate::formats::MAX_DEFINITION_BYTES)?
        else {
            continue;
        };
        decode(&path, &bytes)?;
        total += bytes.len();
        if total > MAX_BYTES || files.len() >= MAX_REQUESTS {
            return Err(Error::invalid("merge request registry exceeds its limit"));
        }
        files.push(DefinitionFile {
            kind: KIND,
            path,
            format: 1,
            bytes: bytes.into(),
        });
    }
    files.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(files)
}

impl Store {
    /// A snapshot of proposals. Callers authorize both branch identities before disclosure.
    pub fn merge_requests(&self) -> Result<Vec<Arc<MergeRequest>>> {
        Ok(self
            .owned_set()?
            .requests
            .lock()
            .entries
            .values()
            .map(|(r, _)| r.clone())
            .collect())
    }

    pub fn merge_request(&self, id: Uuid) -> Result<Option<Arc<MergeRequest>>> {
        Ok(self
            .owned_set()?
            .requests
            .lock()
            .entries
            .get(&id)
            .map(|(r, _)| r.clone()))
    }

    /// Compare and replace under the same metadata fence held by the merge's
    /// publication hook. Capture takes the main writer before reading definitions.
    pub fn save_merge_request(
        &self,
        request: MergeRequest,
        options: &crate::guard::WriteOptions,
    ) -> Result<()> {
        let set = self.owned_set()?;
        let path = kind().path(&request.id.to_string());
        let bytes = serde_json::to_vec(&request).map_err(|e| Error::invalid(e.to_string()))?;
        decode(&path, &bytes)?;
        let terminal = request.status == Status::Merged;
        let branches = if terminal {
            None
        } else {
            Some((
                self.branch_until(&request.source, options)?,
                self.branch_until(&request.target, options)?,
            ))
        };
        let _writer = self.lock_writer_writable(options)?;
        let _gate = set.metadata_publish_gate.write();
        if let Some((source, target)) = branches
            && (source.branch_id() != request.source_id
                || target.branch_id() != request.target_id
                || self.branch_id_of(&request.source)? != request.source_id
                || self.branch_id_of(&request.target)? != request.target_id
                || !target.branch_protected()
                || source.snapshot().commit != request.source_head
                || target.snapshot().commit != request.target_head
                || self.required_suites(&request.target)? != request.suites)
        {
            return Err(Error::PreconditionFailed("merge proposal changed".into()));
        }
        let mut requests = set.requests.lock();
        let old = requests.entries.get(&request.id);
        if request.dataset_id != self.dataset_id()
            || old.map_or(0, |(r, _)| r.revision).checked_add(1) != Some(request.revision)
        {
            return Err(Error::PreconditionFailed("merge request changed".into()));
        }
        // Leave room for the final commit number and state change.
        let total = requests.bytes - old.map_or(0, |(_, n)| *n) + bytes.len();
        if (old.is_none() && requests.entries.len() >= MAX_REQUESTS)
            || (!terminal
                && (bytes.len() + 128 > crate::formats::MAX_DEFINITION_BYTES as usize
                    || total + 128 * (requests.entries.len() + 1) > MAX_BYTES))
            || total > MAX_BYTES
        {
            return Err(Error::invalid("merge request registry is full"));
        }
        options.check()?;
        if let Some(root) = self.root() {
            let file = definitions::stage_file(root, &path)?;
            super::write_atomic(&file, &bytes)?;
            requests.insert(request, bytes.len());
            self.quota.invalidate();
            super::sync_dir(file.parent().unwrap())?;
            super::sync_dir(&root.join(kind().dir))?;
            super::sync_dir(root)?;
        } else {
            requests.insert(request, bytes.len());
        }
        Ok(())
    }

    pub(super) fn copy_memory_requests(&self, files: &[DefinitionFile]) -> Result<()> {
        for d in files.iter().filter(|d| d.kind == KIND) {
            self.owned_set()?
                .requests
                .lock()
                .insert(decode(&d.path, &d.bytes)?, d.bytes.len());
        }
        Ok(())
    }
}
