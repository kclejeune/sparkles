//! Engine-level replication operations on [`Store`] (spec F10 Phase 2a).
//!
//! Implements durable dataset roles (`Primary`, `Replica`, `Demoted`), write fencing,
//! batched `apply_replicated` / `apply_replicated_envelopes` with strict divergence and
//! `recordHash` verification, online `adopt_generation`, crash-safe `promote` and
//! `adopt_lineage`, follower hold tracking, and startup recovery.

use super::*;
use crate::annotations::{Annotation, change_digest};
use crate::commit::{CommitInfo, ForkedFrom};
use crate::error::{Error, Result};
use crate::history::{ConfigurationBinding, LeaseKind, ReplicaHold};
use crate::replication::{
    EnvelopeVariant, FollowerRecord, LineageCheck, LineageEntry, PendingPromotion, PrimaryRef,
    REPLICATION_RECORD_FORMAT, ReplicatedCommit, ReplicationEnvelope, ReplicationFile, Role,
    SEED_DIR_PREFIX, check_lineage, hex_encode, read_replication_file, write_replication_file,
};
use crate::sparql::cdt;
use oxrdf::{BlankNode, GraphName, NamedOrBlankNode, Quad, Term};
use std::path::Path;

/// Maximum commits applied per WAL fsync in a single replicated batch (spec F10 §2.8, §4.2).
pub const DEFAULT_APPLY_BATCH: usize = 256;

/// Maximum approximate delta bytes applied per WAL fsync in a single replicated batch (64 MiB).
pub const MAX_APPLY_BATCH_BYTES: usize = 64 * 1024 * 1024;

/// In-memory replication state synchronized with `<root>/replication.json`.
#[derive(Default)]
pub(super) struct ReplicationRuntime {
    pub file: ReplicationFile,
    /// Active hold TTL per follower (in milliseconds; 0 disables holds).
    pub hold_ttls: BTreeMap<String, i64>,
}

/// Remove incomplete `.seed-*` staging directories left behind by a crash during download
/// (spec F10 §5.3, §6).
pub(super) fn cleanup_seed_dirs(root: &Path) {
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with(SEED_DIR_PREFIX)
            && entry.file_type().is_ok_and(|t| t.is_dir())
            && let Err(e) = std::fs::remove_dir_all(entry.path())
        {
            tracing::warn!(
                target: "sparkles::replication",
                dir = %entry.path().display(),
                error = %e,
                "failed to remove incomplete replication staging directory"
            );
        }
    }
}

/// Validate `<root>/replication.json` (refusing unknown versions before any disk mutation)
/// and complete any interrupted promotion idempotently before opening the store
/// (spec F10 §6).
pub(super) fn load_and_recover_replication(root: &Path) -> Result<ReplicationFile> {
    let Some(mut rep) = read_replication_file(root)? else {
        return Ok(ReplicationFile::primary());
    };
    if let Some(pending) = rep.promoting {
        let entry = LineageEntry {
            id: pending.old_id,
            end: pending.fork_seq,
            promoted_ms: pending.promoted_ms,
        };
        commit::reidentify_with_origin(
            root,
            pending.new_id,
            ForkedFrom {
                id: pending.old_id,
                seq: pending.fork_seq,
            },
            "promote",
            Some(entry),
        )?;
        rep.set_role(&Role::Primary);
        rep.promoting = None;
        write_replication_file(root, &rep)?;
        sync_dir(root)?;
    }
    Ok(rep)
}

/// Relabel blank nodes inside a replicated term by parsing stored `b<hex>` labels directly
/// into their primary blank-node ids without allocating local counters (spec F10 §4.2).
fn parse_replicated_bnode(b: &BlankNode) -> Result<Id> {
    parse_bnode_label(b.as_str()).ok_or_else(|| {
        Error::Diverged(format!(
            "replicated blank node label '{}' is not in stored b<hex> form",
            b.as_str()
        ))
    })
}

fn verify_replicated_term_bnodes(t: &Term) -> Result<()> {
    match t {
        Term::BlankNode(b) => {
            let _ = parse_replicated_bnode(b)?;
            Ok(())
        }
        Term::Triple(tr) => {
            if let NamedOrBlankNode::BlankNode(b) = &tr.subject {
                let _ = parse_replicated_bnode(b)?;
            }
            verify_replicated_term_bnodes(&tr.object)
        }
        Term::Literal(l) if cdt::may_name_bnodes(l) => {
            let mut bad: Option<String> = None;
            let _ = cdt::relabel_literal(l, &mut |b| {
                if parse_bnode_label(b).is_none() {
                    bad = Some(b.to_string());
                }
                b.to_string()
            });
            if let Some(label) = bad {
                return Err(Error::Diverged(format!(
                    "replicated CDT literal blank node '{label}' is not in stored b<hex> form"
                )));
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

/// Format a quad as a canonical N-Quads line matching [`annotations::change_digest`].
fn quad_to_nquads_line(q: &Quad) -> String {
    let mut s = String::new();
    match &q.subject {
        NamedOrBlankNode::NamedNode(n) => s.push_str(&n.to_string()),
        NamedOrBlankNode::BlankNode(b) => {
            s.push_str("_:");
            s.push_str(b.as_str());
        }
    }
    s.push(' ');
    s.push_str(&q.predicate.to_string());
    s.push(' ');
    write_nquads_term(&mut s, &q.object);
    match &q.graph_name {
        GraphName::DefaultGraph => {}
        GraphName::NamedNode(n) => {
            s.push(' ');
            s.push_str(&n.to_string());
        }
        GraphName::BlankNode(b) => {
            s.push_str(" _:");
            s.push_str(b.as_str());
        }
    }
    s.push_str(" .");
    s
}

fn write_nquads_term(out: &mut String, t: &Term) {
    match t {
        Term::NamedNode(n) => out.push_str(&n.to_string()),
        Term::BlankNode(b) => {
            out.push_str("_:");
            out.push_str(b.as_str());
        }
        Term::Literal(l) => out.push_str(&l.to_string()),
        Term::Triple(tr) => {
            out.push_str("<<( ");
            match &tr.subject {
                NamedOrBlankNode::NamedNode(n) => out.push_str(&n.to_string()),
                NamedOrBlankNode::BlankNode(b) => {
                    out.push_str("_:");
                    out.push_str(b.as_str());
                }
            }
            out.push(' ');
            out.push_str(&tr.predicate.to_string());
            out.push(' ');
            write_nquads_term(out, &tr.object);
            out.push_str(" )>>");
        }
    }
}

fn intern_replicated_quad(gen_: &Generation, q: &Quad) -> Result<[Id; 4]> {
    let s = match &q.subject {
        NamedOrBlankNode::NamedNode(n) => intern_term_into_gen(gen_, &Term::NamedNode(n.clone()))?,
        NamedOrBlankNode::BlankNode(b) => parse_replicated_bnode(b)?,
    };
    let p = intern_term_into_gen(gen_, &Term::NamedNode(q.predicate.clone()))?;
    verify_replicated_term_bnodes(&q.object)?;
    let o = match &q.object {
        Term::BlankNode(b) => parse_replicated_bnode(b)?,
        other => intern_term_into_gen(gen_, other)?,
    };
    let g = match &q.graph_name {
        GraphName::DefaultGraph => Id::DEFAULT_GRAPH,
        GraphName::NamedNode(n) => intern_term_into_gen(gen_, &Term::NamedNode(n.clone()))?,
        GraphName::BlankNode(b) => parse_replicated_bnode(b)?,
    };
    Ok([s, p, o, g])
}

fn lookup_replicated_quad(gen_: &Generation, q: &Quad) -> Result<Option<[Id; 4]>> {
    let s = match &q.subject {
        NamedOrBlankNode::NamedNode(n) => {
            let Some(id) = lookup_term_in_gen(gen_, &Term::NamedNode(n.clone()))? else {
                return Ok(None);
            };
            id
        }
        NamedOrBlankNode::BlankNode(b) => parse_replicated_bnode(b)?,
    };
    let Some(p) = lookup_term_in_gen(gen_, &Term::NamedNode(q.predicate.clone()))? else {
        return Ok(None);
    };
    verify_replicated_term_bnodes(&q.object)?;
    let o = match &q.object {
        Term::BlankNode(b) => parse_replicated_bnode(b)?,
        other => {
            let Some(id) = lookup_term_in_gen(gen_, other)? else {
                return Ok(None);
            };
            id
        }
    };
    let g = match &q.graph_name {
        GraphName::DefaultGraph => Id::DEFAULT_GRAPH,
        GraphName::NamedNode(n) => {
            let Some(id) = lookup_term_in_gen(gen_, &Term::NamedNode(n.clone()))? else {
                return Ok(None);
            };
            id
        }
        GraphName::BlankNode(b) => parse_replicated_bnode(b)?,
    };
    Ok(Some([s, p, o, g]))
}

fn intern_term_into_gen(gen_: &Generation, t: &Term) -> Result<Id> {
    crate::nesting::check_triple_term(t)?;
    if let Some(id) = id::inline_id(t) {
        return Ok(id);
    }
    let mut foreign = None;
    let mut key = Vec::new();
    id::write_term_key_with(t, &mut key, &mut |b| match parse_bnode_label(b.as_str()) {
        Some(id) => id.payload(),
        None => {
            foreign.get_or_insert_with(|| b.as_str().to_string());
            0
        }
    });
    if let Some(label) = foreign {
        return Err(Error::Diverged(format!(
            "replicated blank node _:{label} is not in stored b<hex> form"
        )));
    }
    if let Term::BlankNode(b) = t {
        return Ok(parse_bnode_label(b.as_str()).expect("checked above"));
    }
    if let Ok(i) = gen_.vocab.find(&key) {
        return Ok(Id::vocab(i));
    }
    gen_.intern_delta_key(&key)
}

fn lookup_term_in_gen(gen_: &Generation, t: &Term) -> Result<Option<Id>> {
    if let Some(id) = id::inline_id(t) {
        return Ok(Some(id));
    }
    let mut foreign = None;
    let mut key = Vec::new();
    id::write_term_key_with(t, &mut key, &mut |b| match parse_bnode_label(b.as_str()) {
        Some(id) => id.payload(),
        None => {
            foreign.get_or_insert_with(|| b.as_str().to_string());
            0
        }
    });
    if let Some(label) = foreign {
        return Err(Error::Diverged(format!(
            "replicated blank node _:{label} is not in stored b<hex> form"
        )));
    }
    if let Term::BlankNode(b) = t {
        return Ok(Some(parse_bnode_label(b.as_str()).expect("checked above")));
    }
    if let Ok(i) = gen_.vocab.find(&key) {
        return Ok(Some(Id::vocab(i)));
    }
    Ok(gen_.dvocab.find(&key).map(Id::delta))
}

fn quad_present_in(base: &Snapshot, delta: &Delta, q: &[Id; 4]) -> Result<(bool, bool)> {
    let idx = Perm::Spo.index();
    let key = Perm::Spo.to_key(q);
    let in_base = base.generation.perms[idx].contains(&base.cache, &key)?;
    let present = delta.ins[idx].contains(&key) || (in_base && !delta.del[idx].contains(&key));
    Ok((present, in_base))
}

fn copy_dir_recursive(src: &Path, dst: &Path) -> Result<()> {
    std::fs::create_dir_all(dst)?;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let ty = entry.file_type()?;
        let to = dst.join(entry.file_name());
        if ty.is_dir() {
            copy_dir_recursive(&entry.path(), &to)?;
        } else if ty.is_file() {
            std::fs::copy(entry.path(), &to)?;
        }
    }
    Ok(())
}

/// Move `src` to `dst`, falling back to recursive copy + remove on cross-device rename (`EXDEV`).
fn move_dir_into(src: &Path, dst: &Path) -> Result<()> {
    match std::fs::rename(src, dst) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::CrossesDevices => {
            copy_dir_recursive(src, dst)?;
            let _ = std::fs::remove_dir_all(src);
            Ok(())
        }
        Err(e) => Err(e.into()),
    }
}

impl Store {
    /// Current replication role of this dataset (`Primary`, `Replica`, or `Demoted`).
    pub fn role(&self) -> Role {
        self.role.read().clone()
    }

    /// Set the dataset's replication role durably in `replication.json`.
    pub fn set_role(&self, role: Role) -> Result<()> {
        let _w = self.writer.lock();
        let mut rep = self.replication.lock();
        rep.file.set_role(&role);
        if let Some(root) = &self.root {
            write_replication_file(root, &rep.file)?;
            sync_dir(root)?;
        }
        *self.role.write() = role;
        Ok(())
    }

    /// Refuse ordinary local writes when the dataset is a `Replica` or `Demoted`
    /// (spec F10 §2.4, §2.7).
    pub(crate) fn check_writable_role(&self) -> Result<()> {
        match &*self.role.read() {
            Role::Primary => Ok(()),
            Role::Replica { .. } => Err(Error::ReadReplica { primary: None }),
            Role::Demoted => Err(Error::Demoted),
        }
    }

    /// Previous dataset identities before promotions, oldest first (spec F10 §4.7).
    pub fn lineage(&self) -> Vec<LineageEntry> {
        self.lineage.read().clone()
    }

    /// Check `(query_id, seq)` against this dataset's current id and lineage chain.
    pub fn check_lineage(&self, query_id: uuid::Uuid, seq: u64) -> LineageCheck {
        let cur = self.dataset_id();
        let lin = self.lineage.read();
        check_lineage(cur, &lin, query_id, seq)
    }

    /// Snapshot of this dataset's persisted replication metadata (`replication.json`).
    pub fn replication_file(&self) -> ReplicationFile {
        self.replication.lock().file.clone()
    }

    /// Record the last applied followed settings tag in `replication.json`.
    pub fn set_replication_settings_tag(&self, tag: Option<String>) -> Result<()> {
        let mut rep = self.replication.lock();
        rep.file.settings_tag = tag;
        if let Some(root) = &self.root {
            write_replication_file(root, &rep.file)?;
        }
        Ok(())
    }

    /// Replace the prefix map on a replica from the primary's followed settings without
    /// hitting the ordinary user write fence (spec F10 §4.6).
    pub fn apply_replicated_prefixes(&self, prefixes: BTreeMap<String, String>) -> Result<()> {
        if !self.role().is_replica() {
            return Err(Error::Conflict(
                "apply_replicated_prefixes requires a replica dataset".into(),
            ));
        }
        let mut p = self.prefixes.lock();
        if let Some(root) = &self.root {
            let bytes = serde_json::to_vec_pretty(&prefixes)
                .map_err(|e| Error::Invalid(format!("serializing prefixes: {e}")))?;
            write_atomic(&root.join("prefixes.json"), &bytes)?;
        }
        *p = prefixes;
        Ok(())
    }

    /// Update the primary's follower registry and history hold for `name` (spec F10 §2.3.3).
    pub fn record_follower(
        &self,
        name: &str,
        applied: u64,
        applied_stream_pos: u64,
        last_record_hash: Option<String>,
        address: Option<String>,
        hold_ttl_ms: u64,
    ) -> Result<()> {
        let now = self.now_ms();
        let mut rep = self.replication.lock();
        rep.file.followers.insert(
            name.to_string(),
            FollowerRecord {
                name: name.to_string(),
                applied,
                applied_stream_pos,
                last_record_hash,
                address,
                last_seen_ms: now,
            },
        );
        if hold_ttl_ms > 0 {
            rep.hold_ttls
                .insert(name.to_string(), now.saturating_add(hold_ttl_ms as i64));
        } else {
            rep.hold_ttls.remove(name);
        }
        let active_holds: Vec<ReplicaHold> = rep
            .file
            .followers
            .values()
            .filter_map(|f| {
                let expires_ms = *rep.hold_ttls.get(&f.name)?;
                if expires_ms > now {
                    Some(ReplicaHold {
                        name: f.name.clone(),
                        applied: f.applied,
                        expires_ms,
                    })
                } else {
                    None
                }
            })
            .collect();
        self.replica_holds.store(Arc::new(active_holds));
        if let Some(root) = &self.root {
            // Persist follower registry best-effort atomically so it survives restarts.
            write_replication_file(root, &rep.file)?;
        }
        Ok(())
    }

    /// Initialize persisted follower holds on open with a configured hold TTL.
    pub fn refresh_follower_holds(&self, hold_ttl_ms: u64) {
        let now = self.now_ms();
        let mut rep = self.replication.lock();
        let mut active = Vec::new();
        let mut updates = Vec::new();
        for f in rep.file.followers.values() {
            if hold_ttl_ms > 0 {
                let exp = f.last_seen_ms.saturating_add(hold_ttl_ms as i64);
                if exp > now {
                    updates.push((f.name.clone(), exp));
                    active.push(ReplicaHold {
                        name: f.name.clone(),
                        applied: f.applied,
                        expires_ms: exp,
                    });
                }
            }
        }
        for (name, exp) in updates {
            rep.hold_ttls.insert(name, exp);
        }
        self.replica_holds.store(Arc::new(active));
    }

    /// Create a consistent replication capture whose generation lease is recorded as
    /// `Hold::Capture(capture_id)` (`capture:<id>` in `/$/history/{ds}`, spec F10 §2.3.2).
    pub fn replication_capture(&self, capture_id: &str) -> Result<BackupCapture> {
        self.backup_capture_with_kind(capture_id, &Default::default(), LeaseKind::Capture)
    }

    /// Current durable `next_bnode` counter for replication commit headers (spec F10 §2.3.1).
    pub fn next_bnode_counter(&self) -> u64 {
        self.writer.lock().next_bnode
    }

    /// Apply replicated commits that follow the head, in order, with one batched WAL fsync
    /// (spec F10 §2.10, §4.2).
    ///
    /// Fails with [`Error::Conflict`] on a sequence gap or non-replica role, and with
    /// [`Error::Diverged`] on a net-change violation (`A` present or `D` absent), count
    /// mismatch, quad-count mismatch, or digest mismatch.
    pub fn apply_replicated(&self, commits: &[ReplicatedCommit]) -> Result<u64> {
        if commits.is_empty() {
            return Ok(self.head_commit().seq);
        }
        let ds_id = self.dataset_id();
        let mut prev_hash = self
            .replication
            .lock()
            .file
            .last_hash_bytes()?
            .unwrap_or([0u8; 32]);
        let mut envelopes = Vec::with_capacity(commits.len());
        for rc in commits {
            let env = ReplicationEnvelope::data_commit(ds_id, rc.commit.seq, prev_hash, rc.clone());
            prev_hash = env.record_hash;
            envelopes.push(env);
        }
        self.apply_replicated_envelopes(&envelopes)
    }

    /// Apply versioned F10 [`ReplicationEnvelope`]s, verifying format version, unconditional
    /// `recordHash` chain continuity, idempotent duplicate hash equivalence, net-change
    /// invariants, counts, and optional F06 digests, with one batched WAL fsync.
    pub fn apply_replicated_envelopes(&self, envelopes: &[ReplicationEnvelope]) -> Result<u64> {
        if envelopes.is_empty() {
            return Ok(self.head_commit().seq);
        }
        if !self.role().is_replica() {
            return Err(Error::Conflict(
                "apply_replicated requires a dataset with role 'replica'".into(),
            ));
        }

        let family = Arc::new(
            self.family
                .gate
                .enter(&Default::default())
                .expect("uncancellable family entry"),
        );
        let mut w = self.writer.lock();
        if w.poisoned {
            return Err(Error::Poisoned);
        }
        self.drain_group(&mut w, None)?;
        let _family = family;

        if !self.role().is_replica() {
            return Err(Error::Conflict(
                "apply_replicated requires a dataset with role 'replica'".into(),
            ));
        }

        let dataset_id = self.dataset_id();
        let base_snap = self.current.load_full();
        let gen_ = base_snap.generation.clone();
        let local_gen_no = commit::generation_number(&gen_.name);
        let mut working_delta = base_snap.delta.clone();
        let mut working_head = w.head;
        let mut working_next_bnode = w.next_bnode;
        let mut working_quads = working_head.quads;

        // Track replication metadata state before persisting.
        let mut rep_snapshot = self.replication.lock().file.clone();
        let digests_on = self.annotations.lock().digests();
        let mut parent_digest = if digests_on {
            self.annotations
                .lock()
                .get(working_head.seq)
                .and_then(|a| a.digest)
        } else {
            None
        };

        // Check free-disk reserve before staging writes (no quota refusal on replicas, §4.2).
        if let (Some(root), Some(reserve)) = (&self.root, self.opts.min_free_disk_bytes) {
            crate::disk::check_reserve(root, reserve, 0, false)?;
        }

        struct PreparedCommit {
            info: CommitInfo,
            snapshot: Arc<Snapshot>,
            ops: Vec<(u8, [Id; 4])>,
            wal_bytes: Vec<u8>,
            annotation: Annotation,
        }

        let mut prepared: Vec<PreparedCommit> = Vec::with_capacity(envelopes.len());
        let mut total_wal_bytes: usize = 0;

        for env in envelopes {
            env.verify()?;
            if env.format != REPLICATION_RECORD_FORMAT {
                return Err(Error::Unsupported(format!(
                    "replication-record format {} is not supported",
                    env.format
                )));
            }
            if env.dataset_id != dataset_id {
                return Err(Error::Diverged(format!(
                    "envelope dataset {} does not match replica dataset {dataset_id}",
                    env.dataset_id
                )));
            }

            let rc = match &env.variant {
                EnvelopeVariant::DataCommit(rc) => rc,
                EnvelopeVariant::BulkCopy { commit, .. } => {
                    return Err(Error::Conflict(format!(
                        "bulk copy required at commit {}",
                        commit.seq
                    )));
                }
                EnvelopeVariant::SettingsUpdate { .. } => {
                    // Record stream position progression for non-data envelope.
                    rep_snapshot.note_record_hash(env.stream_pos, env.record_hash);
                    continue;
                }
            };

            // Idempotent duplicate check (spec F10 §4.2, §13.2).
            if rc.commit.seq <= working_head.seq {
                if let Some(stored_hash) = rep_snapshot.hash_at(env.stream_pos)?
                    && stored_hash != env.record_hash
                {
                    return Err(Error::Diverged(format!(
                        "duplicate commit {} (streamPos {}) recordHash mismatch: expected {}, got {}",
                        rc.commit.seq,
                        env.stream_pos,
                        hex_encode(&stored_hash),
                        hex_encode(&env.record_hash)
                    )));
                }
                continue;
            }

            // Gap check.
            if rc.commit.seq != working_head.seq + 1 {
                return Err(Error::Conflict(format!(
                    "replicated commit gap: expected commit {}, got {}",
                    working_head.seq + 1,
                    rc.commit.seq
                )));
            }

            // Verify recordHash chain against last applied hash when initialized.
            if let Some(last_hash) = rep_snapshot.last_hash_bytes()?
                && env.parent_record_hash != [0u8; 32]
                && env.parent_record_hash != last_hash
            {
                return Err(Error::Diverged(format!(
                    "recordHash chain break at commit {} (streamPos {}): expected parent {}, got {}",
                    rc.commit.seq,
                    env.stream_pos,
                    hex_encode(&last_hash),
                    hex_encode(&env.parent_record_hash)
                )));
            }

            // Apply net changes strictly against current state (§4.2 steps 3-5).
            let mut commit_ops: Vec<(u8, [Id; 4])> = Vec::with_capacity(rc.changes.len());
            let mut actual_ins: u64 = 0;
            let mut actual_del: u64 = 0;
            let mut deleted_nquads = Vec::new();
            let mut inserted_nquads = Vec::new();
            let mut touches_default_graph = false;

            for (op, q) in &rc.changes {
                if matches!(q.graph_name, GraphName::DefaultGraph) {
                    touches_default_graph = true;
                }
                match op {
                    DiffOp::Remove => {
                        let Some(ids) = lookup_replicated_quad(&gen_, q)? else {
                            return Err(Error::Diverged(format!(
                                "commit {}: D row references quad absent from replica vocabulary: {q}",
                                rc.commit.seq
                            )));
                        };
                        let (present, in_base) = quad_present_in(&base_snap, &working_delta, &ids)?;
                        if !present {
                            return Err(Error::Diverged(format!(
                                "commit {}: D row quad is not present in replica: {q}",
                                rc.commit.seq
                            )));
                        }
                        apply(&gen_, &mut working_delta, &ids, false, in_base);
                        commit_ops.push((WAL_DELETE, ids));
                        actual_del += 1;
                        if digests_on {
                            deleted_nquads.push(quad_to_nquads_line(q));
                        }
                    }
                    DiffOp::Add => {
                        let ids = intern_replicated_quad(&gen_, q)?;
                        let (present, in_base) = quad_present_in(&base_snap, &working_delta, &ids)?;
                        if present {
                            return Err(Error::Diverged(format!(
                                "commit {}: A row quad is already present in replica: {q}",
                                rc.commit.seq
                            )));
                        }
                        apply(&gen_, &mut working_delta, &ids, true, in_base);
                        commit_ops.push((WAL_INSERT, ids));
                        actual_ins += 1;
                        if digests_on {
                            inserted_nquads.push(quad_to_nquads_line(q));
                        }
                    }
                }
            }

            // Count verification (§4.2 step 4).
            if rc.commit.exact
                && (actual_ins != rc.commit.inserted || actual_del != rc.commit.deleted)
            {
                return Err(Error::Diverged(format!(
                    "commit {}: exact count mismatch (expected +{} -{}, applied +{actual_ins} -{actual_del})",
                    rc.commit.seq, rc.commit.inserted, rc.commit.deleted
                )));
            }
            let new_quads = working_quads
                .checked_add(actual_ins)
                .and_then(|v| v.checked_sub(actual_del))
                .ok_or_else(|| {
                    Error::Diverged(format!("commit {}: quad count underflow", rc.commit.seq))
                })?;
            if new_quads != rc.commit.quads {
                return Err(Error::Diverged(format!(
                    "commit {}: quad count mismatch (expected {}, got {new_quads})",
                    rc.commit.seq, rc.commit.quads
                )));
            }

            working_next_bnode = working_next_bnode.max(rc.next_bnode);
            let mut commit_info = rc.commit;
            commit_info.generation = local_gen_no;
            commit_info.default_graph = touches_default_graph || rc.commit.default_graph;

            // Optional F06 chained digest verification (§4.2 step 7).
            let computed_digest = if digests_on {
                let d = change_digest(
                    dataset_id,
                    &commit_info,
                    parent_digest.as_ref(),
                    deleted_nquads,
                    inserted_nquads,
                );
                if let Some(expected) = rc.digest
                    && expected != d
                {
                    return Err(Error::Diverged(format!(
                        "commit {}: F06 change digest mismatch (expected {}, got {})",
                        rc.commit.seq,
                        hex_encode(&expected),
                        hex_encode(&d)
                    )));
                }
                parent_digest = Some(d);
                Some(d)
            } else {
                rc.digest
            };

            let annotation = Annotation {
                message: rc.message.clone(),
                digest: computed_digest,
            };
            let ann_flag = if !annotation.is_empty() {
                commit::WAL_FLAG_ANNOTATED
            } else {
                0
            };

            let wal_bytes = wal::encode_txn(
                &commit_ops,
                ConfigurationBinding::LegacyUnbound,
                working_next_bnode,
                wal::Seal::of(&commit_info, ann_flag, 0),
            )?;
            total_wal_bytes = total_wal_bytes.saturating_add(wal_bytes.len());

            let prev_snap_ref = prepared.last().map_or(&base_snap, |p| &p.snapshot);
            let mut new_snap = SnapshotBuilder::after(prev_snap_ref, commit_info.seq)
                .delta(working_delta.clone())
                .build();
            self.maintain_geo(&mut new_snap, prev_snap_ref, &commit_ops);

            working_head = commit_info;
            working_quads = new_quads;
            rep_snapshot.note_record_hash(env.stream_pos, env.record_hash);

            prepared.push(PreparedCommit {
                info: commit_info,
                snapshot: Arc::new(new_snap),
                ops: commit_ops,
                wal_bytes,
                annotation,
            });
        }

        if prepared.is_empty() {
            // Only duplicates or settings markers were seen.
            if let Some(root) = &self.root {
                write_replication_file(root, &rep_snapshot)?;
            }
            self.replication.lock().file = rep_snapshot;
            return Ok(w.head.seq);
        }

        // Batched durability: 1) delta vocab sync, 2) single WAL write + ONE fsync,
        // 3) annotations sync, 4) atomic replication.json, 5) publish in order.
        if self.root.is_some() {
            // 1. Flush & sync delta vocabulary once for the batch.
            let vocab_len = gen_.dvocab.len();
            if gen_.dvocab.needs_sync_to(vocab_len) {
                gen_.dvocab.flush_to(vocab_len).inspect_err(|_| {
                    w.poisoned = true;
                })?;
            }

            // 2. Write all WAL bytes in one contiguous buffer and fsync ONCE.
            let mut combined_wal = Vec::with_capacity(total_wal_bytes);
            let mut log_ends = Vec::with_capacity(prepared.len());
            let mut cursor = w.wal_len;
            for p in &prepared {
                combined_wal.extend_from_slice(&p.wal_bytes);
                cursor += p.wal_bytes.len() as u64;
                log_ends.push(cursor);
            }
            if let Some(wal_file) = w.wal.as_ref() {
                let res = {
                    let mut io = w.tail.lock();
                    let r = wal::write_commit(wal_file, w.wal_len, &mut io.alloc, &combined_wal, 0)
                        .and_then(|()| wal_file.sync_data());
                    if r.is_ok() {
                        io.end = cursor;
                    }
                    r
                };
                if let Err(e) = res {
                    w.poisoned = true;
                    return Err(Error::Io(e));
                }
                w.wal_len = cursor;
            }

            // 3. Persist annotations for the batch.
            {
                let mut anns = self.annotations.lock();
                for p in &prepared {
                    if !p.annotation.is_empty() {
                        anns.append(p.info.seq, p.annotation.clone(), dataset_id, || 0)
                            .inspect_err(|_| {
                                w.poisoned = true;
                            })?;
                    }
                }
            }

            // 4. Persist replication.json atomically.
            if let Some(root) = &self.root {
                write_replication_file(root, &rep_snapshot)?;
            }
            self.replication.lock().file = rep_snapshot;

            // 5. Publish each commit in order.
            w.head = working_head;
            w.next_bnode = working_next_bnode;
            for (p, end) in prepared.into_iter().zip(log_ends) {
                let change =
                    self.change_of_log(&p.info, None, p.annotation.message.clone(), &gen_, &p.ops);
                self.publish_committed(Publication::Commit(Committed {
                    info: p.info,
                    snapshot: p.snapshot,
                    configuration: ConfigurationBinding::LegacyUnbound,
                    log_end: Some(end),
                    changes: Some(&p.ops),
                    change,
                    validated: false,
                }));
            }
        } else {
            // In-memory replica support (primarily for unit tests).
            {
                let mut anns = self.annotations.lock();
                for p in &prepared {
                    if !p.annotation.is_empty() {
                        let _ = anns.append(p.info.seq, p.annotation.clone(), dataset_id, || 0);
                    }
                }
            }
            self.replication.lock().file = rep_snapshot;
            w.head = working_head;
            w.next_bnode = working_next_bnode;
            for p in prepared {
                let change =
                    self.change_of_log(&p.info, None, p.annotation.message.clone(), &gen_, &p.ops);
                self.publish_committed(Publication::Commit(Committed {
                    info: p.info,
                    snapshot: p.snapshot,
                    configuration: ConfigurationBinding::LegacyUnbound,
                    log_end: None,
                    changes: Some(&p.ops),
                    change,
                    validated: false,
                }));
            }
        }

        // Update history's current generation end.
        if let Some(hist) = &self.history {
            let mut h = hist.lock();
            if let Some(entry) = h.gens.get_mut(&local_gen_no) {
                entry.end = working_head.seq;
            }
        }
        Ok(working_head.seq)
    }

    /// Online adoption of a verified copied generation whose head is at or after this
    /// replica's head (bulk commit or `410 history-gone` gap catch-up; spec F10 §4.3).
    ///
    /// Never moves `Sparkles-Commit` backwards and never disrupts concurrent readers.
    pub fn adopt_generation(&self, staged: &Path) -> Result<CommitInfo> {
        self.adopt_generation_with_cut(staged, None, None)
    }

    /// Online adoption of a staged generation with optional cut `(stream_pos, record_hash)`
    /// to record atomically in `replication.json`.
    pub fn adopt_generation_with_cut(
        &self,
        staged: &Path,
        cut_stream_pos: Option<u64>,
        cut_record_hash: Option<[u8; 32]>,
    ) -> Result<CommitInfo> {
        let Some(root) = &self.root else {
            return Err(Error::unsupported(
                "adopt_generation requires a persistent replica store",
            ));
        };
        if !self.role().is_replica() {
            return Err(Error::Conflict(
                "adopt_generation requires a dataset with role 'replica'".into(),
            ));
        }

        // Pre-validate staged directory outside the writer lock (format, features, check).
        commit::check_dataset_compatibility(staged)?;
        crate::formats::check_dataset_dir(staged)?;
        let staged_id = commit::read_dataset_file(staged)?
            .ok_or_else(|| Error::Corrupt("staged copy missing dataset.json".into()))?;
        let local_id = self.dataset_id();
        if staged_id != local_id {
            return Err(Error::Diverged(format!(
                "staged copy belongs to dataset {staged_id}, expected {local_id}"
            )));
        }
        let check_report =
            crate::check::check(staged, &crate::check::CheckOptions { quick: true })?;
        if check_report.status == crate::check::Status::Error {
            let errs: Vec<String> = check_report
                .checks
                .iter()
                .flat_map(|c| c.issues.iter())
                .filter(|i| i.status == crate::check::Status::Error)
                .map(|i| i.message.clone())
                .collect();
            return Err(Error::Corrupt(format!(
                "staged generation failed integrity check: {}",
                errs.join("; ")
            )));
        }

        let staged_current = std::fs::read_to_string(staged.join("CURRENT"))
            .map_err(|e| Error::Corrupt(format!("staged copy missing CURRENT: {e}")))?
            .trim()
            .to_string();
        let staged_gen_dir = staged.join(&staged_current);
        if !staged_gen_dir.is_dir() {
            return Err(Error::Corrupt(format!(
                "staged generation directory {staged_current} missing"
            )));
        }
        let staged_catalog = commit::read_catalog(&staged.join("commits.bin"))?
            .ok_or_else(|| Error::Corrupt("staged copy missing valid commits.bin".into()))?;
        if staged_catalog.0 != local_id {
            return Err(Error::Diverged(format!(
                "staged commits.bin belongs to {}, expected {local_id}",
                staged_catalog.0
            )));
        }
        let staged_head = *staged_catalog
            .1
            .last()
            .ok_or_else(|| Error::Corrupt("staged commits.bin is empty".into()))?;
        let staged_gen_commit = commit::read_gen_commit_full(&staged_gen_dir)?
            .ok_or_else(|| Error::Corrupt("staged generation missing commit.json".into()))?;
        let staged_annotations = crate::annotations::read(staged)?;

        // Take writer lock for the atomic install and CURRENT switch.
        let family = Arc::new(
            self.family
                .gate
                .enter(&Default::default())
                .expect("uncancellable family entry"),
        );
        let mut w = self.writer.lock();
        if w.poisoned {
            return Err(Error::Poisoned);
        }
        self.drain_group(&mut w, None)?;
        let _family = family;

        if !self.role().is_replica() {
            return Err(Error::Conflict(
                "adopt_generation requires a dataset with role 'replica'".into(),
            ));
        }

        let old_head = w.head;
        if staged_head.seq < old_head.seq {
            return Err(Error::Conflict(format!(
                "refusing to adopt generation at commit {} behind current head {}",
                staged_head.seq, old_head.seq
            )));
        }
        if staged_head.seq == old_head.seq {
            // Already at this commit; nothing to adopt.
            return Ok(old_head);
        }

        // Sync current catalog before switching away from the old generation's WAL.
        self.catalog.lock().sync()?;
        self.sync_change_log()?;

        // Pick the next unused local generation number (`gen-NNNN`).
        let mut max_gen = commit::generation_number(&self.current.load().generation.name);
        if let Some(hist) = &self.history
            && let Some(&highest) = hist.lock().gens.keys().next_back()
        {
            max_gen = max_gen.max(highest);
        }
        for entry in std::fs::read_dir(root)? {
            let entry = entry?;
            let n = commit::generation_number(&entry.file_name().to_string_lossy());
            max_gen = max_gen.max(n);
        }
        let local_gen_no = max_gen + 1;
        let local_gen_name = commit::generation_name(local_gen_no);
        let local_gen_dir = root.join(&local_gen_name);

        // Move staged generation directory into `<root>/gen-NNNN` and remap `commit.json`
        // to the local generation name (spec F10 §4.1, §4.3).
        move_dir_into(&staged_gen_dir, &local_gen_dir)?;
        let mut remapped_base = staged_gen_commit.commit;
        remapped_base.generation = local_gen_no;
        let commit_json_bytes =
            commit::gen_commit_bytes(local_id, &staged_gen_commit.origin, &remapped_base);
        write_atomic(&local_gen_dir.join("commit.json"), &commit_json_bytes)?;

        // Open the moved generation and replay its WAL (if any commits sit atop its base).
        let gen_ = Arc::new(Generation::open(&local_gen_dir, &local_gen_name, true)?);
        let wal_path = local_gen_dir.join("wal.log");
        let (delta, wal_file, wal_len, wal_index, replayed_next_bnode, replayed_commits) =
            if wal_path.exists() {
                let mut replay_delta = Delta::default();
                let mut replayed_next = gen_.meta.next_bnode;
                let mut replayed = Vec::new();
                let mut idx = wal::WalIndex::new(remapped_base.seq);
                let mut good_end = wal::HEADER_BYTES;
                let bytes = std::fs::read(&wal_path)?;
                if bytes.len() as u64 >= wal::HEADER_BYTES {
                    if bytes[..8] == wal::MAGIC {
                        let version = u32::from_le_bytes(bytes[8..12].try_into().unwrap());
                        crate::formats::WAL.check("staged wal.log", version, None)?;
                    }
                    let mut pos = wal::HEADER_BYTES as usize;
                    let mut txn_start = pos;
                    let mut txn_ops: Vec<(u8, [Id; 4])> = Vec::new();
                    let mut txn_quads = remapped_base.quads;
                    while pos + WAL_REC <= bytes.len() {
                        let rec: &[u8; WAL_REC] = bytes[pos..pos + WAL_REC].try_into().unwrap();
                        let rec_start = pos;
                        pos += WAL_REC;
                        match rec[0] {
                            WAL_INSERT => {
                                let q = wal_decode_quad(rec);
                                txn_ops.push((WAL_INSERT, q));
                            }
                            WAL_DELETE => {
                                let q = wal_decode_quad(rec);
                                txn_ops.push((WAL_DELETE, q));
                            }
                            WAL_COMMIT => {
                                let data_slice = &bytes[txn_start..rec_start];
                                let Some(Ok((seq, timestamp_ms, kind, flags))) =
                                    commit::open_wal_commit(rec, data_slice)
                                else {
                                    break;
                                };
                                let next_bnode = u64::from_le_bytes(rec[1..9].try_into().unwrap());
                                let mut ins = 0u64;
                                let mut del = 0u64;
                                for &(op, q) in &txn_ops {
                                    let in_base = gen_.perms[Perm::Spo.index()]
                                        .contains(&self.cache, &Perm::Spo.to_key(&q))?;
                                    if op == WAL_INSERT {
                                        apply(&gen_, &mut replay_delta, &q, true, in_base);
                                        ins += 1;
                                    } else {
                                        apply(&gen_, &mut replay_delta, &q, false, in_base);
                                        del += 1;
                                    }
                                }
                                txn_quads = txn_quads.saturating_add(ins).saturating_sub(del);
                                replayed_next = replayed_next.max(next_bnode);
                                let info = CommitInfo {
                                    seq,
                                    timestamp_ms,
                                    kind,
                                    inserted: ins,
                                    deleted: del,
                                    quads: txn_quads,
                                    generation: local_gen_no,
                                    bulk: false,
                                    exact: true,
                                    reconstructed: false,
                                    default_graph: true,
                                    unvalidated: flags & commit::WAL_FLAG_UNVALIDATED != 0,
                                };
                                good_end = pos as u64;
                                idx.note(wal::WalPoint {
                                    seq: info.seq,
                                    offset: good_end,
                                });
                                replayed.push(info);
                                txn_ops.clear();
                                txn_start = pos;
                            }
                            WAL_CONFIGURATION | WAL_CONTROL => {}
                            _ => break,
                        }
                    }
                }
                let f = OpenOptions::new().read(true).write(true).open(&wal_path)?;
                f.set_len(good_end)?;
                f.sync_data()?;
                (replay_delta, f, good_end, idx, replayed_next, replayed)
            } else {
                let f = wal::open_for_append(&wal_path, wal::PLAIN_VERSION)?;
                (
                    Delta::default(),
                    f,
                    wal::HEADER_BYTES,
                    wal::WalIndex::new(remapped_base.seq),
                    gen_.meta.next_bnode,
                    Vec::new(),
                )
            };

        let adopted_head = replayed_commits.last().copied().unwrap_or(remapped_base);
        if adopted_head.seq != staged_head.seq {
            let _ = std::fs::remove_dir_all(&local_gen_dir);
            return Err(Error::Corrupt(format!(
                "staged generation replayed to commit {}, but commits.bin reports {}",
                adopted_head.seq, staged_head.seq
            )));
        }

        // Append missing catalog records with local generation remapping (0 for commits
        // never held locally, `local_gen_no` for commits held by this generation; §4.1).
        {
            let mut cat = self.catalog.lock();
            for mut rec in staged_catalog
                .1
                .into_iter()
                .filter(|c| c.seq > old_head.seq)
            {
                rec.generation = if rec.seq >= remapped_base.seq {
                    local_gen_no
                } else {
                    0
                };
                cat.append(rec);
            }
            cat.sync()?;
        }

        // Append missing annotations and sync.
        {
            let mut anns = self.annotations.lock();
            for (seq, ann) in staged_annotations {
                if seq > old_head.seq && !ann.is_empty() {
                    anns.append(seq, ann, local_id, || 0)?;
                }
            }
        }

        // Sync generation directory and root before switching CURRENT atomically.
        sync_dir(&local_gen_dir)?;
        sync_dir(root)?;
        if let Err(f) = self.switch_generation(&mut w, root, &local_gen_name) {
            if !f.maybe_switched {
                let _ = std::fs::remove_dir_all(&local_gen_dir);
            }
            return Err(f.error);
        }

        let wal_size = wal_file.metadata()?.len();
        self.adopt_generation_log(
            &mut w,
            &gen_,
            NextLog {
                wal: Arc::new(wal_file),
                tail: wal::Tail::new(wal_size, wal_len),
                len: wal_len,
                index: wal_index,
                vocab_preallocated: 0,
            },
        );
        self.disarm_switch(&mut w);

        w.head = adopted_head;
        w.next_bnode = w.next_bnode.max(replayed_next_bnode);
        w.tap = None;

        // Register adopted generation in history (old generation stays alive for readers/GC).
        let old_snap = self.current.load_full();
        let old_gen_no = commit::generation_number(&old_snap.generation.name);
        if let Some(hist) = &self.history {
            let mut h = hist.lock();
            if let Some(old_entry) = h.gens.get_mut(&old_gen_no) {
                old_entry.end = old_head.seq;
                old_entry.bytes = dir_bytes(old_entry.dir.as_path());
            }
            h.gens.insert(
                local_gen_no,
                crate::history::GenEntry {
                    name: local_gen_name.clone(),
                    dir: local_gen_dir.clone(),
                    base: remapped_base,
                    end: adopted_head.seq,
                    bytes: 0,
                },
            );
        }

        // Persist updated replication.json position.
        {
            let mut rep = self.replication.lock();
            let pos = cut_stream_pos.unwrap_or(adopted_head.seq);
            if let Some(hash) = cut_record_hash {
                rep.file.note_record_hash(pos, hash);
            } else if pos > rep.file.applied_stream_pos {
                rep.file.applied_stream_pos = pos;
                rep.file.last_record_hash = None;
            }
            write_replication_file(root, &rep.file)?;
        }

        // Build and publish new snapshot (monotonic: `adopted_head.seq > old_head.seq`).
        let mut new_snap = self
            .snapshot_of(gen_, adopted_head.seq)
            .version(old_snap.version + 1)
            .delta(delta)
            .build();
        self.rebuild_text_locked(&mut new_snap, &old_snap);
        self.rebuild_geo_locked(&mut new_snap, &old_snap);
        self.current.store(Arc::new(new_snap));
        self.commits.send_replace(adopted_head.seq);

        // Run history GC so unneeded old generations are cleaned up cleanly.
        self.collect_history(local_gen_no, adopted_head.seq);
        self.quota.invalidate();

        Ok(adopted_head)
    }

    /// Manually promote this replica to a writable primary (spec F10 §2.7, §4.7, §6).
    ///
    /// Writes a crash-safe `promoting` marker to `replication.json` before reidentifying
    /// files, mints a fresh dataset UUID, appends the old identity and fork commit to
    /// `dataset.json`'s `lineage`, and flips the role to `Primary`.
    pub fn promote(&self) -> Result<(uuid::Uuid, LineageEntry)> {
        let family = Arc::new(
            self.family
                .gate
                .enter(&Default::default())
                .expect("uncancellable family entry"),
        );
        let mut w = self.writer.lock();
        if w.poisoned {
            return Err(Error::Poisoned);
        }
        self.drain_group(&mut w, None)?;
        let _family = family;

        if !self.role().is_replica() {
            return Err(Error::Conflict(format!(
                "cannot promote dataset with role '{}' (must be 'replica')",
                self.role().as_str()
            )));
        }

        let old_id = self.dataset_id();
        let new_id = uuid::Uuid::new_v4();
        let fork_seq = w.head.seq;
        let promoted_ms = self.now_ms();
        let entry = LineageEntry {
            id: old_id,
            end: fork_seq,
            promoted_ms,
        };

        if let Some(root) = &self.root {
            // 1. Write crash-recovery promotion marker BEFORE mutating any identity file.
            {
                let mut rep = self.replication.lock();
                rep.file.promoting = Some(PendingPromotion {
                    new_id,
                    old_id,
                    fork_seq,
                    promoted_ms,
                });
                write_replication_file(root, &rep.file)?;
                sync_dir(root)?;
            }

            // 2. Sync catalog, changelog, and WAL so on-disk files are complete.
            self.catalog.lock().sync()?;
            self.sync_change_log()?;
            if let Some(wal) = &w.wal {
                wal.sync_data()?;
            }

            // 3. Reidentify all on-disk metadata files atomically (`dataset.json` last).
            commit::reidentify_with_origin(
                root,
                new_id,
                ForkedFrom {
                    id: old_id,
                    seq: fork_seq,
                },
                "promote",
                Some(entry),
            )?;

            // 4. Reopen live file handles against the reidentified files.
            self.catalog.lock().reopen_after_reidentify()?;
            self.annotations
                .lock()
                .reopen_after_reidentify(new_id, fork_seq)?;
            if let Some(log) = &self.changelog {
                log.reopen_after_reidentify(new_id)?;
            }
        }

        // 5. Update live store identity, lineage, and role, then clear `promoting`.
        self.dataset_id.store(Arc::new(new_id));
        self.lineage.write().push(entry);
        self.quota.invalidate();
        *self.role.write() = Role::Primary;

        {
            let mut rep = self.replication.lock();
            rep.file.set_role(&Role::Primary);
            rep.file.promoting = None;
            if let Some(root) = &self.root {
                write_replication_file(root, &rep.file)?;
                sync_dir(root)?;
            }
        }

        Ok((new_id, entry))
    }

    /// Adopt a promoted primary's new dataset identity and lineage when this replica's
    /// head is at or before the fork commit (spec F10 §2.7, §4.7).
    pub fn adopt_lineage(&self, new_id: uuid::Uuid, new_lineage: &[LineageEntry]) -> Result<()> {
        let family = Arc::new(
            self.family
                .gate
                .enter(&Default::default())
                .expect("uncancellable family entry"),
        );
        let mut w = self.writer.lock();
        if w.poisoned {
            return Err(Error::Poisoned);
        }
        self.drain_group(&mut w, None)?;
        let _family = family;

        if !self.role().is_replica() {
            return Err(Error::Conflict(
                "adopt_lineage requires a dataset with role 'replica'".into(),
            ));
        }

        let old_id = self.dataset_id();
        let head_seq = w.head.seq;
        match check_lineage(new_id, new_lineage, old_id, head_seq) {
            LineageCheck::Current => return Ok(()),
            LineageCheck::AncestorCovered(_) => {}
            LineageCheck::AncestorLost(entry) => {
                return Err(Error::Diverged(format!(
                    "replica head {head_seq} is past fork commit {} of lineage {old_id}",
                    entry.end
                )));
            }
            LineageCheck::Mismatch => {
                return Err(Error::Diverged(format!(
                    "primary dataset {new_id} does not include replica lineage {old_id}"
                )));
            }
        }

        if let Some(root) = &self.root {
            self.catalog.lock().sync()?;
            self.sync_change_log()?;
            if let Some(wal) = &w.wal {
                wal.sync_data()?;
            }
            commit::reidentify_with_lineage(
                root,
                new_id,
                ForkedFrom {
                    id: old_id,
                    seq: head_seq,
                },
                "promote",
                new_lineage,
                true,
            )?;
            self.catalog.lock().reopen_after_reidentify()?;
            self.annotations
                .lock()
                .reopen_after_reidentify(new_id, head_seq)?;
            if let Some(log) = &self.changelog {
                log.reopen_after_reidentify(new_id)?;
            }
        }

        self.dataset_id.store(Arc::new(new_id));
        *self.lineage.write() = new_lineage.to_vec();
        self.quota.invalidate();
        Ok(())
    }

    /// Update the replica's upstream primary reference durably in `replication.json`.
    pub fn set_primary_ref(&self, primary: PrimaryRef) -> Result<()> {
        self.set_role(Role::Replica { primary })
    }
}

fn wal_decode_quad(rec: &[u8; WAL_REC]) -> [Id; 4] {
    let mut q = [Id::UNDEF; 4];
    for (i, slot) in q.iter_mut().enumerate() {
        let start = 1 + i * 8;
        *slot = Id(u64::from_le_bytes(
            rec[start..start + 8].try_into().unwrap(),
        ));
    }
    q
}

fn dir_bytes(dir: &Path) -> u64 {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    let mut total = 0u64;
    for e in entries.flatten() {
        if let Ok(m) = e.metadata() {
            if m.is_file() {
                total = total.saturating_add(m.len());
            } else if m.is_dir() {
                total = total.saturating_add(dir_bytes(&e.path()));
            }
        }
    }
    total
}
