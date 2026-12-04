//! Bounded state-space model checks and exhaustive real-store verification for
//! replication recovery across mixed settings/data batches, lineage/promotion,
//! crash-restart points, and follower pause/resume/reseed/divergence lifecycles.

use oxrdf::{GraphName, Literal, NamedNode, NamedOrBlankNode, Quad, Term};
use sparkles_core::commit::CommitKind;
use sparkles_core::error::Error;
use sparkles_core::guard::WriteOptions;
use sparkles_core::history::At;
use sparkles_core::replication::{
    LineageEntry, PrimaryRef, REPLICATION_FILE, REPLICATION_FORMAT,
    REPLICATION_FORMAT_MIXED_INTENT, ReplicatedCommit, ReplicationEnvelope, Role, hex_encode,
    parse_replication_file, read_replication_file, write_replication_file,
};
use sparkles_core::store::{DiffOptions, Store, StoreOptions};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::Path;
use std::sync::{Arc, Mutex};
use tempfile::TempDir;

// ============================================================================
// Part 1: Deterministic BFS Model — Mixed Settings/Data Batch Crash Recovery
// ============================================================================

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
enum StreamItemKind {
    Settings,
    Data,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct CanonicalItem {
    stream_pos: u8,
    kind: StreamItemKind,
    /// Commit sequence for `Data` items (`0` for `Settings`).
    seq: u8,
    /// Deterministic hash token modeling SHA-256 `recordHash`.
    hash: u16,
    parent_hash: u16,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct ModelPendingData {
    seq: u8,
    stream_pos: u8,
    hash: u16,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct ModelPendingSettings {
    stream_pos: u8,
    hash: u16,
    required_seq: Option<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct ModelPendingBatch {
    data: Vec<ModelPendingData>,
    settings: Vec<ModelPendingSettings>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct DiskReplication {
    applied_stream_pos: u8,
    last_hash: Option<u16>,
    record_hashes: Vec<(u8, u16)>,
    pending_batch: Option<ModelPendingBatch>,
}

impl DiskReplication {
    fn empty() -> Self {
        Self {
            applied_stream_pos: 0,
            last_hash: None,
            record_hashes: Vec::new(),
            pending_batch: None,
        }
    }

    fn note(&mut self, pos: u8, hash: u16) {
        if pos >= self.applied_stream_pos {
            self.applied_stream_pos = pos;
            self.last_hash = Some(hash);
        }
        if let Some(slot) = self.record_hashes.iter_mut().find(|(p, _)| *p == pos) {
            slot.1 = hash;
        } else {
            self.record_hashes.push((pos, hash));
            self.record_hashes.sort_unstable_by_key(|(p, _)| *p);
        }
    }

    fn lookup(&self, pos: u8) -> Option<u16> {
        if let Some((_, h)) = self.record_hashes.iter().find(|(p, _)| *p == pos) {
            return Some(*h);
        }
        if pos == self.applied_stream_pos {
            return self.last_hash;
        }
        None
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum InFlight {
    Idle,
    /// Settings-only batch staged before rename (or after rename before dir sync).
    SettingsPreRename {
        updates: Vec<(u8, u16)>,
        batch_end_idx: u8,
    },
    SettingsPostRenamePreSync {
        updates: Vec<(u8, u16)>,
        disk_before: DiskReplication,
        batch_end_idx: u8,
    },
    /// Mixed/data batch with `pending_batch` durable on disk, before WAL sync.
    DataAfterPendingBatch {
        data: Vec<ModelPendingData>,
        settings: Vec<ModelPendingSettings>,
        batch_end_idx: u8,
    },
    /// Mixed/data batch after WAL sync (full data durable), before clearing `pending_batch`.
    DataAfterWalSync {
        data: Vec<ModelPendingData>,
        settings: Vec<ModelPendingSettings>,
        batch_end_idx: u8,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct RecoveryModelState {
    wal_head: u8,
    mem_head: u8,
    mem_rep: DiskReplication,
    disk_rep: DiskReplication,
    poisoned: bool,
    ack_head: u8,
    ack_stream_pos: u8,
    /// Exact upper bound on `applied_stream_pos` justified by durable state (forbids
    /// premature recovery of trailing unacknowledged `SettingsUpdate` entries).
    max_durable_stream_pos: u8,
    /// Next stream index the upstream sender will deliver (may rewind on retry).
    delivered_until: u8,
    in_flight: InFlight,
}

#[derive(Clone, Copy, Debug)]
struct RecoveryModelConfig {
    /// Whether `PendingBatch` includes `settings_entries` (true = fixed, false = A6a bug).
    persist_settings_in_pending_batch: bool,
    /// Whether settings-only batches stage a candidate clone before rename (true = fixed,
    /// false = Additional Finding #2 bug).
    stage_settings_before_rename: bool,
    /// Negative-control mutation (P2-3): if true, recover trailing `required_seq == None`
    /// settings entries whenever all pending data commits survived WAL replay.
    recover_trailing_settings_prematurely: bool,
}

fn build_canonical_stream(pattern: &[StreamItemKind]) -> Vec<CanonicalItem> {
    let mut items = Vec::with_capacity(pattern.len());
    let mut seq = 0u8;
    let mut parent = 0u16;
    for (idx, &kind) in pattern.iter().enumerate() {
        let pos = (idx + 1) as u8;
        if kind == StreamItemKind::Data {
            seq += 1;
        }
        // Deterministic distinct hash token chained to parent.
        let hash = ((parent.wrapping_mul(31))
            .wrapping_add(u16::from(pos) * 7)
            .wrapping_add(if kind == StreamItemKind::Data {
                101
            } else {
                211
            }))
            | 1;
        items.push(CanonicalItem {
            stream_pos: pos,
            kind,
            seq: if kind == StreamItemKind::Data { seq } else { 0 },
            hash,
            parent_hash: parent,
        });
        parent = hash;
    }
    items
}

#[derive(Debug)]
enum ModelApplyOutcome {
    AlreadyCoveredNoop,
    SettingsOnly(Vec<(u8, u16)>),
    DataBatch(Vec<ModelPendingData>, Vec<ModelPendingSettings>),
    Conflict(String),
    Diverged(String),
}

/// Pure model of `Store::apply_replicated_envelopes` validation and staging phase.
fn model_prepare_batch(state: &RecoveryModelState, batch: &[CanonicalItem]) -> ModelApplyOutcome {
    let mut working_head = state.mem_head;
    let mut working_pos = state.mem_rep.applied_stream_pos;
    let mut working_last = state.mem_rep.last_hash;
    let mut working_rep = state.mem_rep.clone();

    let mut data = Vec::new();
    let mut settings_all = Vec::new();
    let mut unattached = Vec::new();
    let mut pending_settings = Vec::new();

    for item in batch {
        match item.kind {
            StreamItemKind::Settings => {
                if item.stream_pos <= working_pos && working_pos > 0 {
                    match working_rep.lookup(item.stream_pos) {
                        Some(h) if h == item.hash => continue,
                        Some(h) => {
                            return ModelApplyOutcome::Diverged(format!(
                                "dup settings {} mismatch: {h} vs {}",
                                item.stream_pos, item.hash
                            ));
                        }
                        None => {
                            return ModelApplyOutcome::Conflict(format!(
                                "dup settings {} lacks retained recordHash evidence",
                                item.stream_pos
                            ));
                        }
                    }
                }
                if item.stream_pos != working_pos + 1 {
                    return ModelApplyOutcome::Conflict(format!(
                        "settings gap: expected {}, got {}",
                        working_pos + 1,
                        item.stream_pos
                    ));
                }
                let expected_parent = match working_last {
                    Some(h) => h,
                    None if working_head == 0 && working_pos == 0 => 0,
                    None => {
                        return ModelApplyOutcome::Conflict("missing settings anchor".into());
                    }
                };
                if item.parent_hash != expected_parent {
                    return ModelApplyOutcome::Diverged(format!(
                        "settings parent break at {}",
                        item.stream_pos
                    ));
                }
                working_pos = item.stream_pos;
                working_last = Some(item.hash);
                working_rep.note(item.stream_pos, item.hash);
                settings_all.push((item.stream_pos, item.hash));
                unattached.push((item.stream_pos, item.hash));
            }
            StreamItemKind::Data => {
                if item.seq <= working_head {
                    match working_rep.lookup(item.stream_pos) {
                        Some(h) if h == item.hash => continue,
                        Some(_) => {
                            return ModelApplyOutcome::Diverged(format!(
                                "dup data {} hash mismatch",
                                item.seq
                            ));
                        }
                        None => {
                            return ModelApplyOutcome::Conflict(format!(
                                "dup data {} (pos {}) lacks retained recordHash evidence",
                                item.seq, item.stream_pos
                            ));
                        }
                    }
                }
                if item.seq != working_head + 1 {
                    return ModelApplyOutcome::Conflict(format!(
                        "data seq gap: expected {}, got {}",
                        working_head + 1,
                        item.seq
                    ));
                }
                if item.stream_pos <= working_pos {
                    return ModelApplyOutcome::Conflict(format!(
                        "streamPos regression at seq {}",
                        item.seq
                    ));
                }
                let expected_parent = match working_last {
                    Some(h) => h,
                    None if working_head == 0 => 0,
                    None => return ModelApplyOutcome::Conflict("missing data anchor".into()),
                };
                if item.parent_hash != expected_parent {
                    return ModelApplyOutcome::Diverged(format!(
                        "data parent break at seq {}",
                        item.seq
                    ));
                }
                working_head = item.seq;
                working_pos = item.stream_pos;
                working_last = Some(item.hash);
                working_rep.note(item.stream_pos, item.hash);
                for (s_pos, s_hash) in unattached.drain(..) {
                    pending_settings.push(ModelPendingSettings {
                        stream_pos: s_pos,
                        hash: s_hash,
                        required_seq: Some(item.seq),
                    });
                }
                data.push(ModelPendingData {
                    seq: item.seq,
                    stream_pos: item.stream_pos,
                    hash: item.hash,
                });
            }
        }
    }

    if data.is_empty() {
        if settings_all.is_empty() {
            ModelApplyOutcome::AlreadyCoveredNoop
        } else {
            ModelApplyOutcome::SettingsOnly(settings_all)
        }
    } else {
        for (s_pos, s_hash) in unattached.drain(..) {
            pending_settings.push(ModelPendingSettings {
                stream_pos: s_pos,
                hash: s_hash,
                required_seq: None,
            });
        }
        ModelApplyOutcome::DataBatch(data, pending_settings)
    }
}

/// Pure model of `reconcile_open_replication` on crash/reopen with durable `wal_head`.
fn model_reopen(
    wal_head: u8,
    mut disk_rep: DiskReplication,
    ack_head: u8,
    ack_stream_pos: u8,
    cfg: RecoveryModelConfig,
) -> RecoveryModelState {
    // Independent exact upper bound on recovered cursor: before Step 6 clears `pending_batch`,
    // only positions up to the highest durable `DataCommit` in `pending_batch` (or the
    // previously durable `disk_rep.applied_stream_pos`) may be recovered.
    let mut expected_max_pos = disk_rep.applied_stream_pos;
    if let Some(pb) = disk_rep.pending_batch.take() {
        let mut recovered: Vec<(u8, u16)> = Vec::new();
        let all_data_durable = pb.data.iter().all(|d| d.seq <= wal_head);
        for d in pb.data {
            if d.seq <= wal_head {
                expected_max_pos = expected_max_pos.max(d.stream_pos);
                recovered.push((d.stream_pos, d.hash));
            }
        }
        if cfg.persist_settings_in_pending_batch {
            for s in pb.settings {
                let recover_it = s.required_seq.is_some_and(|req| req <= wal_head)
                    || (cfg.recover_trailing_settings_prematurely
                        && s.required_seq.is_none()
                        && all_data_durable);
                if recover_it {
                    recovered.push((s.stream_pos, s.hash));
                }
            }
        }
        recovered.sort_unstable_by_key(|(pos, _)| *pos);
        for (pos, hash) in recovered {
            disk_rep.note(pos, hash);
        }
    }
    let delivered_until = disk_rep.applied_stream_pos;
    RecoveryModelState {
        wal_head,
        mem_head: wal_head,
        mem_rep: disk_rep.clone(),
        disk_rep,
        poisoned: false,
        ack_head,
        ack_stream_pos,
        max_durable_stream_pos: expected_max_pos,
        delivered_until,
        in_flight: InFlight::Idle,
    }
}

/// Verify all safety invariants on a settled (reopened or idle) state and check that
/// redelivering the entire canonical stream from `0..len` succeeds cleanly.
fn check_recovery_invariants(
    state: &RecoveryModelState,
    stream: &[CanonicalItem],
    context: &str,
) -> Result<(), String> {
    // 1. Every acknowledged prefix must survive in durable/recovered state once idle.
    if state.in_flight == InFlight::Idle && !state.poisoned {
        if state.wal_head < state.ack_head {
            return Err(format!(
                "{context}: acknowledged data head {} lost (wal_head={})",
                state.ack_head, state.wal_head
            ));
        }
        if state.disk_rep.applied_stream_pos < state.ack_stream_pos {
            return Err(format!(
                "{context}: acknowledged stream_pos {} lost on disk (disk_pos={})",
                state.ack_stream_pos, state.disk_rep.applied_stream_pos
            ));
        }
        // 1b. Recovered cursor and retained hash set must NEVER exceed the durable bound
        //     (forbids premature recovery of trailing unacknowledged `SettingsUpdate`s).
        if state.mem_rep.applied_stream_pos > state.max_durable_stream_pos
            || state.disk_rep.applied_stream_pos > state.max_durable_stream_pos
        {
            return Err(format!(
                "{context}: cursor prematurely recovered past durable bound {} \
                 (mem_pos={}, disk_pos={})",
                state.max_durable_stream_pos,
                state.mem_rep.applied_stream_pos,
                state.disk_rep.applied_stream_pos
            ));
        }
        if let Some(&(max_pos, _)) = state.mem_rep.record_hashes.last()
            && max_pos > state.max_durable_stream_pos
        {
            return Err(format!(
                "{context}: retained record_hashes contains premature trailing pos {max_pos} \
                 above durable bound {}",
                state.max_durable_stream_pos
            ));
        }
    }

    // 2. Every retained recordHash matches the canonical upstream stream.
    for &(pos, hash) in &state.mem_rep.record_hashes {
        let Some(canon) = stream.get(usize::from(pos.saturating_sub(1))) else {
            return Err(format!("{context}: out-of-range stream_pos {pos}"));
        };
        if canon.hash != hash {
            return Err(format!(
                "{context}: hash mismatch at pos {pos}: stored {hash} != canonical {}",
                canon.hash
            ));
        }
    }

    // 3. No gaps in retained settings/data evidence up to applied_stream_pos.
    if state.in_flight == InFlight::Idle && !state.poisoned {
        for pos in 1..=state.mem_rep.applied_stream_pos {
            let expected = stream[usize::from(pos - 1)].hash;
            match state.mem_rep.lookup(pos) {
                Some(h) if h == expected => {}
                other => {
                    return Err(format!(
                        "{context}: missing or wrong recordHash at covered pos {pos} \
                         (applied_stream_pos={}, got {other:?}, expected {expected})",
                        state.mem_rep.applied_stream_pos
                    ));
                }
            }
        }
        // 4. Never advance stream_pos past a DataCommit whose seq is not durable in WAL.
        for item in stream {
            if item.kind == StreamItemKind::Data
                && item.stream_pos <= state.mem_rep.applied_stream_pos
                && item.seq > state.wal_head
            {
                return Err(format!(
                    "{context}: stream_pos {} advanced past unrecovered data commit seq {} (wal_head={})",
                    state.mem_rep.applied_stream_pos, item.seq, state.wal_head
                ));
            }
        }
        // 5. Full idempotent redelivery of the entire stream `0..len` must never Conflict/Diverge.
        match model_prepare_batch(state, stream) {
            ModelApplyOutcome::Conflict(msg) | ModelApplyOutcome::Diverged(msg) => {
                return Err(format!(
                    "{context}: full-stream redelivery failed after recovery: {msg}"
                ));
            }
            _ => {}
        }
    }
    Ok(())
}

#[derive(Debug)]
struct BfsStats {
    states: usize,
    transitions: usize,
}

fn explore_recovery_stream(
    pattern: &[StreamItemKind],
    cfg: RecoveryModelConfig,
) -> Result<BfsStats, String> {
    let stream = build_canonical_stream(pattern);
    let len = stream.len() as u8;
    let init = RecoveryModelState {
        wal_head: 0,
        mem_head: 0,
        mem_rep: DiskReplication::empty(),
        disk_rep: DiskReplication::empty(),
        poisoned: false,
        ack_head: 0,
        ack_stream_pos: 0,
        max_durable_stream_pos: 0,
        delivered_until: 0,
        in_flight: InFlight::Idle,
    };

    let mut visited: BTreeSet<Vec<u8>> = BTreeSet::new();
    let mut queue: VecDeque<(RecoveryModelState, Vec<String>)> = VecDeque::new();
    let encode = |s: &RecoveryModelState| format!("{s:?}").into_bytes();

    visited.insert(encode(&init));
    queue.push_back((init, Vec::new()));

    let mut transitions = 0usize;

    while let Some((st, trace)) = queue.pop_front() {
        check_recovery_invariants(&st, &stream, &trace.join(" -> "))?;

        let mut push = |next: RecoveryModelState, label: String| {
            transitions += 1;
            let key = encode(&next);
            if visited.insert(key) {
                let mut next_trace = trace.clone();
                next_trace.push(label);
                queue.push_back((next, next_trace));
            }
        };

        // Crash & reopen is always possible from any state; when SettingsPostRenamePreSync
        // is active, the filesystem may have persisted either pre-rename or post-rename!
        match &st.in_flight {
            InFlight::Idle => {
                if st.poisoned {
                    // Poisoned store must be reopened to recover.
                    let reopened = model_reopen(
                        st.wal_head,
                        st.disk_rep.clone(),
                        st.ack_head,
                        st.ack_stream_pos,
                        cfg,
                    );
                    push(reopened, "reopen(poisoned)".into());
                    continue;
                }
                // Reopen from clean idle state (verifies durability of acknowledged prefix).
                if st.ack_stream_pos > 0 {
                    let reopened = model_reopen(
                        st.wal_head,
                        st.disk_rep.clone(),
                        st.ack_head,
                        st.ack_stream_pos,
                        cfg,
                    );
                    push(reopened, "reopen(idle)".into());
                }
                // Deliver any contiguous batch starting at `0` (full retry) or `delivered_until`
                // (incremental advance) ending at any `end` in `start+1..=len`.
                let starts: Vec<u8> = if st.delivered_until > 0 && st.delivered_until < len {
                    vec![0, st.delivered_until]
                } else if st.delivered_until == len {
                    // Allow full redelivery at the end to verify idempotent duplicate check.
                    vec![0]
                } else {
                    vec![0]
                };
                for start in starts {
                    for end in (start + 1)..=len {
                        let batch = &stream[usize::from(start)..usize::from(end)];
                        match model_prepare_batch(&st, batch) {
                            ModelApplyOutcome::AlreadyCoveredNoop => {
                                // Acknowledged no-op retry (e.g. duplicate settings batch).
                                let mut next = st.clone();
                                let batch_last_pos = batch.last().unwrap().stream_pos;
                                let batch_last_seq = batch
                                    .iter()
                                    .filter(|i| i.kind == StreamItemKind::Data)
                                    .map(|i| i.seq)
                                    .max()
                                    .unwrap_or(0);
                                next.ack_stream_pos = next.ack_stream_pos.max(batch_last_pos);
                                next.ack_head = next.ack_head.max(batch_last_seq);
                                next.delivered_until = next.delivered_until.max(end);
                                push(next, format!("ack_dup({start}..{end})"));
                            }
                            ModelApplyOutcome::SettingsOnly(updates) => {
                                let mut next = st.clone();
                                if !cfg.stage_settings_before_rename {
                                    // Buggy pre-fix behavior: mutates mem_rep before disk write!
                                    for &(pos, hash) in &updates {
                                        next.mem_rep.note(pos, hash);
                                    }
                                }
                                next.in_flight = InFlight::SettingsPreRename {
                                    updates,
                                    batch_end_idx: end,
                                };
                                push(next, format!("begin_settings({start}..{end})"));
                            }
                            ModelApplyOutcome::DataBatch(data, settings) => {
                                let mut next = st.clone();
                                let pb = ModelPendingBatch {
                                    data: data.clone(),
                                    settings: if cfg.persist_settings_in_pending_batch {
                                        settings.clone()
                                    } else {
                                        Vec::new()
                                    },
                                };
                                next.disk_rep.pending_batch = Some(pb.clone());
                                next.mem_rep.pending_batch = Some(pb);
                                next.in_flight = InFlight::DataAfterPendingBatch {
                                    data,
                                    settings,
                                    batch_end_idx: end,
                                };
                                push(next, format!("pending_batch({start}..{end})"));
                            }
                            ModelApplyOutcome::Conflict(msg) => {
                                return Err(format!(
                                    "{} -> deliver({start}..{end}): unexpected Conflict: {msg}",
                                    trace.join(" -> ")
                                ));
                            }
                            ModelApplyOutcome::Diverged(msg) => {
                                return Err(format!(
                                    "{} -> deliver({start}..{end}): unexpected Diverged: {msg}",
                                    trace.join(" -> ")
                                ));
                            }
                        }
                    }
                }
            }
            InFlight::SettingsPreRename {
                updates,
                batch_end_idx,
            } => {
                // Outcome A: Fail before atomic rename (writer stays usable).
                let mut failed = st.clone();
                failed.in_flight = InFlight::Idle;
                push(failed, "settings_fail_before_rename".into());

                // Outcome B: Atomic rename succeeds (now pre-dir-sync).
                let mut renamed = st.clone();
                let disk_before = st.disk_rep.clone();
                for &(pos, hash) in updates {
                    renamed.disk_rep.note(pos, hash);
                }
                renamed.in_flight = InFlight::SettingsPostRenamePreSync {
                    updates: updates.clone(),
                    disk_before,
                    batch_end_idx: *batch_end_idx,
                };
                push(renamed, "settings_renamed".into());
            }
            InFlight::SettingsPostRenamePreSync {
                updates,
                disk_before,
                batch_end_idx,
            } => {
                // Outcome A: sync_dir fails -> writer poisoned; on reopen disk may have
                // pre-rename or post-rename file.
                let mut sync_err_new = st.clone();
                sync_err_new.poisoned = true;
                sync_err_new.in_flight = InFlight::Idle;
                push(sync_err_new, "settings_sync_dir_fail(post_rename)".into());

                let mut sync_err_old = st.clone();
                sync_err_old.disk_rep = disk_before.clone();
                sync_err_old.poisoned = true;
                sync_err_old.in_flight = InFlight::Idle;
                push(sync_err_old, "settings_sync_dir_fail(pre_rename)".into());

                // Outcome B: sync_dir succeeds -> commit in-memory and acknowledge!
                let mut ok = st.clone();
                for &(pos, hash) in updates {
                    ok.mem_rep.note(pos, hash);
                }
                ok.ack_stream_pos = ok.ack_stream_pos.max(ok.mem_rep.applied_stream_pos);
                ok.max_durable_stream_pos = ok
                    .max_durable_stream_pos
                    .max(ok.disk_rep.applied_stream_pos);
                ok.delivered_until = ok.delivered_until.max(*batch_end_idx);
                ok.in_flight = InFlight::Idle;
                push(ok, "settings_ack".into());
            }
            InFlight::DataAfterPendingBatch {
                data,
                settings,
                batch_end_idx,
            } => {
                // Crash at EVERY partial WAL prefix `0..=data.len()`.
                for durable_count in 0..=data.len() {
                    let recovered_head = if durable_count == 0 {
                        st.wal_head
                    } else {
                        data[durable_count - 1].seq
                    };
                    let reopened = model_reopen(
                        recovered_head,
                        st.disk_rep.clone(),
                        st.ack_head,
                        st.ack_stream_pos,
                        cfg,
                    );
                    push(
                        reopened,
                        format!("crash_wal_prefix({durable_count}/{})", data.len()),
                    );
                }
                // Normal progress: full WAL fsync succeeds.
                let mut synced = st.clone();
                synced.wal_head = data.last().unwrap().seq;
                synced.in_flight = InFlight::DataAfterWalSync {
                    data: data.clone(),
                    settings: settings.clone(),
                    batch_end_idx: *batch_end_idx,
                };
                push(synced, "wal_synced".into());
            }
            InFlight::DataAfterWalSync {
                data,
                settings,
                batch_end_idx,
            } => {
                // Crash right after WAL sync, before Step 6 clears pending_batch.
                let reopened = model_reopen(
                    st.wal_head,
                    st.disk_rep.clone(),
                    st.ack_head,
                    st.ack_stream_pos,
                    cfg,
                );
                push(reopened, "crash_after_wal_before_clear".into());

                // Normal progress: Step 5 & Step 6 persist all hashes, clear pending_batch, ack.
                let mut done = st.clone();
                let mut ordered: Vec<(u8, u16)> = Vec::new();
                for d in data {
                    ordered.push((d.stream_pos, d.hash));
                }
                for s in settings {
                    ordered.push((s.stream_pos, s.hash));
                }
                ordered.sort_unstable_by_key(|(pos, _)| *pos);
                for (pos, hash) in ordered {
                    done.mem_rep.note(pos, hash);
                    done.disk_rep.note(pos, hash);
                }
                done.mem_rep.pending_batch = None;
                done.disk_rep.pending_batch = None;
                done.mem_head = done.wal_head;
                done.ack_head = done.ack_head.max(done.wal_head);
                done.ack_stream_pos = done.ack_stream_pos.max(done.disk_rep.applied_stream_pos);
                done.max_durable_stream_pos = done
                    .max_durable_stream_pos
                    .max(done.disk_rep.applied_stream_pos);
                done.delivered_until = done.delivered_until.max(*batch_end_idx);
                done.in_flight = InFlight::Idle;
                push(done, "batch_ack".into());
            }
        }
    }

    Ok(BfsStats {
        states: visited.len(),
        transitions,
    })
}

#[test]
fn model_check_replication_mixed_settings_data_recovery_exhaustive_bfs() {
    let fixed_cfg = RecoveryModelConfig {
        persist_settings_in_pending_batch: true,
        stage_settings_before_rename: true,
        recover_trailing_settings_prematurely: false,
    };

    let mut total_states = 0usize;
    let mut total_transitions = 0usize;
    let mut patterns_checked = 0usize;

    // Enumerate EVERY Settings/Data stream pattern of lengths 1..=4 (2 + 4 + 8 + 16 = 30 streams).
    for len in 1..=4usize {
        for mask in 0..(1usize << len) {
            let pattern: Vec<StreamItemKind> = (0..len)
                .map(|bit| {
                    if (mask >> bit) & 1 == 0 {
                        StreamItemKind::Settings
                    } else {
                        StreamItemKind::Data
                    }
                })
                .collect();
            let stats = explore_recovery_stream(&pattern, fixed_cfg)
                .unwrap_or_else(|e| panic!("invariant failed on pattern {pattern:?}: {e}"));
            total_states += stats.states;
            total_transitions += stats.transitions;
            patterns_checked += 1;
        }
    }

    assert_eq!(patterns_checked, 30);
    assert!(
        total_states > 1_000,
        "expected substantial reachable state space, explored {total_states}"
    );
    eprintln!(
        "[model_check_replication] mixed settings/data BFS: {patterns_checked} stream patterns, \
         {total_states} unique states, {total_transitions} transitions verified"
    );

    // Negative control 1 (A6a): omitting settings from pending_batch MUST fail on [Settings, Data].
    let buggy_a6a = RecoveryModelConfig {
        persist_settings_in_pending_batch: false,
        stage_settings_before_rename: true,
        recover_trailing_settings_prematurely: false,
    };
    let err_a6a =
        explore_recovery_stream(&[StreamItemKind::Settings, StreamItemKind::Data], buggy_a6a)
            .expect_err("buggy A6a model must discover counterexample on [Settings, Data]");
    assert!(
        err_a6a.contains("missing or wrong recordHash")
            || err_a6a.contains("lacks retained recordHash evidence"),
        "unexpected A6a counterexample: {err_a6a}"
    );

    // Negative control 2 (Additional Finding #2): mutating mem_rep before settings rename MUST
    // fail on [Settings] when fail-before-rename is followed by retry + reopen.
    let buggy_settings_persist = RecoveryModelConfig {
        persist_settings_in_pending_batch: true,
        stage_settings_before_rename: false,
        recover_trailing_settings_prematurely: false,
    };
    let err_persist = explore_recovery_stream(&[StreamItemKind::Settings], buggy_settings_persist)
        .expect_err("buggy settings-persist model must discover durability loss counterexample");
    assert!(
        (err_persist.contains("acknowledged stream_pos") && err_persist.contains("lost"))
            || err_persist.contains("past durable bound"),
        "unexpected settings-persist counterexample: {err_persist}"
    );

    // Negative control 3 (P2-3): prematurely recovering trailing `required_seq == None` settings
    // on `[Data@1, Settings@2]` MUST be caught by the exact pre-redelivery bound invariant!
    let buggy_trailing = RecoveryModelConfig {
        persist_settings_in_pending_batch: true,
        stage_settings_before_rename: true,
        recover_trailing_settings_prematurely: true,
    };
    let err_trailing = explore_recovery_stream(
        &[StreamItemKind::Data, StreamItemKind::Settings],
        buggy_trailing,
    )
    .expect_err("premature trailing-settings recovery must be caught on [Data, Settings]");
    assert!(
        err_trailing.contains("prematurely recovered past durable bound"),
        "unexpected trailing-settings counterexample: {err_trailing}"
    );
}

// ============================================================================
// Part 2: Deterministic BFS Model — Lineage, Multi-Hop Promotion & F06 Digests
// ============================================================================

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
struct ModelLineageEntry {
    id: u8,
    end: u8,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
struct LineageNode {
    dataset_id: u8,
    lineage: Vec<ModelLineageEntry>,
    head: u8,
    /// Snapshot's embedded dataset_id (models `Snapshot.dataset_id` for `holds_state`).
    snapshot_dataset_id: u8,
    /// Quota registry's active store UUID.
    quota_registered_id: u8,
    /// Per-commit `(origin_id, f06_digest)` stored in annotations.
    digests: Vec<(u8, u32)>,
}

fn model_origin(dataset_id: u8, lineage: &[ModelLineageEntry], seq: u8) -> u8 {
    lineage
        .iter()
        .find(|e| seq <= e.end)
        .map_or(dataset_id, |e| e.id)
}

fn model_f06_digest(origin_id: u8, seq: u8, parent_digest: u32) -> u32 {
    parent_digest
        .wrapping_mul(16_777_619)
        .wrapping_add(u32::from(origin_id) * 65_537)
        .wrapping_add(u32::from(seq) * 257)
        ^ 0x5A5A_1234
}

fn model_validate_lineage_adoption(
    new_id: u8,
    new_lineage: &[ModelLineageEntry],
    old_id: u8,
    old_lineage: &[ModelLineageEntry],
    head: u8,
) -> Result<(), &'static str> {
    let mut seen = BTreeSet::new();
    let mut prev_end: Option<u8> = None;
    for e in new_lineage {
        if e.id == new_id {
            return Err("new_id-in-lineage");
        }
        if !seen.insert(e.id) {
            return Err("duplicate-id");
        }
        if let Some(prev) = prev_end
            && e.end < prev
        {
            return Err("decreasing-end");
        }
        prev_end = Some(e.end);
    }
    if new_id == old_id {
        if new_lineage != old_lineage {
            return Err("same-id-lineage-mismatch");
        }
        return Ok(());
    }
    let Some(pos) = new_lineage.iter().position(|e| e.id == old_id) else {
        return Err("missing-old-id");
    };
    if head > new_lineage[pos].end {
        return Err("ancestor-lost");
    }
    if pos != old_lineage.len() || &new_lineage[..old_lineage.len()] != old_lineage {
        return Err("prefix-not-preserved");
    }
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
struct LineageWorldState {
    primary: LineageNode,
    follower: LineageNode,
    next_id: u8,
    promotions: u8,
}

#[test]
fn model_check_lineage_promotion_same_head_and_f06_digests_bfs() {
    let init_node = LineageNode {
        dataset_id: 1,
        lineage: Vec::new(),
        head: 0,
        snapshot_dataset_id: 1,
        quota_registered_id: 1,
        digests: Vec::new(),
    };
    let init = LineageWorldState {
        primary: init_node.clone(),
        follower: init_node,
        next_id: 2,
        promotions: 0,
    };

    let mut visited: BTreeSet<LineageWorldState> = BTreeSet::new();
    let mut queue: VecDeque<LineageWorldState> = VecDeque::new();
    visited.insert(init.clone());
    queue.push_back(init);

    let mut transitions = 0usize;
    let mut same_head_double_promotions = 0usize;
    let mut pre_fork_digest_verifications = 0usize;
    let mut rejected_malformed_adoptions = 0usize;

    while let Some(st) = queue.pop_front() {
        // Invariant 1: Snapshot & quota identity coherence (`holds_state` + quota key).
        assert_eq!(st.primary.snapshot_dataset_id, st.primary.dataset_id);
        assert_eq!(st.primary.quota_registered_id, st.primary.dataset_id);
        assert_eq!(st.follower.snapshot_dataset_id, st.follower.dataset_id);
        assert_eq!(st.follower.quota_registered_id, st.follower.dataset_id);

        // Invariant 2: Every committed seq on follower agrees with primary on origin & F06 digest.
        assert!(st.follower.head <= st.primary.head);
        for seq in 1..=st.follower.head {
            let idx = usize::from(seq - 1);
            assert_eq!(
                st.follower.digests[idx], st.primary.digests[idx],
                "digest/origin mismatch at seq {seq}"
            );
            assert_eq!(
                model_origin(st.follower.dataset_id, &st.follower.lineage, seq),
                st.primary.digests[idx].0,
                "follower origin lookup diverged at seq {seq}"
            );
        }

        // Invariant 3: Adversarial malformed lineage proposals are ALWAYS rejected.
        if !st.follower.lineage.is_empty() {
            // Drop first ancestor while covering current id (A6c counterexample).
            let truncated = vec![ModelLineageEntry {
                id: st.follower.dataset_id,
                end: st.follower.head + 1,
            }];
            assert!(
                model_validate_lineage_adoption(
                    99,
                    &truncated,
                    st.follower.dataset_id,
                    &st.follower.lineage,
                    st.follower.head,
                )
                .is_err()
            );
            rejected_malformed_adoptions += 1;
        }
        // Duplicate ID proposal.
        let dup = vec![
            ModelLineageEntry {
                id: st.follower.dataset_id,
                end: st.follower.head,
            },
            ModelLineageEntry {
                id: st.follower.dataset_id,
                end: st.follower.head + 1,
            },
        ];
        assert!(
            model_validate_lineage_adoption(
                98,
                &dup,
                st.follower.dataset_id,
                &st.follower.lineage,
                st.follower.head,
            )
            .is_err()
        );
        // Decreasing end sequence proposal.
        if st.follower.head >= 1 {
            let dec = vec![
                ModelLineageEntry {
                    id: st.follower.dataset_id,
                    end: st.follower.head + 1,
                },
                ModelLineageEntry {
                    id: 97,
                    end: st.follower.head,
                },
            ];
            assert!(
                model_validate_lineage_adoption(
                    96,
                    &dec,
                    st.follower.dataset_id,
                    &st.follower.lineage,
                    st.follower.head,
                )
                .is_err()
            );
        }

        let mut push = |next: LineageWorldState| {
            transitions += 1;
            if visited.insert(next.clone()) {
                queue.push_back(next);
            }
        };

        // Transition 1: Primary commits a new quad (up to head 4).
        if st.primary.head < 4 {
            let mut next = st.clone();
            let new_seq = next.primary.head + 1;
            let parent = next.primary.digests.last().map_or(0, |&(_, d)| d);
            let digest = model_f06_digest(next.primary.dataset_id, new_seq, parent);
            next.primary.head = new_seq;
            next.primary.digests.push((next.primary.dataset_id, digest));
            // Successor snapshot preserves dataset_id from current snapshot.
            let _ = next.primary.snapshot_dataset_id;
            push(next);
        }

        // Transition 2: Primary promotes (up to 3 promotions, including consecutive at same head!).
        if st.promotions < 3 {
            let mut next = st.clone();
            let old_id = next.primary.dataset_id;
            let new_id = next.next_id;
            if next
                .primary
                .lineage
                .last()
                .is_some_and(|last| last.end == next.primary.head)
            {
                same_head_double_promotions += 1;
            }
            next.primary.lineage.push(ModelLineageEntry {
                id: old_id,
                end: next.primary.head,
            });
            next.primary.dataset_id = new_id;
            next.primary.snapshot_dataset_id = new_id;
            next.primary.quota_registered_id = new_id;
            next.next_id += 1;
            next.promotions += 1;
            push(next);
        }

        // Transition 3: Follower adopts primary's lineage if behind or at fork.
        if st.follower.dataset_id != st.primary.dataset_id {
            model_validate_lineage_adoption(
                st.primary.dataset_id,
                &st.primary.lineage,
                st.follower.dataset_id,
                &st.follower.lineage,
                st.follower.head,
            )
            .expect("valid lineage chain must always be accepted");
            let mut next = st.clone();
            next.follower.dataset_id = st.primary.dataset_id;
            next.follower.lineage = st.primary.lineage.clone();
            next.follower.snapshot_dataset_id = st.primary.dataset_id;
            next.follower.quota_registered_id = st.primary.dataset_id;
            push(next);
        }

        // Transition 4: Follower catches up one commit once on matching dataset_id.
        if st.follower.dataset_id == st.primary.dataset_id && st.follower.head < st.primary.head {
            let next_seq = st.follower.head + 1;
            let expected_origin =
                model_origin(st.follower.dataset_id, &st.follower.lineage, next_seq);
            let (primary_origin, primary_digest) = st.primary.digests[usize::from(next_seq - 1)];
            assert_eq!(
                expected_origin, primary_origin,
                "origin lookup mismatch during catch-up at seq {next_seq}"
            );
            let parent = st.follower.digests.last().map_or(0, |&(_, d)| d);
            let computed = model_f06_digest(expected_origin, next_seq, parent);
            assert_eq!(
                computed, primary_digest,
                "F06 digest mismatch at seq {next_seq} (A1 regression)"
            );
            if expected_origin != st.follower.dataset_id {
                pre_fork_digest_verifications += 1;
            }
            let mut next = st.clone();
            next.follower.head = next_seq;
            next.follower.digests.push((expected_origin, computed));
            push(next);
        }
    }

    assert!(same_head_double_promotions > 0);
    assert!(pre_fork_digest_verifications > 0);
    assert!(rejected_malformed_adoptions > 0);
    eprintln!(
        "[model_check_replication] lineage/promotion BFS: {} states, {} transitions, \
         {} same-head double promotions, {} pre-fork F06 checks",
        visited.len(),
        transitions,
        same_head_double_promotions,
        pre_fork_digest_verifications
    );
}

// ============================================================================
// Part 3: Deterministic BFS Model — Follower Pause / Resume / Reseed / Divergence
// ============================================================================

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum ModelFollowerState {
    CatchingUp,
    Following,
    Paused,
    Diverged,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum ApplyPhase {
    /// No blocking apply holds `work_lock`.
    Idle,
    /// Blocking `apply-batch` admitted before pause/stop, holding `work_lock`.
    Admitted,
    /// Buggy negative control only: blocking apply returned `Diverged` and released
    /// `work_lock`, but the async task has not yet polled and latched `Diverged`!
    DivergedAfterPermitDrop,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum PauseResp {
    Paused,
    Diverged,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum PausePhase {
    None,
    /// `admin::pause` set `paused = true` under `stopped`, captured `pre_drain_resp`,
    /// and is awaiting `work_lock`.
    DrainingWorkLock {
        pre_drain_resp: PauseResp,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum ReseedPhase {
    None,
    /// Downloading capture while old handle is still registered and active.
    Downloading,
    /// `stop_follower_and_drain` removed handle and set `stopped = true`; awaiting `work_lock`.
    StoppedDraining,
    /// Drained old handle, sampled `(was_paused, prev_state, prev_diverged)`, swapping dataset.
    Swapping {
        was_paused: bool,
        prev_state: ModelFollowerState,
        prev_diverged: bool,
    },
}

#[derive(Clone, Copy, Debug)]
struct AdminModelConfig {
    sticky_divergence: bool,
    /// True = production fix (`latch_if_diverged` runs inside `spawn_blocking` BEFORE
    /// `work_lock` drops); false = negative control where `Diverged` is latched only after
    /// `work_lock` releases, allowing `pause` + immediate `resume` to miss divergence.
    latch_divergence_under_work_lock: bool,
    /// True = `admin::pause` re-checks `fh.is_diverged()` after draining `work_lock` before
    /// computing its HTTP response; false = negative control returning stale `pre_drain_resp`.
    recheck_diverged_after_pause_drain: bool,
    /// True = `run_follower` re-checks `fh.paused` under each chunk's `work_lock` permit
    /// before admitting chunk 2 of a 2-envelope `apply_batch = 1` response; false = negative
    /// control checking `paused` only before decoding the HTTP response.
    recheck_paused_under_work_lock: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
struct AdminLifecycleState {
    registered: bool,
    stopped: bool,
    state: ModelFollowerState,
    paused: bool,
    /// Sticky divergence latch independent of `paused`.
    diverged: bool,
    /// Remaining envelopes decoded from one `apply_batch = 1` response (0, 1, or 2).
    decoded_remaining: u8,
    apply: ApplyPhase,
    pause_op: PausePhase,
    /// HTTP response returned by the most recent acknowledged `POST /pause`, tracked
    /// separately from `state` so missing post-drain rechecks are caught even when `state`
    /// already flipped to `Diverged`.
    last_pause_resp: Option<PauseResp>,
    /// True if a chunk was admitted while `paused && pause_op == None` (after pause ack).
    mutated_after_pause_ack: bool,
    reseed: ReseedPhase,
    /// Tracks whether the last acknowledged pause/resume was `Some(true)` (paused) or
    /// `Some(false)` (resumed), cleared only when another admin op acknowledges.
    last_ack_pause: Option<bool>,
    /// True once divergence occurred in an apply/loop and no successful reseed has cleared it.
    must_stay_diverged: bool,
}

#[derive(Debug)]
struct AdminBfsStats {
    states: usize,
    transitions: usize,
    diverged_during_pause_drain: usize,
    diverged_during_reseed_drain: usize,
    mid_batch_pause_skips: usize,
}

fn explore_admin_lifecycle(cfg: AdminModelConfig) -> Result<AdminBfsStats, String> {
    let init = AdminLifecycleState {
        registered: true,
        stopped: false,
        state: ModelFollowerState::Following,
        paused: false,
        diverged: false,
        decoded_remaining: 0,
        apply: ApplyPhase::Idle,
        pause_op: PausePhase::None,
        last_pause_resp: None,
        mutated_after_pause_ack: false,
        reseed: ReseedPhase::None,
        last_ack_pause: None,
        must_stay_diverged: false,
    };

    let mut visited: BTreeSet<AdminLifecycleState> = BTreeSet::new();
    let mut queue: VecDeque<(AdminLifecycleState, Vec<&'static str>)> = VecDeque::new();
    visited.insert(init.clone());
    queue.push_back((init, Vec::new()));

    let mut transitions = 0usize;
    let mut diverged_during_pause_drain = 0usize;
    let mut diverged_during_reseed_drain = 0usize;
    let mut mid_batch_pause_skips = 0usize;

    while let Some((st, trace)) = queue.pop_front() {
        // Invariant 1: Sticky divergence can NEVER be cleared without a successful reseed,
        // and once quiesced (`apply == Idle`) the handle must reflect divergence.
        if st.must_stay_diverged && st.registered && st.apply == ApplyPhase::Idle {
            let effectively_diverged = st.diverged || st.state == ModelFollowerState::Diverged;
            if !effectively_diverged {
                return Err(format!(
                    "{}: divergence latch was lost without successful reseed (state={:?}, paused={})",
                    trace.join(" -> "),
                    st.state,
                    st.paused
                ));
            }
        }
        if st.must_stay_diverged
            && st.registered
            && matches!(
                st.state,
                ModelFollowerState::CatchingUp | ModelFollowerState::Following
            )
            && st.apply != ApplyPhase::DivergedAfterPermitDrop
        {
            return Err(format!(
                "{}: diverged follower entered active state {:?} without reseed",
                trace.join(" -> "),
                st.state
            ));
        }

        // Invariant 2: When reseed and pause are settled, a follower is always registered and
        // reflects the last acknowledged pause/resume intent.
        if st.reseed == ReseedPhase::None && st.pause_op == PausePhase::None {
            if !st.registered {
                return Err(format!(
                    "{}: follower unregistered after reseed settled",
                    trace.join(" -> ")
                ));
            }
            if let Some(want_paused) = st.last_ack_pause {
                if st.paused != want_paused {
                    return Err(format!(
                        "{}: acknowledged pause={want_paused} lost (paused={}, state={:?})",
                        trace.join(" -> "),
                        st.paused,
                        st.state
                    ));
                }
                if !want_paused && st.state == ModelFollowerState::Paused {
                    return Err(format!(
                        "{}: resumed follower left in stale Paused state",
                        trace.join(" -> ")
                    ));
                }
            }
        }

        // Invariant 3: An acknowledged `POST /pause` returning `"paused"` must NEVER coexist
        // with an active divergence (either discovered during drain or arriving afterward).
        if st.pause_op == PausePhase::None
            && st.last_pause_resp == Some(PauseResp::Paused)
            && st.must_stay_diverged
        {
            return Err(format!(
                "{}: pause acknowledged Paused despite divergence (state={:?}, diverged={})",
                trace.join(" -> "),
                st.state,
                st.diverged
            ));
        }

        // Invariant 4: No later chunk from an already-decoded multi-envelope response may be
        // admitted/applied after `POST /pause` has acknowledged.
        if st.mutated_after_pause_ack {
            return Err(format!(
                "{}: later chunk from decoded response admitted after pause acknowledged",
                trace.join(" -> ")
            ));
        }

        let mut push = |next: AdminLifecycleState, step: &'static str| {
            transitions += 1;
            if visited.insert(next.clone()) {
                let mut next_trace = trace.clone();
                next_trace.push(step);
                queue.push_back((next, next_trace));
            }
        };

        // Action 1a: Follower passes pre-decode `if stopped || paused` check and decodes a
        // 2-envelope `apply_batch = 1` response (`decoded_remaining = 2`).
        if st.registered
            && !st.stopped
            && !st.paused
            && !st.diverged
            && st.state != ModelFollowerState::Diverged
            && st.apply == ApplyPhase::Idle
            && st.decoded_remaining == 0
        {
            let mut next = st.clone();
            next.decoded_remaining = 2;
            push(next, "fetch_2chunk_response");
        }

        // Action 1b: Follower acquires `work_lock` for the next decoded chunk (`apply_batch = 1`).
        // With `recheck_paused_under_work_lock`, seeing `paused == true` under the permit drops
        // remaining unapplied envelopes for the next poll after resume without mutating.
        if st.registered
            && !st.stopped
            && !st.diverged
            && st.state != ModelFollowerState::Diverged
            && st.apply == ApplyPhase::Idle
            && st.decoded_remaining > 0
        {
            if cfg.recheck_paused_under_work_lock && st.paused {
                mid_batch_pause_skips += 1;
                let mut next = st.clone();
                next.decoded_remaining = 0;
                push(next, "apply_skip_paused");
            } else {
                let mut next = st.clone();
                next.decoded_remaining -= 1;
                next.apply = ApplyPhase::Admitted;
                if st.paused && st.pause_op == PausePhase::None {
                    next.mutated_after_pause_ack = true;
                }
                push(next, "apply_admit");
            }
        }

        // Action 1c: An ALREADY-ADMITTED `apply-batch` completes even if `admin_pause` set
        // `paused = true` OR `reseed` entered `StoppedDraining` in the meantime!
        if st.apply == ApplyPhase::Admitted {
            // Outcome A: apply succeeds (remaining decoded chunk stays pending if any).
            let mut ok = st.clone();
            ok.apply = ApplyPhase::Idle;
            push(ok, "apply_complete_ok");

            // Outcome B: apply discovers divergence (breaks out of envelope loop).
            if matches!(st.pause_op, PausePhase::DrainingWorkLock { .. }) {
                diverged_during_pause_drain += 1;
            }
            if st.reseed == ReseedPhase::StoppedDraining {
                diverged_during_reseed_drain += 1;
            }
            if cfg.latch_divergence_under_work_lock {
                let mut div = st.clone();
                div.apply = ApplyPhase::Idle;
                div.decoded_remaining = 0;
                div.state = ModelFollowerState::Diverged;
                div.diverged = cfg.sticky_divergence;
                div.must_stay_diverged = true;
                push(div, "apply_complete_diverged");
            } else {
                // Buggy negative control: work_lock drops before async task latches Diverged.
                let mut div = st.clone();
                div.apply = ApplyPhase::DivergedAfterPermitDrop;
                div.decoded_remaining = 0;
                div.must_stay_diverged = true;
                push(div, "apply_diverged_permit_dropped_unlatched");
            }
        }

        // Action 1d (negative-control only): async follower eventually polls unlatched Diverged
        // if not already aborted by reseed.
        if st.apply == ApplyPhase::DivergedAfterPermitDrop && !st.stopped {
            let mut next = st.clone();
            next.apply = ApplyPhase::Idle;
            next.state = ModelFollowerState::Diverged;
            next.diverged = cfg.sticky_divergence;
            push(next, "async_latch_diverged");
        }

        // Action 2: Background follower loop tick while running (not stopped, no in-flight apply,
        // no pending mid-batch chunk).
        if st.registered && !st.stopped && st.apply == ApplyPhase::Idle && st.decoded_remaining == 0
        {
            let mut next = st.clone();
            if next.diverged || next.state == ModelFollowerState::Diverged {
                next.state = ModelFollowerState::Diverged;
            } else if next.paused {
                next.state = ModelFollowerState::Paused;
            } else if next.state == ModelFollowerState::CatchingUp {
                next.state = ModelFollowerState::Following;
            }
            push(next, "follower_tick");
        }

        // Action 3a: Operator initiates `POST /pause` under `fh.stopped`, captures pre-drain
        // response, then waits on `work_lock`.
        if st.registered && !st.stopped && st.pause_op == PausePhase::None {
            let mut next = st.clone();
            next.paused = true;
            let pre_drain_resp = if cfg.sticky_divergence
                && (next.diverged || next.state == ModelFollowerState::Diverged)
            {
                next.state = ModelFollowerState::Diverged;
                PauseResp::Diverged
            } else {
                next.state = ModelFollowerState::Paused;
                PauseResp::Paused
            };
            next.last_ack_pause = Some(true);
            next.pause_op = PausePhase::DrainingWorkLock { pre_drain_resp };
            push(next, "admin_pause_enter");
        }

        // Action 3b: `POST /pause` acquires `work_lock` once `apply != Admitted` and returns its
        // HTTP response (`state` rechecked against `fh.is_diverged()` after draining).
        if let PausePhase::DrainingWorkLock { pre_drain_resp } = st.pause_op
            && st.apply != ApplyPhase::Admitted
        {
            let mut next = st.clone();
            next.pause_op = PausePhase::None;
            let resp = if cfg.recheck_diverged_after_pause_drain && next.diverged {
                PauseResp::Diverged
            } else {
                pre_drain_resp
            };
            next.last_pause_resp = Some(resp);
            push(next, "admin_pause_ack");
        }

        // Action 4: Operator calls `POST /resume` (linearizes under `fh.stopped`; only allowed
        // once any prior pause call is not mid-drain, modeling external resume after pause ack).
        if st.registered && !st.stopped && st.pause_op == PausePhase::None {
            let is_div =
                (cfg.sticky_divergence && st.diverged) || st.state == ModelFollowerState::Diverged;
            if !is_div {
                let mut next = st.clone();
                next.paused = false;
                next.state = ModelFollowerState::CatchingUp;
                next.last_ack_pause = Some(false);
                next.last_pause_resp = None;
                if next.must_stay_diverged {
                    return Err(format!(
                        "{} -> admin_resume: external resume succeeded after divergence was detected!",
                        trace.join(" -> ")
                    ));
                }
                push(next, "admin_resume");
            }
        }

        // Action 5: Split reseed state machine (`Downloading -> StoppedDraining -> Swapping`).
        match st.reseed {
            ReseedPhase::None if st.registered => {
                let mut next = st.clone();
                next.reseed = ReseedPhase::Downloading;
                push(next, "reseed_start_download");
            }
            ReseedPhase::Downloading => {
                // Step 1 of `stop_follower_and_drain`: remove handle, abort async loop
                // (dropping any unapplied decoded chunks), set `stopped = true`, await `work_lock`.
                let mut next = st.clone();
                next.registered = false;
                next.stopped = true;
                next.decoded_remaining = 0;
                next.reseed = ReseedPhase::StoppedDraining;
                push(next, "reseed_stop");
            }
            ReseedPhase::StoppedDraining if st.apply != ApplyPhase::Admitted => {
                // Step 2 of `stop_follower_and_drain`: `work_lock` drained! Sample final
                // `(was_paused, prev_state, prev_diverged)` under `stopped = true`.
                let mut next = st.clone();
                // Aborting the async task drops any unlatched post-permit-drop result!
                next.apply = ApplyPhase::Idle;
                next.reseed = ReseedPhase::Swapping {
                    was_paused: st.paused,
                    prev_state: st.state,
                    prev_diverged: st.diverged || st.state == ModelFollowerState::Diverged,
                };
                push(next, "reseed_drain_and_sample");
            }
            ReseedPhase::Swapping {
                was_paused,
                prev_state,
                prev_diverged,
            } => {
                // Outcome A: Swap SUCCEEDS -> clears divergence, preserves `was_paused`.
                let mut ok = st.clone();
                ok.registered = true;
                ok.stopped = false;
                ok.paused = was_paused;
                ok.diverged = false;
                ok.must_stay_diverged = false;
                ok.decoded_remaining = 0;
                ok.pause_op = PausePhase::None;
                ok.last_pause_resp = None;
                ok.state = if was_paused {
                    ModelFollowerState::Paused
                } else {
                    ModelFollowerState::Following
                };
                ok.reseed = ReseedPhase::None;
                push(ok, "reseed_swap_ok");

                // Outcome B: Swap FAILS -> preserves sticky divergence AND `was_paused`,
                // normalizing stale `Paused` state when `!was_paused`.
                let mut fail = st.clone();
                fail.registered = true;
                fail.stopped = false;
                fail.paused = was_paused;
                fail.decoded_remaining = 0;
                fail.pause_op = PausePhase::None;
                fail.diverged = cfg.sticky_divergence && prev_diverged;
                fail.state = if cfg.sticky_divergence && prev_diverged {
                    ModelFollowerState::Diverged
                } else if was_paused {
                    ModelFollowerState::Paused
                } else if prev_state == ModelFollowerState::Paused {
                    ModelFollowerState::CatchingUp
                } else {
                    prev_state
                };
                fail.reseed = ReseedPhase::None;
                push(fail, "reseed_swap_fail");
            }
            ReseedPhase::None | ReseedPhase::StoppedDraining => {}
        }
    }

    Ok(AdminBfsStats {
        states: visited.len(),
        transitions,
        diverged_during_pause_drain,
        diverged_during_reseed_drain,
        mid_batch_pause_skips,
    })
}

#[test]
fn model_check_follower_pause_resume_reseed_and_sticky_divergence_bfs() {
    let fixed_cfg = AdminModelConfig {
        sticky_divergence: true,
        latch_divergence_under_work_lock: true,
        recheck_diverged_after_pause_drain: true,
        recheck_paused_under_work_lock: true,
    };
    let stats = explore_admin_lifecycle(fixed_cfg).expect(
        "fixed sticky-divergence + work-lock-latched + per-chunk-paused admin model must satisfy all invariants",
    );
    assert!(
        stats.states >= 80,
        "expected expanded 2-chunk + split-drain state space, got {}",
        stats.states
    );
    assert!(
        stats.diverged_during_pause_drain > 0
            && stats.diverged_during_reseed_drain > 0
            && stats.mid_batch_pause_skips > 0,
        "BFS must explore pause-drain divergence, reseed-drain divergence, and mid-batch pause skips: {stats:?}"
    );
    eprintln!(
        "[model_check_replication] admin pause/resume/reseed/divergence BFS (2-chunk + split drain): \
         {} states, {} transitions, {} pause-drain divergences, {} reseed-drain divergences, \
         {} mid-batch pause skips verified",
        stats.states,
        stats.transitions,
        stats.diverged_during_pause_drain,
        stats.diverged_during_reseed_drain,
        stats.mid_batch_pause_skips
    );

    // Negative control 1 (Additional Finding #1): without sticky divergence,
    // `apply_complete_diverged -> admin_pause -> admin_resume` erases divergence!
    let err_non_sticky = explore_admin_lifecycle(AdminModelConfig {
        sticky_divergence: false,
        ..fixed_cfg
    })
    .expect_err("non-sticky divergence model must catch pause+resume divergence erasure");
    assert!(
        err_non_sticky.contains("divergence latch was lost")
            || err_non_sticky.contains("external resume succeeded")
            || err_non_sticky.contains("pause acknowledged Paused despite divergence"),
        "unexpected non-sticky counterexample: {err_non_sticky}"
    );

    // Negative control 2 (P2-5): latching divergence AFTER releasing `work_lock` allows
    // `admin_pause_ack` or aborted reseed drain to miss divergence!
    let err_post_permit = explore_admin_lifecycle(AdminModelConfig {
        latch_divergence_under_work_lock: false,
        ..fixed_cfg
    })
    .expect_err("post-work-lock latching must catch pause+resume/reseed divergence race");
    assert!(
        err_post_permit.contains("external resume succeeded")
            || err_post_permit.contains("divergence latch was lost")
            || err_post_permit.contains("pause acknowledged Paused despite divergence"),
        "unexpected post-permit counterexample: {err_post_permit}"
    );

    // Negative control 3 (Sol r2 P2): omitting the post-drain `fh.is_diverged()` recheck in
    // `admin::pause` lets `POST /pause` return `"paused"` even after in-flight apply diverged!
    let err_no_post_drain_recheck = explore_admin_lifecycle(AdminModelConfig {
        recheck_diverged_after_pause_drain: false,
        ..fixed_cfg
    })
    .expect_err("missing post-drain divergence recheck in admin::pause must be caught");
    assert!(
        err_no_post_drain_recheck.contains("pause acknowledged Paused despite divergence"),
        "unexpected post-drain recheck counterexample: {err_no_post_drain_recheck}"
    );

    // Negative control 4 (Sol r2 P2): checking `paused` only before decoding (not under each
    // chunk's `work_lock` permit) lets chunk 2 from a 2-envelope `apply_batch = 1` response
    // mutate or diverge AFTER `POST /pause` acknowledged `"paused"`!
    let err_no_per_chunk_pause = explore_admin_lifecycle(AdminModelConfig {
        recheck_paused_under_work_lock: false,
        ..fixed_cfg
    })
    .expect_err("missing per-chunk pause recheck under work_lock must be caught");
    assert!(
        err_no_per_chunk_pause.contains("later chunk from decoded response admitted after pause"),
        "unexpected per-chunk pause counterexample: {err_no_per_chunk_pause}"
    );
}

// ============================================================================
// Part 4: Exhaustive Real-Store Execution (Mixed Batches, Crashes, Lineage)
// ============================================================================

fn ex(local: &str) -> NamedNode {
    NamedNode::new_unchecked(format!("http://example.org/{local}"))
}

fn quad(s: &str, p: &str, o: &str) -> Quad {
    Quad::new(
        NamedOrBlankNode::NamedNode(ex(s)),
        ex(p),
        Term::Literal(Literal::new_simple_literal(o)),
        GraphName::DefaultGraph,
    )
}

fn insert_quad(store: &Store, q: &Quad, message: Option<&str>) {
    let opts = WriteOptions {
        message: message.map(Arc::from),
        ..WriteOptions::default()
    };
    let mut w = store.try_write_with(CommitKind::Update, opts).unwrap();
    let ids = [
        w.intern(&q.subject.clone().into()).unwrap(),
        w.intern(&q.predicate.clone().into()).unwrap(),
        w.intern(&q.object).unwrap(),
        sparkles_core::id::Id::DEFAULT_GRAPH,
    ];
    w.insert(ids).unwrap();
    w.commit().unwrap();
}

fn dump_quads(store: &Store) -> BTreeSet<String> {
    let mut buf = Vec::new();
    store.dump_nquads(&mut buf).unwrap();
    String::from_utf8(buf)
        .unwrap()
        .lines()
        .filter(|l| !l.is_empty())
        .map(str::to_string)
        .collect()
}

fn materialize_capture(src: &Store, dst: &Path) {
    let cap = src.replication_capture("mc-seed").unwrap();
    std::fs::create_dir_all(dst).unwrap();
    for f in &cap.files {
        let out_path = dst.join(&f.path);
        if let Some(parent) = out_path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        let mut buf = vec![0u8; f.len as usize];
        let mut off = 0u64;
        while off < f.len {
            let n = f.read_at(off, &mut buf[off as usize..]).unwrap();
            if n == 0 {
                break;
            }
            off += n as u64;
        }
        std::fs::write(&out_path, &buf[..off as usize]).unwrap();
    }
}

fn copy_dir_recursive(src: &Path, dst: &Path) {
    std::fs::create_dir_all(dst).unwrap();
    for entry in std::fs::read_dir(src).unwrap() {
        let entry = entry.unwrap();
        let ty = entry.file_type().unwrap();
        let target = dst.join(entry.file_name());
        if ty.is_dir() {
            copy_dir_recursive(&entry.path(), &target);
        } else if ty.is_file() {
            std::fs::copy(entry.path(), target).unwrap();
        }
    }
}

fn test_primary_ref() -> PrimaryRef {
    PrimaryRef {
        url: "http://127.0.0.1:3030".into(),
        dataset: "ds".into(),
    }
}

fn build_mixed_envelopes(
    primary: &Store,
    pattern: &[StreamItemKind],
) -> (Vec<ReplicationEnvelope>, u64) {
    let mut envs = Vec::with_capacity(pattern.len());
    let mut parent_hash = [0u8; 32];
    let mut data_seq = 0u64;
    let mut stream_pos = 0u64;
    for (idx, &kind) in pattern.iter().enumerate() {
        stream_pos += 1;
        let env = match kind {
            StreamItemKind::Settings => ReplicationEnvelope::settings_update(
                primary.dataset_id(),
                stream_pos,
                parent_hash,
                format!("tag-{idx}"),
                vec![format!("settings-{idx}.json")],
            ),
            StreamItemKind::Data => {
                data_seq += 1;
                let info = primary.commit(data_seq).expect("primary commit exists");
                let ann = primary.annotation(data_seq);
                let diff = primary
                    .diff(
                        &At::Commit(data_seq - 1),
                        &At::Commit(data_seq),
                        &DiffOptions::default(),
                    )
                    .expect("diff exists");
                let rc = ReplicatedCommit {
                    commit: info,
                    next_bnode: primary.commit_next_bnode(data_seq).unwrap(),
                    message: ann.as_ref().and_then(|a| a.message.clone()),
                    digest: ann.as_ref().and_then(|a| a.digest),
                    changes: diff.iter().collect(),
                };
                ReplicationEnvelope::data_commit(
                    primary.origin_dataset_id(data_seq),
                    stream_pos,
                    parent_hash,
                    rc,
                )
            }
        };
        parent_hash = env.record_hash;
        envs.push(env);
    }
    (envs, data_seq)
}

#[test]
fn real_store_exhaustive_mixed_settings_data_crash_recovery() {
    let dir = TempDir::new().unwrap();
    let p_dir = dir.path().join("primary");
    let primary = Store::open(
        &p_dir,
        StoreOptions {
            commit_digests: true,
            ..StoreOptions::default()
        },
    )
    .unwrap();
    let seed_dir = dir.path().join("seed-base");
    materialize_capture(&primary, &seed_dir);

    // Prepare 3 data commits on primary (enough for all length 1..=3 patterns + [S, D, S, D]).
    for i in 1..=3u64 {
        insert_quad(
            &primary,
            &quad(&format!("s{i}"), "p", &format!("v{i}")),
            Some(&format!("m{i}")),
        );
    }

    // All 14 non-empty patterns of length 1..=3 plus the alternating length-4 pattern.
    let mut patterns: Vec<Vec<StreamItemKind>> = Vec::new();
    for len in 1..=3usize {
        for mask in 0..(1usize << len) {
            patterns.push(
                (0..len)
                    .map(|b| {
                        if (mask >> b) & 1 == 0 {
                            StreamItemKind::Settings
                        } else {
                            StreamItemKind::Data
                        }
                    })
                    .collect(),
            );
        }
    }
    patterns.push(vec![
        StreamItemKind::Settings,
        StreamItemKind::Data,
        StreamItemKind::Settings,
        StreamItemKind::Data,
    ]);

    let mut crash_scenarios_verified = 0usize;

    for (case_idx, pattern) in patterns.iter().enumerate() {
        let (envelopes, expected_data_seq) = build_mixed_envelopes(&primary, pattern);
        let expected_stream_pos = envelopes.len() as u64;
        let expected_hashes: BTreeMap<u64, String> = envelopes
            .iter()
            .map(|e| (e.stream_pos, hex_encode(&e.record_hash)))
            .collect();

        if expected_data_seq == 0 {
            // Settings-only pattern: test fail-before-rename (retry + reopen) AND
            // fail-after-rename (poisoned writer + reopen).
            let r_dir = dir.path().join(format!("case-{case_idx}-settings"));
            copy_dir_recursive(&seed_dir, &r_dir);
            let replica = Store::open(
                &r_dir,
                StoreOptions {
                    commit_digests: true,
                    ..StoreOptions::default()
                },
            )
            .unwrap();
            replica
                .set_role(Role::Replica {
                    primary: test_primary_ref(),
                })
                .unwrap();

            // 1. Fail BEFORE rename: in-memory cursor must NOT advance; retry must persist.
            sparkles_core::store::set_adopt_crash_point(Some("settings-before-rename"));
            let err = replica
                .apply_replicated_envelopes(&envelopes)
                .expect_err("settings-before-rename must fail");
            assert!(matches!(err, Error::Io(_)), "unexpected err: {err:?}");
            assert_eq!(
                replica.replication_file().applied_stream_pos,
                0,
                "failed settings persist must not advance in-memory cursor"
            );
            // Retry succeeds and persists durably across reopen!
            assert_eq!(replica.apply_replicated_envelopes(&envelopes).unwrap(), 0);
            drop(replica);
            let reopened = Store::open(
                &r_dir,
                StoreOptions {
                    commit_digests: true,
                    ..StoreOptions::default()
                },
            )
            .unwrap();
            let rep = reopened.replication_file();
            assert_eq!(rep.applied_stream_pos, expected_stream_pos);
            assert_eq!(rep.record_hashes, expected_hashes);
            // Idempotent redelivery after reopen succeeds.
            assert_eq!(reopened.apply_replicated_envelopes(&envelopes).unwrap(), 0);
            drop(reopened);

            // 2. Fail AFTER rename: writer must be poisoned so no un-synced write is acked.
            let r_dir2 = dir.path().join(format!("case-{case_idx}-settings-after"));
            copy_dir_recursive(&seed_dir, &r_dir2);
            let replica2 = Store::open(&r_dir2, StoreOptions::default()).unwrap();
            replica2
                .set_role(Role::Replica {
                    primary: test_primary_ref(),
                })
                .unwrap();
            sparkles_core::store::set_adopt_crash_point(Some("settings-after-rename"));
            let err2 = replica2
                .apply_replicated_envelopes(&envelopes)
                .expect_err("settings-after-rename must fail");
            assert!(matches!(err2, Error::Io(_)));
            let retry_err = replica2
                .apply_replicated_envelopes(&envelopes)
                .expect_err("ambiguous post-rename failure must poison writer");
            assert!(matches!(retry_err, Error::Poisoned));
            drop(replica2);
            // Reopen reconciles cleanly and idempotent redelivery succeeds.
            let reopened2 = Store::open(&r_dir2, StoreOptions::default()).unwrap();
            assert_eq!(reopened2.apply_replicated_envelopes(&envelopes).unwrap(), 0);
            assert_eq!(
                reopened2.replication_file().applied_stream_pos,
                expected_stream_pos
            );
            crash_scenarios_verified += 2;
            continue;
        }

        // Mixed or data-only pattern: capture real disk images at BOTH `after-pending-batch`
        // and `after-wal-sync`, reopen each crashed image, and verify idempotent full redelivery!
        let r_live = dir.path().join(format!("case-{case_idx}-live"));
        let snap_after_pending = dir.path().join(format!("case-{case_idx}-crash-pending"));
        let snap_after_wal = dir.path().join(format!("case-{case_idx}-crash-wal"));
        copy_dir_recursive(&seed_dir, &r_live);

        let replica = Store::open(
            &r_live,
            StoreOptions {
                commit_digests: true,
                ..StoreOptions::default()
            },
        )
        .unwrap();
        replica
            .set_role(Role::Replica {
                primary: test_primary_ref(),
            })
            .unwrap();

        let captured = Arc::new(Mutex::new(Vec::<String>::new()));
        let captured_c = Arc::clone(&captured);
        let live_c = r_live.clone();
        let pend_c = snap_after_pending.clone();
        let wal_c = snap_after_wal.clone();
        let owner_thread = std::thread::current().id();
        struct HookReset;
        impl Drop for HookReset {
            fn drop(&mut self) {
                sparkles_core::store::set_replication_apply_hook(None);
            }
        }
        sparkles_core::store::set_replication_apply_hook(Some(Arc::new(move |stage, _, _| {
            if std::thread::current().id() != owner_thread {
                return;
            }
            captured_c.lock().unwrap().push(stage.to_string());
            if stage == "after-pending-batch" {
                copy_dir_recursive(&live_c, &pend_c);
            } else if stage == "after-wal-sync" {
                copy_dir_recursive(&live_c, &wal_c);
            }
        })));
        let _hook_reset = HookReset;
        let applied_seq = replica.apply_replicated_envelopes(&envelopes).unwrap();
        drop(_hook_reset);
        assert_eq!(applied_seq, expected_data_seq);
        assert_eq!(
            *captured.lock().unwrap(),
            vec![
                "after-pending-batch".to_string(),
                "after-wal-sync".to_string()
            ]
        );
        let live_quads = dump_quads(&replica);
        drop(replica);

        // Verify crash recovery on BOTH captured crash images — checking on-disk format
        // versioning (P2-2) and exact recovered cursor + hash set BEFORE redelivery (P2-3).
        let has_settings = pattern.contains(&StreamItemKind::Settings);
        let last_data_stream_pos = pattern
            .iter()
            .enumerate()
            .rev()
            .find_map(|(idx, &k)| (k == StreamItemKind::Data).then_some((idx + 1) as u64))
            .expect("data-bearing pattern has at least one Data item");
        let expected_pre_retry_hashes_after_wal: BTreeMap<u64, String> = envelopes
            .iter()
            .filter(|e| e.stream_pos <= last_data_stream_pos)
            .map(|e| (e.stream_pos, hex_encode(&e.record_hash)))
            .collect();

        for (stage_name, crash_dir, expect_wal_head, expect_pre_pos, expect_pre_hashes) in [
            (
                "after-pending-batch",
                &snap_after_pending,
                0u64,
                0u64,
                BTreeMap::new(),
            ),
            (
                "after-wal-sync",
                &snap_after_wal,
                expected_data_seq,
                last_data_stream_pos,
                expected_pre_retry_hashes_after_wal,
            ),
        ] {
            // P2-2: Verify on-disk format version of the in-flight `pendingBatch` intent:
            // settings-bearing intents MUST advertise format 2 so older format-1-only binaries
            // cleanly refuse them without silently dropping `settingsEntries`.
            let raw_bytes = std::fs::read(crash_dir.join(REPLICATION_FILE)).unwrap();
            let raw_json: serde_json::Value = serde_json::from_slice(&raw_bytes).unwrap();
            let disk_format = raw_json["format"].as_u64().unwrap() as u32;
            let expected_intent_format = if has_settings {
                REPLICATION_FORMAT_MIXED_INTENT
            } else {
                REPLICATION_FORMAT
            };
            assert_eq!(
                disk_format, expected_intent_format,
                "pattern {pattern:?} stage {stage_name}: unexpected on-disk pendingBatch format"
            );
            if has_settings {
                // Simulate an older format-1-only binary checking `format != 1`: it refuses
                // without opening or clearing `pendingBatch`.
                assert_ne!(
                    disk_format, REPLICATION_FORMAT,
                    "settings-bearing intent must not advertise format 1"
                );
                // Current reader must also refuse a forged format-1 file with `settingsEntries`.
                let mut downgraded = raw_json.clone();
                downgraded["format"] = serde_json::json!(REPLICATION_FORMAT);
                let downgraded_bytes = serde_json::to_vec(&downgraded).unwrap();
                assert!(
                    matches!(
                        parse_replication_file(&downgraded_bytes),
                        Err(Error::Corrupt(_))
                    ),
                    "format 1 carrying settingsEntries must be refused as Corrupt"
                );
                // And refuse any unknown future format (> 2) as Unsupported.
                let mut future = raw_json.clone();
                future["format"] = serde_json::json!(REPLICATION_FORMAT_MIXED_INTENT + 1);
                let future_bytes = serde_json::to_vec(&future).unwrap();
                assert!(
                    matches!(
                        parse_replication_file(&future_bytes),
                        Err(Error::Unsupported(_))
                    ),
                    "format > 2 must be refused as Unsupported"
                );
            }

            let recovered = Store::open(
                crash_dir,
                StoreOptions {
                    commit_digests: true,
                    ..StoreOptions::default()
                },
            )
            .unwrap();
            // P2-3: Assert exact recovered head, cursor, format, and retained hash set BEFORE
            // redelivery! For example, `[Data@1, Settings@2]` must recover cursor 1 with `{1}`
            // and MUST NOT prematurely contain position 2 until redelivery.
            assert_eq!(
                recovered.head_commit().seq,
                expect_wal_head,
                "pattern {pattern:?} stage {stage_name}: unexpected recovered head"
            );
            let pre_rep = recovered.replication_file();
            assert_eq!(
                pre_rep.applied_stream_pos, expect_pre_pos,
                "pattern {pattern:?} stage {stage_name}: pre-redelivery cursor mismatch"
            );
            assert_eq!(
                pre_rep.record_hashes, expect_pre_hashes,
                "pattern {pattern:?} stage {stage_name}: pre-redelivery record_hashes mismatch"
            );
            assert!(pre_rep.pending_batch.is_none());
            assert_eq!(
                pre_rep.format, REPLICATION_FORMAT,
                "cleared pendingBatch must return replication.json to format 1"
            );

            // Redeliver the exact same mixed batch after reopen: must NEVER fail!
            let seq_after_retry = recovered
                .apply_replicated_envelopes(&envelopes)
                .unwrap_or_else(|e| {
                    panic!(
                        "pattern {pattern:?} stage {stage_name}: redelivery failed after reopen: {e}"
                    )
                });
            assert_eq!(seq_after_retry, expected_data_seq);
            assert_eq!(dump_quads(&recovered), live_quads);
            let rep = recovered.replication_file();
            assert_eq!(rep.applied_stream_pos, expected_stream_pos);
            assert_eq!(rep.record_hashes, expected_hashes);
            assert!(rep.pending_batch.is_none());
            assert_eq!(rep.format, REPLICATION_FORMAT);
            crash_scenarios_verified += 1;
        }
    }

    // P2-3: Intermediate WAL prefix crash recovery — truncate `wal.log` after commit 1 (both
    // at exact commit-1 boundary and mid-record into commit 2's torn tail) for mixed batches
    // with two data commits separated by settings records.
    let wal_len_after_c1 = {
        let probe_dir = dir.path().join("wal-len-c1-probe");
        copy_dir_recursive(&seed_dir, &probe_dir);
        let probe = Store::open(
            &probe_dir,
            StoreOptions {
                commit_digests: true,
                ..StoreOptions::default()
            },
        )
        .unwrap();
        probe
            .set_role(Role::Replica {
                primary: test_primary_ref(),
            })
            .unwrap();
        let (c1_env, _) = build_mixed_envelopes(&primary, &[StreamItemKind::Data]);
        probe.apply_replicated_envelopes(&c1_env).unwrap();
        drop(probe);
        let current = std::fs::read_to_string(probe_dir.join("CURRENT"))
            .unwrap()
            .trim()
            .to_string();
        std::fs::metadata(probe_dir.join(current).join("wal.log"))
            .unwrap()
            .len()
    };

    for (name, pattern, expect_c1_pos) in [
        (
            "data-settings-data-settings",
            vec![
                StreamItemKind::Data,
                StreamItemKind::Settings,
                StreamItemKind::Data,
                StreamItemKind::Settings,
            ],
            1u64,
        ),
        (
            "settings-data-settings-data",
            vec![
                StreamItemKind::Settings,
                StreamItemKind::Data,
                StreamItemKind::Settings,
                StreamItemKind::Data,
            ],
            2u64,
        ),
    ] {
        let (envs, expected_data_seq) = build_mixed_envelopes(&primary, &pattern);
        let live_dir = dir.path().join(format!("partial-live-{name}"));
        let wal_snap = dir.path().join(format!("partial-wal-{name}"));
        copy_dir_recursive(&seed_dir, &live_dir);
        let replica = Store::open(
            &live_dir,
            StoreOptions {
                commit_digests: true,
                ..StoreOptions::default()
            },
        )
        .unwrap();
        replica
            .set_role(Role::Replica {
                primary: test_primary_ref(),
            })
            .unwrap();
        let owner = std::thread::current().id();
        let live_c = live_dir.clone();
        let wal_c = wal_snap.clone();
        struct PartialHookReset;
        impl Drop for PartialHookReset {
            fn drop(&mut self) {
                sparkles_core::store::set_replication_apply_hook(None);
            }
        }
        sparkles_core::store::set_replication_apply_hook(Some(Arc::new(move |stage, _, _| {
            if std::thread::current().id() == owner && stage == "after-wal-sync" {
                copy_dir_recursive(&live_c, &wal_c);
            }
        })));
        let _reset = PartialHookReset;
        replica.apply_replicated_envelopes(&envs).unwrap();
        drop(_reset);
        let expected_quads = dump_quads(&replica);
        drop(replica);

        // Test both exact commit-1 boundary and mid-record torn tail (+16 bytes into commit 2).
        for extra_bytes in [0u64, 16u64] {
            let cut_dir = dir
                .path()
                .join(format!("partial-cut-{name}-plus-{extra_bytes}"));
            copy_dir_recursive(&wal_snap, &cut_dir);
            let current = std::fs::read_to_string(cut_dir.join("CURRENT"))
                .unwrap()
                .trim()
                .to_string();
            let wal_path = cut_dir.join(current).join("wal.log");
            let full_len = std::fs::metadata(&wal_path).unwrap().len();
            assert!(
                wal_len_after_c1 + extra_bytes < full_len,
                "expected 2-commit WAL ({full_len}) to exceed truncated length"
            );
            let f = std::fs::OpenOptions::new()
                .write(true)
                .open(&wal_path)
                .unwrap();
            f.set_len(wal_len_after_c1 + extra_bytes).unwrap();
            f.sync_all().unwrap();

            let recovered = Store::open(
                &cut_dir,
                StoreOptions {
                    commit_digests: true,
                    ..StoreOptions::default()
                },
            )
            .unwrap();
            // Assert exact intermediate prefix BEFORE redelivery!
            assert_eq!(recovered.head_commit().seq, 1);
            let pre_rep = recovered.replication_file();
            let expect_hashes: BTreeMap<u64, String> = envs
                .iter()
                .filter(|e| e.stream_pos <= expect_c1_pos)
                .map(|e| (e.stream_pos, hex_encode(&e.record_hash)))
                .collect();
            assert_eq!(
                pre_rep.applied_stream_pos, expect_c1_pos,
                "{name} (+{extra_bytes}B): intermediate cursor mismatch before redelivery"
            );
            assert_eq!(
                pre_rep.record_hashes, expect_hashes,
                "{name} (+{extra_bytes}B): intermediate hashes mismatch before redelivery"
            );
            assert_eq!(pre_rep.format, REPLICATION_FORMAT);

            // Redeliver full 4-envelope batch cleanly to completion.
            assert_eq!(
                recovered.apply_replicated_envelopes(&envs).unwrap(),
                expected_data_seq
            );
            assert_eq!(dump_quads(&recovered), expected_quads);
            assert_eq!(
                recovered.replication_file().applied_stream_pos,
                envs.len() as u64
            );
            crash_scenarios_verified += 1;
        }
    }

    assert!(crash_scenarios_verified >= 32);
    eprintln!(
        "[model_check_replication] real-Store exhaustive mixed recovery: {} patterns + \
         4 intermediate WAL prefix cuts, {} crash-restart scenarios verified",
        patterns.len(),
        crash_scenarios_verified
    );
}

/// P2-1 regression: `promote()` and `adopt_lineage()` reopen `annotations.bin` and the
/// change log (which truncate unused preallocated tails) and must refresh those tail credits
/// in `Quota::rekey_store` while preserving valid WAL/vocab padding and the new UUID key.
#[test]
fn real_store_identity_transitions_refresh_truncated_quota_credits() {
    for change_log in [false, true] {
        for transition in ["promote", "adopt_lineage"] {
            let dir = TempDir::new().unwrap();
            let opts = StoreOptions {
                wal_prealloc_bytes: 128 << 10,
                commit_digests: true,
                change_log,
                ..StoreOptions::default()
            };
            let store = Store::open(dir.path(), opts).unwrap();
            // Anchor regular file (1 MiB) so `disk_usage()` stays strictly above zero floor.
            std::fs::write(dir.path().join("anchor.bin"), vec![0xABu8; 1 << 20]).unwrap();
            insert_quad(&store, &quad("q1", "p", "v1"), Some("prealloc-check"));
            store.flush_change_log().unwrap();
            store
                .set_role(Role::Replica {
                    primary: test_primary_ref(),
                })
                .unwrap();

            let ann_before = std::fs::metadata(dir.path().join("annotations.bin"))
                .unwrap()
                .len();
            let cl_seg = dir.path().join("changes").join("00000000000000000001.log");
            let cl_before = if change_log {
                let len = std::fs::metadata(&cl_seg)
                    .expect("change_log=true fixture must create open change-log segment")
                    .len();
                assert!(
                    len > 4096,
                    "expected preallocated change-log segment tail, got {len} bytes"
                );
                len
            } else {
                0
            };
            store.invalidate_quota();
            let credit_before = store.disk_bytes().saturating_sub(store.disk_usage());
            assert!(
                ann_before > 4096,
                "expected preallocated annotations.bin tail, got {ann_before} bytes"
            );

            let old_id = store.dataset_id();
            let head = store.head_commit().seq;
            if transition == "promote" {
                store.promote().unwrap();
            } else {
                let new_id = uuid::Uuid::new_v4();
                let lineage = vec![LineageEntry {
                    id: old_id,
                    end: head,
                    promoted_ms: 1,
                }];
                store.adopt_lineage(new_id, &lineage).unwrap();
            }

            let ann_after = std::fs::metadata(dir.path().join("annotations.bin"))
                .unwrap()
                .len();
            assert!(
                ann_after < ann_before,
                "reopen_after_reidentify must truncate unused annotations.bin tail \
                 ({ann_before} -> {ann_after})"
            );
            let truncated_ann = ann_before - ann_after;

            let truncated_cl = if change_log {
                let cl_after = std::fs::metadata(&cl_seg).unwrap().len();
                assert!(
                    cl_after < cl_before,
                    "reopen_after_reidentify must truncate unused change-log tail \
                     ({cl_before} -> {cl_after})"
                );
                let delta = cl_before - cl_after;
                assert!(
                    delta > 4096,
                    "expected substantial truncated change-log padding, got {delta} bytes"
                );
                delta
            } else {
                0
            };

            store.invalidate_quota();
            let credit_after = store.disk_bytes().saturating_sub(store.disk_usage());
            assert_eq!(
                credit_after,
                credit_before - truncated_ann - truncated_cl,
                "change_log={change_log} {transition}: quota credit must drop by exact truncated \
                 annotations ({truncated_ann}) + change-log ({truncated_cl}) tails \
                 (before={credit_before}, after={credit_after})"
            );
            // WAL/vocab padding from the active generation must still be credited under the
            // new UUID (not zeroed out!).
            assert!(
                credit_after > 0,
                "change_log={change_log} {transition}: valid WAL/vocab padding credit was lost"
            );

            // Re-verify after a fresh reopen (which clears all preallocated tails): `disk_bytes`
            // minus `disk_usage` drops to 0 cleanly with no negative/stale mismatch.
            drop(store);
            let reopened = Store::open(
                dir.path(),
                StoreOptions {
                    wal_prealloc_bytes: 128 << 10,
                    commit_digests: true,
                    change_log,
                    ..StoreOptions::default()
                },
            )
            .unwrap();
            reopened.invalidate_quota();
            assert_eq!(reopened.disk_bytes(), reopened.disk_usage());
        }
    }
}

#[test]
fn real_store_multihop_same_head_promotion_digests_holds_state_and_lineage_validation() {
    let dir = TempDir::new().unwrap();
    let p_dir = dir.path().join("primary");
    let r1_dir = dir.path().join("replica1");
    let r2_dir = dir.path().join("replica2");

    let opts = StoreOptions {
        commit_digests: true,
        ..StoreOptions::default()
    };
    let primary = Store::open(&p_dir, opts.clone()).unwrap();
    insert_quad(&primary, &quad("s1", "p", "v1"), Some("c1"));
    materialize_capture(&primary, &r1_dir);
    materialize_capture(&primary, &r2_dir);

    let r1 = Store::open(&r1_dir, opts.clone()).unwrap();
    r1.set_role(Role::Replica {
        primary: test_primary_ref(),
    })
    .unwrap();
    let r2 = Store::open(&r2_dir, opts.clone()).unwrap();
    r2.set_role(Role::Replica {
        primary: test_primary_ref(),
    })
    .unwrap();

    // Primary commits 2 and 3; R1 catches up to 3, R2 lags at 1.
    insert_quad(&primary, &quad("s2", "p", "v2"), Some("c2"));
    insert_quad(&primary, &quad("s3", "p", "v3"), Some("c3"));
    let u1 = primary.dataset_id();

    // Establish anchor at seq 1 via capture cut, then apply commits 2..=3.
    let e1 = {
        let info = primary.commit(1).unwrap();
        let ann = primary.annotation(1);
        let diff = primary
            .diff(&At::Commit(0), &At::Commit(1), &DiffOptions::default())
            .unwrap();
        ReplicationEnvelope::data_commit(
            u1,
            1,
            [0u8; 32],
            ReplicatedCommit {
                commit: info,
                next_bnode: primary.commit_next_bnode(1).unwrap(),
                message: ann.as_ref().and_then(|a| a.message.clone()),
                digest: ann.as_ref().and_then(|a| a.digest),
                changes: diff.iter().collect(),
            },
        )
    };
    // Seed anchor for seq 1 on both replicas (as capture cut does).
    for r_path in [&r1_dir, &r2_dir] {
        let mut rf = read_replication_file(r_path).unwrap().unwrap();
        rf.note_record_hash(1, e1.record_hash);
        write_replication_file(r_path, &rf).unwrap();
    }
    drop(r1);
    drop(r2);
    let r1 = Store::open(&r1_dir, opts.clone()).unwrap();
    let r2 = Store::open(&r2_dir, opts.clone()).unwrap();

    let mut prev_hash = e1.record_hash;
    let mut pre_fork_envs = Vec::new();
    for seq in 2..=3u64 {
        let info = primary.commit(seq).unwrap();
        let ann = primary.annotation(seq);
        let diff = primary
            .diff(
                &At::Commit(seq - 1),
                &At::Commit(seq),
                &DiffOptions::default(),
            )
            .unwrap();
        let env = ReplicationEnvelope::data_commit(
            u1,
            seq,
            prev_hash,
            ReplicatedCommit {
                commit: info,
                next_bnode: primary.commit_next_bnode(seq).unwrap(),
                message: ann.as_ref().and_then(|a| a.message.clone()),
                digest: ann.as_ref().and_then(|a| a.digest),
                changes: diff.iter().collect(),
            },
        );
        prev_hash = env.record_hash;
        pre_fork_envs.push(env);
    }
    r1.apply_replicated_envelopes(&pre_fork_envs).unwrap();
    assert_eq!(r1.head_commit().seq, 3);

    // Promote R1 (U1 -> U2 at seq 3), check holds_state immediately AND after a successor commit
    // is NOT even needed yet: do a SECOND consecutive promotion at the SAME head (seq 3: U2 -> U3)!
    let (u2, _) = r1.promote().unwrap();
    assert!(
        r1.holds_state(&r1.snapshot()),
        "holds_state must remain true immediately after promote (A6b)"
    );
    // Demote back to replica and promote again at the exact same head (seq 3) to create
    // consecutive equal-end lineage entries `[U1@3, U2@3]`.
    r1.set_role(Role::Replica {
        primary: test_primary_ref(),
    })
    .unwrap();
    let (u3, _) = r1.promote().unwrap();
    assert!(
        r1.holds_state(&r1.snapshot()),
        "holds_state must remain true after second promotion"
    );
    let lineage_u3 = r1.lineage();
    assert_eq!(lineage_u3.len(), 2);
    assert_eq!((lineage_u3[0].id, lineage_u3[0].end), (u1, 3));
    assert_eq!((lineage_u3[1].id, lineage_u3[1].end), (u2, 3));

    // Commit seq 4 on promoted primary U3; verify holds_state stays true after successor commit!
    insert_quad(&r1, &quad("s4", "p", "v4"), Some("c4-u3"));
    assert!(
        r1.holds_state(&r1.snapshot()),
        "holds_state must remain true after post-promotion successor commit"
    );
    let e4 = {
        let info = r1.commit(4).unwrap();
        let ann = r1.annotation(4);
        let diff = r1
            .diff(&At::Commit(3), &At::Commit(4), &DiffOptions::default())
            .unwrap();
        ReplicationEnvelope::data_commit(
            r1.origin_dataset_id(4),
            4,
            prev_hash,
            ReplicatedCommit {
                commit: info,
                next_bnode: r1.commit_next_bnode(4).unwrap(),
                message: ann.as_ref().and_then(|a| a.message.clone()),
                digest: ann.as_ref().and_then(|a| a.digest),
                changes: diff.iter().collect(),
            },
        )
    };

    // Negative lineage validation checks on lagging replica R2 (still at U1, head=1):
    // 1. Duplicate ID in lineage -> rejected.
    let bad_dup = vec![
        LineageEntry {
            id: u1,
            end: 3,
            promoted_ms: 1,
        },
        LineageEntry {
            id: u1,
            end: 4,
            promoted_ms: 2,
        },
    ];
    assert!(matches!(
        r2.adopt_lineage(u3, &bad_dup),
        Err(Error::Diverged(_))
    ));
    // 2. new_id inside lineage -> rejected.
    let bad_self = vec![
        LineageEntry {
            id: u1,
            end: 3,
            promoted_ms: 1,
        },
        LineageEntry {
            id: u3,
            end: 4,
            promoted_ms: 2,
        },
    ];
    assert!(matches!(
        r2.adopt_lineage(u3, &bad_self),
        Err(Error::Diverged(_))
    ));
    // 3. Decreasing end sequence -> rejected.
    let bad_dec = vec![
        LineageEntry {
            id: u1,
            end: 4,
            promoted_ms: 1,
        },
        LineageEntry {
            id: u2,
            end: 2,
            promoted_ms: 2,
        },
    ];
    assert!(matches!(
        r2.adopt_lineage(u3, &bad_dec),
        Err(Error::Diverged(_))
    ));

    // Valid adoption on lagging replica R2: U1 -> U3 with `[U1@3, U2@3]`.
    r2.adopt_lineage(u3, &lineage_u3).unwrap();
    assert!(
        r2.holds_state(&r2.snapshot()),
        "holds_state must remain true immediately after adopt_lineage (A6b)"
    );

    // Now test truncated-prefix rejection (A6c): R2 now carries `[U1@3, U2@3]` under `u3`.
    // Offering a bogus lineage `[u3@5]` that drops `U1@3, U2@3` must be rejected!
    let u4 = uuid::Uuid::new_v4();
    let truncated_lineage = vec![LineageEntry {
        id: u3,
        end: 5,
        promoted_ms: 3,
    }];
    assert!(
        matches!(
            r2.adopt_lineage(u4, &truncated_lineage),
            Err(Error::Diverged(_))
        ),
        "adopt_lineage must reject lineage that drops existing ancestor prefix (A6c)"
    );

    // R2 catches up across pre-fork commits 2, 3 (origin U1) and post-fork commit 4 (origin U3)
    // with F06 commit_digests = true!
    let mut catchup = pre_fork_envs;
    catchup.push(e4);
    assert_eq!(r2.apply_replicated_envelopes(&catchup).unwrap(), 4);
    assert!(
        r2.holds_state(&r2.snapshot()),
        "holds_state must remain true after replicated successor commits"
    );
    assert_eq!(dump_quads(&r2), dump_quads(&r1));
}
