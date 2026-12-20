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

impl MergeRequest {
    pub fn archived(&self, store: &Store) -> bool {
        self.dataset_id != store.dataset_id()
            || store.branch_id_of(&self.source).ok() != Some(self.source_id)
            || store.branch_id_of(&self.target).ok() != Some(self.target_id)
    }

    /// Identify the exact merge slot even after either branch advances. The
    /// message alone cannot prove which source commit the merge incorporated.
    pub fn merged_commit(&self, store: &Store, target: &Store) -> Result<Option<u64>> {
        let seq = self.target_head + 1;
        if target.branch_id() != self.target_id
            || target.snapshot().commit < seq
            || target.annotation(seq).and_then(|a| a.message).as_deref()
                != Some(&format!("merge request {}", self.id))
        {
            return Ok(None);
        }
        let source = crate::branch::CommitRef {
            branch_id: self.source_id,
            seq: self.source_head,
        };
        Ok(store
            .merge_commits_of(self.target_id, seq, source, Some(self.target_head), true)?
            .into_iter()
            .next())
    }

    // Allow an open request a short approval and every approved request its
    // final commit number. A long comment can be refused without blocking closure.
    fn reserve(&self) -> usize {
        match self.status {
            Status::Rejected | Status::Merged => 0,
            Status::Approved => 128,
            Status::Review | Status::Draft => 1024,
        }
    }
}

impl Requests {
    fn victims(&self, store: &Store, request: &MergeRequest, size: usize) -> Result<Vec<Uuid>> {
        let old = self.entries.get(&request.id);
        let mut count = self.entries.len() + usize::from(old.is_none());
        let mut bytes = self.bytes - old.map_or(0, |(_, n)| *n) + size;
        let reserve = request.reserve();
        let full = || Error::invalid("merge request registry is full");
        if size + reserve > crate::formats::MAX_DEFINITION_BYTES as usize {
            return Err(full());
        }
        if count <= MAX_REQUESTS && bytes + count * 1024 <= MAX_BYTES {
            return Ok(Vec::new());
        }
        let mut closed = Vec::new();
        bytes += reserve;
        for (r, n) in self.entries.values() {
            if r.id == request.id {
                continue;
            }
            if r.reserve() == 0 || r.archived(store) {
                closed.push((r.created.as_str(), r.id, *n));
            } else if reserve != 0 {
                // Older registries may lack the new headroom. Always permit
                // closing an entry if its actual encoding still fits.
                bytes += r.reserve();
            }
        }
        closed.sort_unstable();
        let mut victims = Vec::new();
        for (_, id, n) in closed {
            if count <= MAX_REQUESTS && bytes <= MAX_BYTES {
                break;
            }
            count -= 1;
            bytes -= n;
            victims.push(id);
        }
        if count > MAX_REQUESTS || bytes > MAX_BYTES {
            return Err(full());
        }
        Ok(victims)
    }

    fn prune(&mut self, store: &Store, id: Uuid) -> Result<()> {
        let path = store
            .root()
            .map(|root| root.join(kind().path(&id.to_string())));
        if let Some(file) = &path {
            let dir = file.parent().unwrap();
            super::reject_symlink_if_exists(dir.parent().unwrap(), kind().dir)?;
            super::reject_symlink_if_exists(dir, KIND)?;
            std::fs::remove_file(file)?;
            store.quota.invalidate();
        }
        self.bytes -= self.entries.remove(&id).unwrap().1;
        // Make each removal durable before publishing its replacement. A crash
        // can shorten closed history but can never leave an oversized registry.
        if let Some(file) = path {
            let dir = file.parent().unwrap();
            super::sync_dir(dir)?;
            std::fs::remove_dir(dir)?;
            super::sync_dir(dir.parent().unwrap())?;
        }
        Ok(())
    }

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
                || if request.status == Status::Rejected {
                    // A stale proposal can still be closed, but a concurrent
                    // rejection must not overwrite a just-published merge.
                    request.merged_commit(self, &target)?.is_some()
                } else {
                    !target.branch_protected()
                        || source.snapshot().commit != request.source_head
                        || target.snapshot().commit != request.target_head
                        || self.required_suites(&request.target)? != request.suites
                })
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
        let victims = requests.victims(self, &request, bytes.len())?;
        for id in victims {
            options.check()?;
            requests.prune(self, id)?;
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::StoreOptions;

    fn proposal(s: &Store, n: usize) -> MergeRequest {
        MergeRequest {
            format: 1,
            id: Uuid::new_v4(),
            revision: 1,
            dataset_id: s.dataset_id(),
            source: "dev".into(),
            source_id: s.branch_id_of("dev").unwrap(),
            source_head: s.branch("dev").unwrap().snapshot().commit,
            target: "main".into(),
            target_id: s.dataset_id(),
            target_head: s.snapshot().commit,
            title: "Update".into(),
            description: String::new(),
            author: "alice".into(),
            created: format!("{n:06}"),
            status: Status::Review,
            reviews: vec![],
            suites: vec![],
            gate: None,
            commit: None,
        }
    }

    fn approve(s: &Store, mut r: MergeRequest) {
        r.status = Status::Approved;
        r.revision += 1;
        r.reviews.push(Review {
            by: "bob".into(),
            at: "today".into(),
            verdict: "approve".into(),
            body: "ok".into(),
        });
        s.save_merge_request(r, &Default::default()).unwrap();
    }

    #[test]
    fn merge_request_count_prunes_oldest_closed_and_preserves_live_reviews() {
        let s = Store::in_memory(StoreOptions::default());
        s.create_branch("dev", &Default::default()).unwrap();
        s.set_branch_protected("main", true).unwrap();
        let open = proposal(&s, 0);
        s.save_merge_request(open.clone(), &Default::default())
            .unwrap();
        let mut ids = Vec::new();
        for i in 1..=MAX_REQUESTS + 1 {
            let mut r = proposal(&s, i);
            ids.push(r.id);
            r.status = Status::Rejected;
            s.save_merge_request(r, &Default::default()).unwrap();
        }
        s.save_merge_request(proposal(&s, MAX_REQUESTS + 2), &Default::default())
            .unwrap();
        assert_eq!(s.merge_requests().unwrap().len(), MAX_REQUESTS);
        for id in &ids[..3] {
            assert!(s.merge_request(*id).unwrap().is_none());
        }
        assert!(s.merge_request(ids[3]).unwrap().is_some());
        approve(&s, open);
    }

    #[test]
    fn merge_request_byte_pressure_prunes_disk_history_before_reopening() {
        let (dir, s) = super::super::branch_tests::setup();
        s.create_branch("dev", &Default::default()).unwrap();
        s.set_branch_protected("main", true).unwrap();
        let open = proposal(&s, 0);
        s.save_merge_request(open.clone(), &Default::default())
            .unwrap();
        let mut ids = Vec::new();
        for i in 1..=17 {
            let mut r = proposal(&s, i);
            ids.push(r.id);
            r.status = Status::Merged;
            r.commit = Some(42);
            r.description = "x".repeat((1 << 20) - 1024);
            s.save_merge_request(r, &Default::default()).unwrap();
        }
        let id = open.id;
        approve(&s, open);
        drop(s);
        let reopened = Store::open(&dir.path().join("ds"), StoreOptions::default()).unwrap();
        assert!(reopened.merge_request(ids[0]).unwrap().is_none());
        assert!(reopened.merge_request(ids[16]).unwrap().is_some());
        assert_eq!(
            reopened.merge_request(id).unwrap().unwrap().status,
            Status::Approved
        );
    }
}
