//! C31 proposals are dataset definitions. Copies keep the review history, but
//! identities in a copy never authorize publication in its new lineage.
use super::{DefinitionFile, RequiredSuite, Store, definitions};
use crate::{Error, Result};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, path::Path, sync::Arc};
use uuid::Uuid;

pub(crate) const ANNOTATION: &str = "sparkles:merge-request:";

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

    fn marker(&self) -> String {
        format!("{ANNOTATION}{}:{}", self.id, self.revision)
    }

    /// Identify the exact merge slot even after either branch advances. The
    /// message alone cannot prove which source commit the merge incorporated.
    pub fn merged_commit(&self, store: &Store, target: &Store) -> Result<Option<u64>> {
        let seq = self.target_head + 1;
        if self.status != Status::Approved
            || self.dataset_id != store.dataset_id()
            || target.branch_id() != self.target_id
            || target.snapshot().commit < seq
            || target.annotation(seq).and_then(|a| a.message).as_deref() != Some(&self.marker())
        {
            return Ok(None);
        }
        let source = crate::branch::CommitRef {
            branch_id: self.source_id,
            seq: self.source_head,
        };
        let parent = store.owned_set()?.normalize(source);
        Ok(target
            .merge_record(seq)
            .filter(|m| m.source == parent)
            .map(|_| seq))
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
    /// Only a direct merge of the reviewed candidate can produce the reserved
    /// annotation. No public write option carries a trusted commit message.
    pub(super) fn bind_merge_request(
        &self,
        txn: &mut super::WriteTxn<'_>,
        id: Uuid,
        revision: u64,
        report: &crate::branch::MergeReport,
        options: &crate::branch::MergeOptions,
    ) -> Result<()> {
        use crate::guard::PublishHook;
        let changed = || Error::PreconditionFailed("merge request changed during merge".into());
        let r = self.merge_request(id)?.ok_or_else(changed)?;
        if r.status != Status::Approved
            || r.revision != revision
            || r.dataset_id != self.dataset_id()
            || r.source_id != report.source.branch_id
            || r.source_head != report.source.seq
            || r.target_id != report.target.branch_id
            || r.target_head != report.target.seq
            || options.reviewed_suites.as_ref() != Some(&r.suites)
            || options.squash
            || options.replay
            || options.base.is_some()
            || options.include_inferences
            || options.scope != crate::branch::ConflictScope::Cell
            || !options.exempt.is_empty()
            || options.on_conflict.is_some()
            || !options.resolutions.is_empty()
            || options.write.message.is_some()
        {
            return Err(changed());
        }
        txn.request_marker = Some(r.marker().into());
        let set = self.owned_set()?.clone();
        let hook = PublishHook::branch_metadata(move || {
            if set.name_of(r.source_id).as_ref() != Some(&r.source)
                || set.name_of(r.target_id).as_ref() != Some(&r.target)
                || !set
                    .requests
                    .lock()
                    .entries
                    .get(&id)
                    .is_some_and(|(live, _)| Arc::ptr_eq(live, &r))
            {
                return Err(changed());
            }
            Ok(())
        });
        txn.opts.before_publish = Some(match txn.opts.before_publish.take() {
            Some(prev) => PublishHook::compose(prev, hook),
            None => hook,
        });
        Ok(())
    }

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

    // A crash or disconnect can leave an approved definition behind a
    // committed merge. Open targets outside the registry and writer locks.
    // Each repair uses the normal revision check and durable replacement.
    fn recover_completed_requests(&self, options: &crate::guard::WriteOptions) -> Result<()> {
        for r in self.merge_requests()? {
            options.check()?;
            if r.status != Status::Approved || r.archived(self) {
                continue;
            }
            let target = self.branch_until(&r.target, options)?;
            let Some(seq) = r.merged_commit(self, &target)? else {
                continue;
            };
            let mut done = (*r).clone();
            done.status = Status::Merged;
            done.commit = Some(seq);
            done.revision += 1;
            if let Err(e) = self.save_merge_request(done, options) {
                if matches!(e, Error::PreconditionFailed(_))
                    && self
                        .merge_request(r.id)?
                        .is_none_or(|now| now.revision != r.revision)
                {
                    continue;
                }
                return Err(e);
            }
        }
        Ok(())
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
        if !terminal {
            let pressure = {
                let requests = set.requests.lock();
                let count = requests.entries.len();
                count >= MAX_REQUESTS
                    || requests.bytes + bytes.len() + (count + 1) * 1024 > MAX_BYTES
            };
            if pressure {
                self.recover_completed_requests(options)?;
            }
        }
        let branches = if terminal {
            None
        } else {
            Some((
                self.branch_until(&request.source, options)?,
                self.branch_until(&request.target, options)?,
            ))
        };
        let _writer = self.lock_writer_writable(options)?;
        // Publication releases the metadata gate before installing the
        // snapshot. Main is already drained. Never wait for a second writer
        // or its group while holding main, since callbacks may need main.
        let _target_writer = if let Some((_, target)) = &branches
            && target.is_branch()
        {
            let writer = target.try_lock_writer_mutex().ok_or(Error::WriterBusy)?;
            if writer.poisoned {
                return Err(Error::Poisoned);
            }
            if target.group.as_ref().is_some_and(|g| !g.try_idle()) {
                return Err(Error::WriterBusy);
            }
            Some(writer)
        } else {
            None
        };
        let _gate = set.metadata_publish_gate.write();
        let mut requests = set.requests.lock();
        let old = requests.entries.get(&request.id);
        if let Some((source, target)) = &branches
            && (source.branch_id() != request.source_id
                || target.branch_id() != request.target_id
                || self.branch_id_of(&request.source)? != request.source_id
                || self.branch_id_of(&request.target)? != request.target_id
                || if request.status == Status::Rejected {
                    // A stale proposal can still be closed, but a concurrent
                    // rejection must not overwrite a just-published merge.
                    match old {
                        Some((live, _)) => live.merged_commit(self, target)?.is_some(),
                        None => false,
                    }
                } else {
                    !target.branch_protected()
                        || source.snapshot().commit != request.source_head
                        || target.snapshot().commit != request.target_head
                        || self.required_suites(&request.target)? != request.suites
                })
        {
            return Err(Error::PreconditionFailed("merge proposal changed".into()));
        }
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
            // Rename is the visibility boundary. Even if the directory sync
            // fails, an earlier approval must no longer authorize a merge.
            crate::fsutil::replace_via(&file, &file.with_extension("tmp"), &bytes)?;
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

    fn approved_release(s: &Store, bytes: usize) -> MergeRequest {
        use super::super::branch_tests::apply;
        apply(s, "+<urn:base> <urn:p> <urn:o> .");
        for name in ["dev", "release"] {
            s.create_branch(name, &Default::default()).unwrap();
        }
        s.set_branch_protected("main", true).unwrap();
        s.set_branch_protected("release", true).unwrap();
        apply(
            &s.branch("dev").unwrap(),
            "+<urn:reviewed> <urn:p> <urn:o> .",
        );
        let mut r = proposal(s, 0);
        r.target = "release".into();
        r.target_id = s.branch_id_of("release").unwrap();
        r.target_head = s.branch("release").unwrap().snapshot().commit;
        r.description = "x".repeat(bytes);
        s.save_merge_request(r.clone(), &Default::default())
            .unwrap();
        let id = r.id;
        approve(s, r);
        (*s.merge_request(id).unwrap().unwrap()).clone()
    }

    fn publish(s: &Store, r: &MergeRequest) -> Result<crate::branch::MergeOutcome> {
        s.merge(
            &r.source,
            &r.target,
            &crate::branch::MergeOptions {
                expect_source_id: Some(r.source_id),
                expect_target_id: Some(r.target_id),
                expect_source: Some(r.source_head),
                expect_target: Some(r.target_head),
                reviewed_suites: Some(r.suites.clone()),
                merge_request: Some((r.id, r.revision)),
                ..Default::default()
            },
        )
    }

    fn reject(s: &Store, r: &MergeRequest) -> Result<()> {
        let mut closed = r.clone();
        closed.revision += 1;
        closed.status = Status::Rejected;
        s.save_merge_request(closed, &Default::default())
    }

    fn rejection_during_publication(s: &Store) {
        use std::sync::mpsc::sync_channel;
        use std::time::Duration;
        let r = approved_release(s, 0);
        let target = s.branch("release").unwrap();
        let (entered, paused) = sync_channel(1);
        let (resume, release) = sync_channel(1);
        let release = parking_lot::Mutex::new(release);
        let timeout = Duration::from_secs(15);
        target.set_failpoint(
            "commit-before-snapshot",
            Some(Arc::new(move |_| {
                entered.send(()).unwrap();
                release.lock().recv_timeout(timeout).unwrap();
            })),
        );
        std::thread::scope(|scope| {
            let worker = scope.spawn(|| publish(s, &r));
            paused.recv_timeout(timeout).unwrap();
            assert_eq!(target.snapshot().commit, r.target_head);
            let result = reject(s, &r);
            resume.send(()).unwrap();
            assert!(matches!(result, Err(Error::WriterBusy)), "{result:?}");
            worker.join().unwrap().unwrap();
        });
        target.set_failpoint("commit-before-snapshot", None);
        assert!(matches!(reject(s, &r), Err(Error::PreconditionFailed(_))));
        assert_eq!(
            r.merged_commit(s, &target).unwrap(),
            Some(r.target_head + 1)
        );
        let mut another_revision = r.clone();
        another_revision.revision += 1;
        assert_eq!(another_revision.merged_commit(s, &target).unwrap(), None);
        s.recover_completed_requests(&Default::default()).unwrap();
        assert_eq!(
            s.merge_request(r.id).unwrap().unwrap().status,
            Status::Merged
        );
    }

    #[test]
    fn merge_request_rejection_cannot_cross_memory_publication() {
        rejection_during_publication(&Store::in_memory(Default::default()));
    }

    #[test]
    fn merge_request_rejection_cannot_cross_persistent_publication() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ds");
        rejection_during_publication(&Store::open(&path, Default::default()).unwrap());
        let reopened = Store::open(&path, Default::default()).unwrap();
        assert_eq!(reopened.merge_requests().unwrap()[0].status, Status::Merged);
    }

    #[test]
    fn merge_request_reserved_marker_is_refused_for_ordinary_writers_and_merges() {
        let s = Store::in_memory(Default::default());
        let r = approved_release(&s, 0);
        let message = format!("  {} ", r.marker());
        assert!(crate::annotations::validate_user_message(&message).is_err());
        let mut options = crate::branch::MergeOptions::default();
        options.write.message = Some(message.into());
        assert!(matches!(
            s.merge("dev", "release", &options),
            Err(Error::Invalid(_))
        ));
        let dev = s.branch("dev").unwrap();
        let mut txn = dev.write_with(super::super::CommitKind::Transaction, options.write);
        txn.force = true;
        assert!(matches!(txn.commit(), Err(Error::Invalid(_))));
        assert_eq!(dev.snapshot().commit, r.source_head);
    }

    #[cfg(unix)]
    #[test]
    fn merge_request_sync_failure_after_rename_invalidates_approval() {
        use crate::fsutil::FAIL_DIR_SYNC;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ds");
        let s = Store::open(&path, Default::default()).unwrap();
        let r = approved_release(&s, 0);
        let file = path.join(kind().path(&r.id.to_string()));
        FAIL_DIR_SYNC.with(|flag| *flag.borrow_mut() = Some(file.parent().unwrap().to_owned()));
        let result = reject(&s, &r);
        FAIL_DIR_SYNC.with(|flag| *flag.borrow_mut() = None);
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("injected directory sync failure")
        );
        assert_eq!(
            s.merge_request(r.id).unwrap().unwrap().status,
            Status::Rejected
        );
        assert!(matches!(publish(&s, &r), Err(Error::PreconditionFailed(_))));
        assert_eq!(
            s.branch("release").unwrap().snapshot().commit,
            r.target_head
        );
        drop(s);
        let reopened = Store::open(&path, Default::default()).unwrap();
        assert_eq!(
            reopened.merge_request(r.id).unwrap().unwrap().status,
            Status::Rejected
        );
    }

    #[test]
    fn merge_request_lost_completion_is_prunable_at_count_limit() {
        let s = Store::in_memory(Default::default());
        let r = approved_release(&s, 0);
        for i in 1..MAX_REQUESTS {
            s.save_merge_request(proposal(&s, i), &Default::default())
                .unwrap();
        }
        assert!(
            s.save_merge_request(proposal(&s, MAX_REQUESTS), &Default::default())
                .is_err()
        );
        publish(&s, &r).unwrap();
        s.save_merge_request(proposal(&s, MAX_REQUESTS), &Default::default())
            .unwrap();
        assert!(s.merge_request(r.id).unwrap().is_none());
        assert_eq!(s.merge_requests().unwrap().len(), MAX_REQUESTS);
    }

    #[test]
    fn merge_request_lost_completion_is_prunable_at_byte_limit_after_restart() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ds");
        let s = Store::open(&path, Default::default()).unwrap();
        let r = approved_release(&s, 700_000);
        for i in 1..16 {
            let mut other = proposal(&s, i);
            other.description = "x".repeat((1 << 20) - 2048);
            s.save_merge_request(other, &Default::default()).unwrap();
        }
        let mut next = proposal(&s, 16);
        next.description = "x".repeat(700_000);
        assert!(
            s.save_merge_request(next.clone(), &Default::default())
                .is_err()
        );
        publish(&s, &r).unwrap();
        drop(s);
        let reopened = Store::open(&path, Default::default()).unwrap();
        reopened
            .save_merge_request(next, &Default::default())
            .unwrap();
        assert!(reopened.merge_request(r.id).unwrap().is_none());
        assert_eq!(reopened.merge_requests().unwrap().len(), 16);
    }
}
