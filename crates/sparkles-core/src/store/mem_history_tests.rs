//! Incremental trimming of an in-memory store's history: the retention window,
//! replay-held states and configuration bindings retire only the commits whose owners
//! changed, and agree at every step with the full sweep that preceded them.

use super::*;
use crate::branch::{BranchOptions, CommitRef, DeleteOptions};
use crate::history::{At, ConfigurationBinding, ConfigurationIdentity, MemHistory, Pin, Retention};
use crate::managed::OwnerKind;
use crate::task::Control;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::{Duration, Instant};

// ------------------------------------------------------------------ the model ------

/// A small deterministic generator, so a failing step can be replayed.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n.max(1)
    }
}

fn binding(seq: u64) -> ConfigurationBinding {
    ConfigurationBinding::Known {
        configuration: ConfigurationIdentity {
            dataset_id: uuid::Uuid::from_u128(7),
            lineage_id: uuid::Uuid::from_u128(seq as u128 + 1),
            generation: crate::evidence::Sha256Digest::of_bytes(b"model", &Control::none())
                .unwrap(),
        },
    }
}

fn info(seq: u64, timestamp_ms: i64) -> CommitInfo {
    CommitInfo {
        seq,
        timestamp_ms,
        kind: CommitKind::Update,
        inserted: 1,
        deleted: 0,
        quads: seq,
        generation: 0,
        bulk: false,
        exact: true,
        reconstructed: false,
        default_graph: true,
        unvalidated: false,
    }
}

fn pin(seq: u64) -> Pin {
    Pin {
        seq,
        created_ms: 0,
        note: None,
        expires_ms: None,
        warm: false,
        configuration: None,
        text_index: None,
        text_bytes: 0,
    }
}

/// The trim of the window and replay-held states before it became incremental.
fn swept_trim(m: &mut MemHistory, head: u64, now_ms: i64, ts: &dyn Fn(u64) -> Option<i64>) {
    let r = m.retention;
    let fence_floor = m
        .replay_fences
        .as_ref()
        .and_then(|view| view.floor_at(now_ms));
    match fence_floor {
        Some(floor) => m.replay_held.retain(|seq, _| *seq >= floor),
        None => m.replay_held.clear(),
    }
    let keep = |s: u64| {
        let by_count = r.keep_commits.is_some_and(|n| n > 0 && s + n > head);
        let by_age = r
            .keep_age_ms
            .is_some_and(|age| ts(s + 1).is_some_and(|t| t > now_ms.saturating_sub(age as i64)));
        by_count || by_age
    };
    m.window.retain(|s| s.commit < head && keep(s.commit));
    swept_configurations(m, head);
}

/// The configuration sweep that every publication ran twice before it became
/// incremental.
fn swept_configurations(m: &mut MemHistory, head: u64) {
    let MemHistory {
        configurations,
        branch_bases,
        pins,
        held,
        replay_held,
        window,
        ..
    } = m;
    configurations.retain(|seq, _| {
        *seq == head
            || branch_bases.contains_key(seq)
            || held.contains_key(seq)
            || replay_held.contains_key(seq)
            || window.binary_search_by_key(seq, |s| s.commit).is_ok()
            || pins.values().any(|(pin, _)| pin.seq == *seq)
    });
}

/// The same history kept twice: by the full sweep and by the incremental trim.
struct Model {
    swept: MemHistory,
    incremental: MemHistory,
    base: Arc<Snapshot>,
    head: u64,
    now: i64,
    /// commit timestamps, which stamped commits may leave out of order
    stamps: BTreeMap<u64, i64>,
    fences: Vec<(u64, Option<i64>)>,
    swept_view: crate::store::replay_contract::ReplayFenceView,
    incremental_view: crate::store::replay_contract::ReplayFenceView,
}

impl Model {
    fn new(base: Arc<Snapshot>, retention: Retention) -> Self {
        let swept_view = crate::store::replay_contract::ReplayFenceView::default();
        let incremental_view = crate::store::replay_contract::ReplayFenceView::default();
        let mut swept = MemHistory::default();
        swept.replay_fences = Some(swept_view.clone());
        swept.retention = retention;
        let mut incremental = MemHistory::default();
        incremental.replay_fences = Some(incremental_view.clone());
        incremental.retention = retention;
        swept.configurations.insert(0, binding(0));
        incremental.configurations.insert(0, binding(0));
        let mut stamps = BTreeMap::new();
        stamps.insert(0, 1_000);
        Self {
            swept,
            incremental,
            base,
            head: 0,
            now: 1_000,
            stamps,
            fences: Vec::new(),
            swept_view,
            incremental_view,
        }
    }

    fn state(&self, seq: u64) -> Arc<Snapshot> {
        let mut s = mem_history::past(&self.base);
        s.commit = seq;
        Arc::new(s)
    }

    /// The commits whose state either history can still give, the head included.
    fn readable(&self) -> Vec<u64> {
        let mut v: Vec<u64> = (0..=self.head)
            .filter(|s| *s == self.head || self.incremental.get(*s).is_some())
            .collect();
        v.dedup();
        v
    }

    fn pick(&self, rng: &mut Rng) -> u64 {
        let r = self.readable();
        r[rng.below(r.len() as u64) as usize]
    }

    /// Publish commit `head + 1`, as `remember_past` and `note_configuration` do.
    fn publish(&mut self, rng: &mut Rng, stamped: bool) {
        let now = self.now + 1 + rng.below(20) as i64;
        let stamp = if stamped {
            now - rng.below(200) as i64
        } else {
            now
        };
        // a third of the commits carry no configuration binding
        let bound = rng.below(3) != 0;
        self.publish_at(now, stamp, bound);
    }

    /// Publish commit `head + 1` at clock `now` with commit timestamp `stamp`.
    fn publish_at(&mut self, now: i64, stamp: i64, bound: bool) {
        let prev = self.head;
        let head = prev + 1;
        self.now = now;
        let windowed = self.swept.retention.is_on();
        let floor = self.swept_view.floor_at(self.now);
        let stamps = self.stamps.clone();
        let now = self.now;
        let ts = |s: u64| {
            if s == head {
                Some(now)
            } else {
                stamps.get(&s).copied()
            }
        };
        if !windowed && floor.is_none() {
            if !self.swept.window.is_empty() || !self.swept.replay_held.is_empty() {
                self.swept.window.clear();
                self.swept.replay_held.clear();
                swept_configurations(&mut self.swept, head);
            }
            if !self.incremental.window.is_empty() || !self.incremental.replay_held.is_empty() {
                self.incremental.clear_past(head);
            }
        } else {
            let snap = self.state(prev);
            for (m, incremental) in [(&mut self.swept, false), (&mut self.incremental, true)] {
                if windowed && m.window.back().is_none_or(|s| s.commit < prev) {
                    m.window.push_back(snap.clone());
                }
                if let Some(floor) = floor
                    && prev >= floor
                {
                    m.replay_held.insert(prev, (info(prev, 0), snap.clone()));
                }
                if incremental {
                    m.trim(head, now, &ts);
                } else {
                    swept_trim(m, head, now, &ts);
                }
            }
        }
        self.stamps.insert(head, stamp);
        if bound {
            self.swept.configurations.insert(head, binding(head));
            self.incremental.configurations.insert(head, binding(head));
        }
        swept_configurations(&mut self.swept, head);
        self.incremental.trim_configurations(head);
        // the snapshot swap: the old head was bound until here
        self.incremental.show_head(head);
        self.head = head;
    }

    fn set_retention(&mut self, r: Retention) {
        self.swept.retention = r;
        self.incremental.retention = r;
        self.retrim();
    }

    /// A trim at the current head, as a retention change, the upkeep or replay
    /// settlement runs.
    fn retrim(&mut self) {
        let stamps = self.stamps.clone();
        let ts = |s: u64| stamps.get(&s).copied();
        swept_trim(&mut self.swept, self.head, self.now, &ts);
        self.incremental.trim(self.head, self.now, &ts);
    }

    /// Move the head back to an earlier commit, as an override of the trim's head does.
    fn rewind(&mut self, to: u64) {
        let stamps = self.stamps.clone();
        let ts = |s: u64| stamps.get(&s).copied();
        swept_trim(&mut self.swept, to, self.now, &ts);
        self.incremental.trim(to, self.now, &ts);
        self.incremental.show_head(to);
        self.head = to;
    }

    /// The old code released an owner's binding at the next publication's sweep, and
    /// the incremental history releases it at once: sweep the reference now so the two
    /// compare at the same point.
    fn sweep(&mut self) {
        swept_configurations(&mut self.swept, self.head);
    }

    fn publish_fences(&self) {
        self.swept_view.set_for_test(&self.fences);
        self.incremental_view.set_for_test(&self.fences);
    }

    fn check(&self, step: usize, op: &str) {
        let commits = |m: &MemHistory| m.window.iter().map(|s| s.commit).collect::<Vec<_>>();
        assert_eq!(
            commits(&self.incremental),
            commits(&self.swept),
            "window after step {step} ({op})"
        );
        let keys =
            |m: &BTreeMap<u64, (CommitInfo, Arc<Snapshot>)>| m.keys().copied().collect::<Vec<_>>();
        assert_eq!(
            keys(&self.incremental.replay_held),
            keys(&self.swept.replay_held),
            "replay-held states after step {step} ({op})"
        );
        assert_eq!(
            self.incremental.configurations, self.swept.configurations,
            "configuration bindings after step {step} ({op})"
        );
        assert_eq!(
            self.incremental.configurations,
            self.incremental.swept_configurations(),
            "the incremental map holds no unowned binding after step {step} ({op})"
        );
        for (seq, b) in &self.incremental.configurations {
            assert_eq!(*b, binding(*seq), "commit {seq} keeps its original binding");
        }
    }
}

fn model_base() -> Arc<Snapshot> {
    Store::in_memory(StoreOptions::default()).snapshot()
}

/// One random step of the model: a publication or a change of one owner of a past
/// state. With `aged`, half the commits are stamped out of order, and the clock can
/// step back and the catalog ring can drop its oldest commits.
fn random_step(m: &mut Model, rng: &mut Rng, pins: &mut u64, aged: bool) -> &'static str {
    if aged {
        match rng.below(12) {
            0 => {
                m.now -= rng.below(300) as i64;
                m.retrim();
                return "clock stepped back";
            }
            1 => {
                // the ring drops the commits before `cut`, then the next commit trims
                let cut = m.head.saturating_sub(rng.below(12));
                m.stamps.retain(|seq, _| *seq >= cut);
                m.publish(rng, true);
                return "catalog ring dropped commits";
            }
            _ => {}
        }
    }
    match rng.below(100) {
        0..=54 => {
            let stamped = rng.below(if aged { 2 } else { 5 }) == 0;
            m.publish(rng, stamped);
            "publish"
        }
        55..=61 => {
            let seq = m.pick(rng);
            let snap = m.state(seq);
            let name = format!("p{pins}");
            *pins += 1;
            m.swept.pins.insert(name.clone(), (pin(seq), snap.clone()));
            m.incremental.pins.insert(name, (pin(seq), snap));
            "pin"
        }
        62..=67 => {
            let names: Vec<String> = m.swept.pins.keys().cloned().collect();
            if let Some(name) = names.get(rng.below(names.len() as u64) as usize) {
                m.swept.pins.remove(name);
                assert!(m.incremental.remove_pin(name).is_some());
            }
            m.sweep();
            "unpin"
        }
        68..=72 => {
            let seq = m.pick(rng);
            let snap = m.state(seq);
            m.swept.held.insert(seq, (info(seq, 0), snap.clone()));
            m.incremental.held.insert(seq, (info(seq, 0), snap));
            "hold"
        }
        73..=76 => {
            let cut = rng.next();
            let keep = |seq: u64| !(seq ^ cut).is_multiple_of(3);
            m.swept.held.retain(|seq, _| keep(*seq));
            m.incremental.retain_held(keep);
            m.sweep();
            "release holds"
        }
        77..=80 => {
            let mut bases = BTreeMap::new();
            for seq in m.swept.branch_bases.keys().copied().collect::<Vec<_>>() {
                if rng.below(2) == 0 {
                    bases.insert(seq, m.swept.branch_bases[&seq].clone());
                }
            }
            if rng.below(2) == 0 {
                let seq = m.pick(rng);
                bases.insert(seq, (info(seq, 0), m.state(seq)));
            }
            m.swept.branch_bases = bases.clone();
            m.incremental.set_branch_bases(bases);
            m.sweep();
            "branch bases"
        }
        81..=84 => {
            // a fence pins the replay suffix it covers, as `pin_replay_fence`
            // promotes it
            let seq = m.pick(rng);
            let ttl = (rng.below(2) == 0).then(|| m.now + 1 + rng.below(80) as i64);
            m.fences.push((seq, ttl));
            m.publish_fences();
            for s in seq..=m.head {
                let state = if s == m.head {
                    Some(m.state(s))
                } else {
                    m.incremental.get(s)
                };
                if let Some(state) = state {
                    m.swept
                        .replay_held
                        .entry(s)
                        .or_insert((info(s, 0), state.clone()));
                    m.incremental
                        .replay_held
                        .entry(s)
                        .or_insert((info(s, 0), state));
                }
            }
            "fence"
        }
        85..=87 => {
            if !m.fences.is_empty() {
                let i = rng.below(m.fences.len() as u64) as usize;
                if rng.below(2) == 0 {
                    m.fences.remove(i);
                } else {
                    // advance: the floor moves up, never down
                    let (seq, ttl) = m.fences[i];
                    m.fences[i] = ((seq + 1 + rng.below(4)).min(m.head), ttl);
                }
                m.publish_fences();
            }
            m.retrim();
            "release or advance fence"
        }
        88..=92 => {
            let r = match rng.below(5) {
                0 => Retention::default(),
                1 => Retention {
                    keep_commits: Some(rng.below(16)),
                    ..Default::default()
                },
                2 => Retention {
                    keep_age_ms: Some(rng.below(300)),
                    ..Default::default()
                },
                3 => Retention {
                    keep_commits: Some(1 + rng.below(6)),
                    keep_age_ms: Some(rng.below(150)),
                    max_bytes: None,
                },
                _ => Retention {
                    keep_commits: Some(1 + rng.below(40)),
                    ..Default::default()
                },
            };
            m.set_retention(r);
            "retention change"
        }
        93..=95 => {
            m.now += rng.below(400) as i64;
            m.retrim();
            "upkeep"
        }
        _ => {
            if m.head > 2 {
                let to = m.head - 1 - rng.below(2);
                m.rewind(to);
            }
            "head moved back"
        }
    }
}

/// Random publications interleaved with every way an owner of a past state comes and
/// goes: pins, source holds, branch bases, replay fences that expire or advance,
/// retention changes between count, age and off, stamped commits whose timestamps go
/// backwards, and a head moved back. The incremental history agrees with the full sweep
/// after every step.
#[test]
fn incremental_trim_matches_the_full_sweep_through_every_owner_change() {
    let base = model_base();
    for seed in 1..=24u64 {
        let mut rng = Rng(0x9e37_79b9_7f4a_7c15 ^ seed.wrapping_mul(0x2545_f491_4f6c_dd1d));
        let retention = Retention {
            keep_commits: Some(1 + rng.below(12)),
            keep_age_ms: None,
            max_bytes: None,
        };
        let mut m = Model::new(base.clone(), retention);
        let mut pins = 0u64;
        for step in 0..400 {
            let op = random_step(&mut m, &mut rng, &mut pins, false);
            m.check(step, op);
        }
    }
}

/// Count-only retention at a steadily advancing head retires exactly one window state
/// and one binding per publication, and a pin, a source hold and a branch base keep the
/// original binding of the commit they own after the window has passed it.
#[test]
fn count_retention_retires_only_the_evicted_commit_and_owners_keep_their_bindings() {
    let mut m = Model::new(
        model_base(),
        Retention {
            keep_commits: Some(4),
            ..Default::default()
        },
    );
    let mut rng = Rng(42);
    for _ in 0..10 {
        m.publish(&mut rng, false);
    }
    // own commits 7, 8 and 9 (inside the window) by a pin, a hold and a branch base
    m.incremental.configurations.insert(7, binding(7));
    m.incremental.configurations.insert(8, binding(8));
    m.incremental.configurations.insert(9, binding(9));
    m.swept.configurations.insert(7, binding(7));
    m.swept.configurations.insert(8, binding(8));
    m.swept.configurations.insert(9, binding(9));
    for h in [&mut m.swept, &mut m.incremental] {
        let state = h.get(7).unwrap();
        h.pins.insert("p".into(), (pin(7), state));
    }
    let held = m.state(8);
    m.swept.held.insert(8, (info(8, 0), held.clone()));
    m.incremental.held.insert(8, (info(8, 0), held));
    let base = m.state(9);
    m.swept.branch_bases.insert(9, (info(9, 0), base.clone()));
    m.incremental
        .set_branch_bases(BTreeMap::from([(9, (info(9, 0), base))]));
    for step in 0..40 {
        let before: BTreeSet<u64> = m.incremental.window.iter().map(|s| s.commit).collect();
        m.publish(&mut rng, false);
        m.check(step, "publish");
        let after: BTreeSet<u64> = m.incremental.window.iter().map(|s| s.commit).collect();
        assert_eq!(
            after.len(),
            3,
            "the window keeps the three states before the head"
        );
        assert!(before.difference(&after).count() <= 1);
    }
    for seq in [7, 8, 9] {
        assert_eq!(m.incremental.configurations.get(&seq), Some(&binding(seq)));
        assert!(m.incremental.get(seq).is_some());
    }
    assert!(m.incremental.remove_pin("p").is_some());
    m.swept.pins.remove("p");
    m.incremental.retain_held(|_| false);
    m.swept.held.clear();
    m.incremental.set_branch_bases(BTreeMap::new());
    m.swept.branch_bases.clear();
    m.sweep();
    m.check(40, "owners released");
    for seq in [7, 8, 9] {
        assert!(!m.incremental.configurations.contains_key(&seq));
    }
}

/// The model test under age and combined retention: half the commits are stamped out
/// of order, the clock steps back, the catalog ring drops its oldest commits and the
/// policy moves between age, count and off, beside every owner change. The age index
/// retires exactly the states the full sweep retires.
#[test]
fn incremental_age_trim_matches_the_full_sweep_through_skew_and_owner_changes() {
    let base = model_base();
    for seed in 1..=32u64 {
        let mut rng = Rng(0x51_7cc1_b727_220a ^ seed.wrapping_mul(0x9e37_79b9_7f4a_7c15));
        let retention = match rng.below(3) {
            0 => Retention {
                keep_age_ms: Some(rng.below(300)),
                ..Default::default()
            },
            1 => Retention {
                keep_commits: Some(1 + rng.below(8)),
                keep_age_ms: Some(rng.below(200)),
                max_bytes: None,
            },
            _ => Retention {
                keep_commits: Some(rng.below(3)),
                keep_age_ms: Some(20 + rng.below(400)),
                max_bytes: None,
            },
        };
        let mut m = Model::new(base.clone(), retention);
        let mut pins = 0u64;
        for step in 0..500 {
            let op = random_step(&mut m, &mut rng, &mut pins, true);
            m.check(step, op);
        }
    }
}

/// Clock skew: a commit stamped before its predecessors expires the state before it
/// out of the middle of the window, one stamped in the future keeps its predecessor
/// past its neighbours, and a clock that steps back brings back nothing. Each step
/// agrees with the full sweep and keeps every retained commit's original binding.
#[test]
fn age_trim_retires_out_of_order_states_from_the_middle_of_the_window() {
    for keep_commits in [None, Some(2)] {
        let mut m = Model::new(
            model_base(),
            Retention {
                keep_commits,
                keep_age_ms: Some(100),
                max_bytes: None,
            },
        );
        let window = |m: &Model| {
            m.incremental
                .window
                .iter()
                .map(|s| s.commit)
                .collect::<Vec<_>>()
        };
        // commits 1..=4 ten milliseconds apart
        for i in 1..=4 {
            m.publish_at(1_000 + 10 * i, 1_000 + 10 * i, true);
            m.check(i as usize, "publish");
        }
        // commit 5 is stamped long ago: state 4 stopped being the head before the cutoff
        m.publish_at(1_050, 0, true);
        m.check(5, "stamped in the past");
        assert!(window(&m).contains(&4), "the head's timestamp is the clock");
        m.publish_at(1_060, 1_060, true);
        m.check(6, "publish");
        assert_eq!(
            window(&m),
            vec![0, 1, 2, 3, 5],
            "state 4 left from the middle"
        );
        assert!(!m.incremental.configurations.contains_key(&4));
        // commit 7 is stamped in the future: state 6 outlives its neighbours
        m.publish_at(1_070, 50_000, true);
        m.publish_at(1_080, 1_080, true);
        m.check(8, "stamped in the future");
        m.publish_at(1_300, 1_300, true);
        m.check(9, "the clock moved on");
        // state 6 waits for commit 7's timestamp, and state 8 for the head's, which is
        // the clock
        let expected = vec![6, 8];
        assert_eq!(window(&m), expected);
        // the clock steps back: the states that left stay gone
        m.now = 900;
        m.retrim();
        m.check(10, "clock stepped back");
        assert_eq!(window(&m), expected);
        m.publish_at(910, 910, true);
        m.check(11, "publish after the step back");
        for (seq, b) in &m.incremental.configurations {
            assert_eq!(*b, binding(*seq));
        }
    }
}

/// The entries one publication's history upkeep inspects with `retained` states in the
/// window under age retention, alone or beside a count, where each publication expires
/// exactly one state, beside 16 pins. Also checks that each round retires exactly the
/// expected state and nothing else.
fn age_upkeep_work(retained: u64, keep_commits: Option<u64>) -> usize {
    let base = model_base();
    let mut m = MemHistory::default();
    m.retention = Retention {
        keep_commits,
        keep_age_ms: Some(retained),
        max_bytes: None,
    };
    let state = |seq: u64| {
        let mut s = mem_history::past(&base);
        s.commit = seq;
        Arc::new(s)
    };
    // commit c is stamped at c ms and the clock reads the head, so age keeps the
    // `retained` states before the head
    let kept = retained.max(keep_commits.map_or(0, |n| n - 1));
    for seq in 0..kept {
        m.window.push_back(state(seq));
        m.configurations.insert(seq, binding(seq));
    }
    for p in 0..16u64 {
        m.pins.insert(format!("p{p}"), (pin(p * 3), state(p * 3)));
    }
    let mut head = kept;
    m.configurations.insert(head, binding(head));
    let ts = |s: u64| Some(s as i64);
    // settle the window and build the age index first
    m.trim(head, head as i64, &ts);
    m.show_head(head);
    assert_eq!(m.window.len() as u64, kept);
    let mut work = Vec::new();
    for _ in 0..64 {
        let prev = head;
        head += 1;
        let before = m.inspected;
        let oldest = m.window.front().unwrap().commit;
        m.window.push_back(state(prev));
        m.trim(head, head as i64, &ts);
        m.configurations.insert(head, binding(head));
        m.trim_configurations(head);
        m.show_head(head);
        work.push(m.inspected - before);
        assert_eq!(m.window.len() as u64, kept, "one state in, one out");
        assert_eq!(m.window.front().unwrap().commit, oldest + 1);
        assert_eq!(m.window.back().unwrap().commit, prev);
    }
    assert_eq!(m.configurations, m.swept_configurations());
    work.into_iter().max().unwrap()
}

/// Age retention, alone and with a count on either side of it, inspects the same few
/// entries per publication with 100K retained commits as with 1K, where the full sweep
/// read every retained state.
#[test]
fn age_retention_upkeep_work_does_not_grow_with_the_retained_window() {
    for count in [None, Some(0.5), Some(2.0)] {
        let keep = |retained: u64| count.map(|f: f64| (retained as f64 * f) as u64);
        let small = age_upkeep_work(1_000, keep(1_000));
        let medium = age_upkeep_work(50_000, keep(50_000));
        let large = age_upkeep_work(100_000, keep(100_000));
        assert_eq!(small, medium, "count {count:?}");
        assert_eq!(small, large, "count {count:?}");
        // the index step (one state indexed, the catalog check, the expired state and
        // the first kept key, the head's predecessor), then three releases that each
        // scan the 16 pins
        assert!(
            small <= 5 + 3 * (1 + 16),
            "{small} entries inspected, count {count:?}"
        );
    }
}

// ------------------------------------------------------------- the store path ------

fn preparation() -> crate::access::Preparation {
    crate::access::Preparation::new(Control::none(), 64 << 20).unwrap()
}

fn insert(s: &Store, n: u64) {
    let mut t = s.write_with(CommitKind::Update, Default::default());
    let q = Quad::new(
        NamedNode::new(format!("urn:s{n}")).unwrap(),
        NamedNode::new("urn:p").unwrap(),
        NamedNode::new("urn:o").unwrap(),
        GraphName::DefaultGraph,
    );
    let ids = t.encode_quad(&q, &mut Default::default()).unwrap();
    assert!(t.insert(ids).unwrap());
    t.commit().unwrap();
}

fn bump(s: &Store, n: u64) {
    for _ in 0..n {
        insert(s, s.head_commit().seq + 1);
    }
}

fn mem(s: &Store) -> parking_lot::MutexGuard<'_, MemHistory> {
    s.mem_history.as_ref().unwrap().lock()
}

/// The store's binding map is what the full sweep would keep.
fn assert_exact(s: &Store) {
    let m = mem(s);
    assert_eq!(m.configurations, m.swept_configurations());
}

fn bound_store(retention: Retention) -> Store {
    let s = Store::in_memory(StoreOptions::default());
    s.activate_memory_configuration_history(&preparation())
        .unwrap();
    s.set_retention(retention).unwrap();
    s
}

/// Pins, branch bases and source holds keep the data and the original binding of the
/// commit they own after the window has passed it, overlapping owners keep it until
/// the last of them goes, and each release drops the binding at once instead of at a
/// later sweep.
#[test]
fn overlapping_owners_keep_the_original_binding_until_the_last_goes() {
    let s = bound_store(Retention {
        keep_commits: Some(3),
        ..Default::default()
    });
    bump(&s, 4);
    let target = s.head_commit().seq;
    let original = s.configuration_binding_at(target, &preparation()).unwrap();
    assert!(original.configuration().is_some());
    // three owners of one commit: a pin, a branch based on it and a source hold
    s.create_snapshot("keep", &At::Commit(target), None)
        .unwrap();
    s.create_snapshot("also", &At::Commit(target), None)
        .unwrap();
    let dev = s.create_branch("dev", &BranchOptions::default()).unwrap();
    let hold = uuid::Uuid::from_u128(1);
    s.acquire_hold(
        OwnerKind::Evidence,
        hold,
        &[CommitRef {
            branch_id: s.dataset_id(),
            seq: target,
        }],
    )
    .unwrap();
    bump(&s, 10);
    assert_exact(&s);
    let at = |s: &Store| s.configuration_binding_at(target, &preparation()).unwrap();
    assert_eq!(at(&s), original);
    assert!(
        s.snapshot_at(&At::Commit(target), &Default::default())
            .is_ok()
    );

    assert!(s.delete_snapshot("keep").unwrap());
    assert_eq!(at(&s), original, "a second pin still owns the commit");
    assert!(s.delete_snapshot("also").unwrap());
    assert_eq!(
        at(&s),
        original,
        "the hold and the branch base still own it"
    );
    assert_exact(&s);
    s.release_holds(OwnerKind::Evidence, &[hold]).unwrap();
    assert_exact(&s);
    assert_eq!(at(&s), original, "the branch base still owns it");
    assert!(mem(&s).configurations.contains_key(&target));
    assert_eq!(dev.name, "dev");
    s.delete_branch_with(
        "dev",
        &DeleteOptions {
            release_holds: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert_exact(&s);
    assert!(
        !mem(&s).configurations.contains_key(&target),
        "the last owner's release drops the binding without another publication"
    );
}

#[test]
fn oversized_age_preserves_unpinned_memory_history() {
    let s = Store::in_memory(StoreOptions::default());
    s.set_retention(Retention {
        keep_age_ms: Some(u64::MAX),
        ..Default::default()
    })
    .unwrap();
    bump(&s, 3);
    s.history_tick().unwrap();
    let retained: Vec<_> = mem(&s).window.iter().map(|w| w.commit).collect();
    assert_eq!(retained, [0, 1, 2]);
}

#[test]
fn oversized_schedule_interval_does_not_rotate_an_existing_pin() {
    let s = Store::in_memory(StoreOptions::default());
    let now = crate::commit::now_ms();
    s.set_clock(Arc::new(move || now));
    s.set_schedules(vec![crate::history::Schedule {
        prefix: "archive-".into(),
        every_ms: u64::MAX,
        keep_last: 1,
    }])
    .unwrap();
    let first = s.history_tick().unwrap().created;
    assert_eq!(first.len(), 1);
    bump(&s, 1);
    s.set_clock(Arc::new(move || now + 60_000));
    let next = s.history_tick().unwrap();
    assert!(next.created.is_empty());
    assert!(next.rotated.is_empty());
    assert_eq!(s.snapshots()[0].name, first[0]);
}

/// A pin that expires releases its binding with it.
#[test]
fn an_expired_pin_releases_its_binding() {
    let s = bound_store(Retention {
        keep_commits: Some(2),
        ..Default::default()
    });
    s.set_clock(Arc::new(|| 1_000_000));
    bump(&s, 3);
    let target = s.head_commit().seq;
    s.create_snapshot_with("brief", &At::Commit(target), None, Some(1_000_500))
        .unwrap();
    bump(&s, 5);
    assert!(mem(&s).configurations.contains_key(&target));
    assert!(s.mem_expire(1_000_100).is_empty());
    assert_eq!(s.mem_expire(1_000_600), vec!["brief".to_string()]);
    assert_exact(&s);
    assert!(!mem(&s).configurations.contains_key(&target));
}

/// A replay fence keeps its suffix and the suffix's bindings while it is live; once it
/// expires or is released, the next trim retires exactly what it alone kept.
#[test]
fn replay_fence_expiry_and_release_retire_only_what_the_fence_kept() {
    let clock = Arc::new(AtomicI64::new(1_000_000));
    let s = bound_store(Retention {
        keep_commits: Some(2),
        ..Default::default()
    });
    let c = clock.clone();
    s.set_clock(Arc::new(move || c.load(Ordering::SeqCst)));
    bump(&s, 3);
    let from = s.head_commit().seq;
    let fence = uuid::Uuid::from_u128(9);
    s.pin_replay_fence(
        fence,
        crate::history::ReplayDomain::History,
        "fence:test",
        from,
        None,
        Some(500),
    )
    .unwrap();
    let originals: Vec<(u64, ConfigurationBinding)> = (from..from + 6)
        .map(|seq| {
            if seq > from {
                insert(&s, seq);
            }
            (
                seq,
                s.configuration_binding_at(seq, &preparation()).unwrap(),
            )
        })
        .collect();
    bump(&s, 4);
    assert_exact(&s);
    for (seq, b) in &originals {
        assert_eq!(
            s.configuration_binding_at(*seq, &preparation()).unwrap(),
            *b
        );
    }
    // the fence expires: the next publication trims what it alone kept
    clock.fetch_add(1_000, Ordering::SeqCst);
    bump(&s, 1);
    assert_exact(&s);
    let head = s.head_commit().seq;
    {
        let m = mem(&s);
        assert!(m.replay_held.is_empty());
        let kept: Vec<u64> = m.configurations.keys().copied().collect();
        assert_eq!(kept, vec![head - 1, head]);
    }
    let _ = s.release_replay_fence(fence);
    assert_exact(&s);
}

/// Shrinking, widening, switching to age and turning retention off retire exactly what
/// the new policy no longer keeps.
#[test]
fn retention_policy_changes_retire_exactly_what_the_new_policy_drops() {
    let clock = Arc::new(AtomicI64::new(5_000_000));
    let s = bound_store(Retention {
        keep_commits: Some(20),
        ..Default::default()
    });
    let c = clock.clone();
    s.set_clock(Arc::new(move || c.fetch_add(10, Ordering::SeqCst)));
    bump(&s, 30);
    let head = s.head_commit().seq;
    assert_eq!(mem(&s).configurations.len(), 20);
    let pinned = head - 15;
    s.create_snapshot("mid", &At::Commit(pinned), None).unwrap();
    for keep in [5, 12, 1] {
        s.set_retention(Retention {
            keep_commits: Some(keep),
            ..Default::default()
        })
        .unwrap();
        assert_exact(&s);
    }
    s.set_retention(Retention {
        keep_age_ms: Some(35),
        ..Default::default()
    })
    .unwrap();
    bump(&s, 6);
    assert_exact(&s);
    s.set_retention(Retention::default()).unwrap();
    bump(&s, 1);
    assert_exact(&s);
    let head = s.head_commit().seq;
    let kept: Vec<u64> = mem(&s).configurations.keys().copied().collect();
    assert_eq!(
        kept,
        vec![pinned, head],
        "only the pin and the head stay bound"
    );
}

/// The owner and window entries one publication's history upkeep inspects with
/// `retained` commits in the window, beside 16 pins: the trim, the configuration step
/// and the release of the replaced head.
fn history_upkeep_work(retained: u64) -> usize {
    let base = model_base();
    let mut m = MemHistory::default();
    m.retention = Retention {
        keep_commits: Some(retained),
        ..Default::default()
    };
    let state = |seq: u64| {
        let mut s = mem_history::past(&base);
        s.commit = seq;
        Arc::new(s)
    };
    for seq in 0..retained {
        m.window.push_back(state(seq));
        m.configurations.insert(seq, binding(seq));
    }
    for p in 0..16u64 {
        m.pins.insert(format!("p{p}"), (pin(p * 3), state(p * 3)));
    }
    let mut head = retained;
    m.configurations.insert(head, binding(head));
    let ts = |_: u64| None;
    // settle the window at the head first, so every measured round evicts one state
    m.trim(head, 0, &ts);
    m.show_head(head);
    let mut work = Vec::new();
    for _ in 0..64 {
        let prev = head;
        head += 1;
        let before = m.inspected;
        m.window.push_back(state(prev));
        m.trim(head, 0, &ts);
        m.configurations.insert(head, binding(head));
        m.trim_configurations(head);
        m.show_head(head);
        work.push(m.inspected - before);
    }
    assert_eq!(m.window.len() as u64, retained - 1);
    assert_eq!(m.configurations, m.swept_configurations());
    work.into_iter().max().unwrap()
}

/// Publication's history upkeep inspects the same few entries with 100K retained
/// commits as with 1K, where the full sweep inspected every one of them.
#[test]
fn publication_history_upkeep_work_does_not_grow_with_the_retained_window() {
    let small = history_upkeep_work(1_000);
    let medium = history_upkeep_work(50_000);
    let large = history_upkeep_work(100_000);
    assert_eq!(small, medium);
    assert_eq!(small, large);
    // the evicted state and the first kept one, then three releases (the evicted
    // commit, the old configuration head and the replaced head) that each scan the
    // 16 pins
    assert!(small <= 2 + 3 * (1 + 16), "{small} entries inspected");
}

/// The same check through real publications of an in-memory store with configuration
/// history on: a commit inspects as many history entries with 4K retained commits as
/// with 200.
#[test]
fn store_publication_work_does_not_grow_with_the_retained_window() {
    let s = bound_store(Retention {
        keep_commits: Some(1_000_000),
        ..Default::default()
    });
    let work = |s: &Store| {
        (0..50)
            .map(|_| {
                let before = mem(s).inspected;
                insert(s, s.head_commit().seq + 1);
                mem(s).inspected - before
            })
            .max()
            .unwrap()
    };
    bump(&s, 200);
    let small = work(&s);
    bump(&s, 3_800);
    assert!(mem(&s).window.len() >= 4_000);
    assert!(mem(&s).configurations.len() >= 4_000);
    let large = work(&s);
    assert_eq!(small, large);
    assert!(small <= 8, "{small} entries inspected");
}

/// Publications under age retention, alone and with a count, inspect as many history
/// entries with 4K retained commits as with 200, and every retained commit keeps its
/// data and its original configuration binding.
#[test]
fn store_age_retention_work_does_not_grow_and_keeps_data_and_bindings() {
    for keep_commits in [None, Some(3)] {
        // a commit's time is at least its parent's, and the root took the wall clock
        let clock = Arc::new(AtomicI64::new(crate::commit::now_ms() + 1_000_000));
        let s = bound_store(Retention {
            keep_commits,
            keep_age_ms: Some(1_000_000_000),
            max_bytes: None,
        });
        let c = clock.clone();
        s.set_clock(Arc::new(move || c.fetch_add(1, Ordering::SeqCst)));
        let mut originals = BTreeMap::new();
        let mut publish = |s: &Store| {
            let seq = s.head_commit().seq + 1;
            let before = mem(s).inspected;
            insert(s, seq);
            let work = mem(s).inspected - before;
            originals.insert(
                seq,
                s.configuration_binding_at(seq, &preparation()).unwrap(),
            );
            work
        };
        for _ in 0..200 {
            publish(&s);
        }
        let small = (0..50).map(|_| publish(&s)).max().unwrap();
        for _ in 0..3_800 {
            publish(&s);
        }
        assert!(mem(&s).window.len() >= 4_000);
        let large = (0..50).map(|_| publish(&s)).max().unwrap();
        assert_eq!(small, large, "count {keep_commits:?}");
        assert!(
            small <= 10,
            "{small} entries inspected, count {keep_commits:?}"
        );
        assert_exact(&s);

        // shorten the age so a steady window remains, then check the retained states
        s.set_retention(Retention {
            keep_commits,
            keep_age_ms: Some(400),
            max_bytes: None,
        })
        .unwrap();
        assert_exact(&s);
        for _ in 0..50 {
            let before = mem(&s).window.len();
            let work = publish(&s);
            // one state in, `left` out
            let left = before + 1 - mem(&s).window.len();
            assert!(
                work <= 10 + 2 * left,
                "{work} entries inspected to retire {left} states"
            );
        }
        assert_exact(&s);
        let head = s.head_commit().seq;
        let retained: Vec<u64> = mem(&s).window.iter().map(|w| w.commit).collect();
        assert!(!retained.is_empty() && retained.len() < 400);
        assert_eq!(*retained.last().unwrap(), head - 1);
        let head_quads = s.snapshot().len();
        for seq in retained {
            let (snap, _) = s
                .snapshot_at(&At::Commit(seq), &Default::default())
                .unwrap();
            assert_eq!(snap.commit, seq);
            // every commit inserts one quad
            assert_eq!(snap.len(), head_quads - (head - seq), "commit {seq}'s data");
            assert_eq!(
                s.configuration_binding_at(seq, &preparation()).unwrap(),
                originals[&seq],
                "commit {seq} keeps its original binding"
            );
        }
    }
}

/// Many named pins of distinct bound commits that expire on one tick release their
/// bindings in one pass: the work is linear in the pins, where a release per pin
/// scanned the remaining pins each time.
#[test]
fn pins_that_expire_together_release_their_bindings_in_one_pass() {
    const PINS: u64 = 4_000;
    let base = model_base();
    let mut m = MemHistory::default();
    let state = |seq: u64| {
        let mut s = mem_history::past(&base);
        s.commit = seq;
        Arc::new(s)
    };
    let head = 2 * PINS;
    for seq in 0..=head {
        m.configurations.insert(seq, binding(seq));
    }
    m.trim_configurations(head);
    m.show_head(head);
    for seq in 0..2 * PINS {
        // the even commits expire, the odd ones stay
        let expires = if seq % 2 == 0 { 100 } else { 10_000 };
        let mut p = pin(seq);
        p.expires_ms = Some(expires);
        m.pins.insert(format!("p{seq:05}"), (p, state(seq)));
    }
    // one expiring commit is also a source hold's, and keeps its binding
    m.held.insert(4, (info(4, 0), state(4)));
    let before = m.inspected;
    let gone = m.expire_pins(500);
    let work = m.inspected - before;
    assert_eq!(gone.len() as u64, PINS);
    assert_eq!(m.pins.len() as u64, PINS);
    assert_eq!(m.configurations, m.swept_configurations());
    assert!(m.configurations.contains_key(&4));
    assert!(!m.configurations.contains_key(&2));
    assert!(m.configurations.contains_key(&3));
    let n = 2 * PINS as usize;
    assert!(work <= 12 * n, "{work} entries inspected for {n} pins");
}

/// An explicit evidence read of commit `seq` on `s`: its pinned evidence configuration
/// is available only while the commit keeps its original binding.
fn evidence_read_is_bound(s: &Store, seq: u64) -> bool {
    let origin = s
        .snapshot()
        .history_origin
        .as_ref()
        .expect("resident history origin")
        .upgrade()
        .expect("live history origin");
    let (snapshot, _held) = origin
        .snapshot_at_commit(seq, &preparation())
        .unwrap()
        .expect("the commit is retained");
    assert_eq!(snapshot.commit, seq);
    !matches!(
        snapshot.pinned_evidence,
        Some(crate::access::triples::evidence::EvidenceConfig::Unavailable(_))
    )
}

/// A fork that captured a commit only a named pin keeps holds the commit's original
/// binding while it initializes: the pin deleted meanwhile leaves the binding to the
/// branch base, and an explicit evidence read of the commit on the upstream succeeds.
#[test]
fn a_fork_keeps_the_captured_binding_while_its_pin_is_deleted() {
    let s = bound_store(Retention {
        keep_commits: Some(2),
        ..Default::default()
    });
    bump(&s, 3);
    let target = s.head_commit().seq;
    let original = s.configuration_binding_at(target, &preparation()).unwrap();
    assert!(original.configuration().is_some());
    s.create_snapshot("keep", &At::Commit(target), None)
        .unwrap();
    bump(&s, 5);
    assert!(evidence_read_is_bound(&s, target));
    let deleted = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let d = deleted.clone();
    s.set_failpoint(
        "memory-branch-indexes",
        Some(Arc::new(move |store: &Store| {
            if !d.swap(true, Ordering::SeqCst) {
                assert!(store.delete_snapshot("keep").unwrap());
            }
        })),
    );
    s.create_branch(
        "dev",
        &BranchOptions {
            at: At::Commit(target),
            ..Default::default()
        },
    )
    .unwrap();
    s.set_failpoint("memory-branch-indexes", None);
    assert!(
        deleted.load(Ordering::SeqCst),
        "the pin went during the fork"
    );
    assert!(s.snapshots().is_empty());
    assert_exact(&s);
    assert!(mem(&s).branch_bases.contains_key(&target));
    assert_eq!(
        s.configuration_binding_at(target, &preparation()).unwrap(),
        original
    );
    assert!(evidence_read_is_bound(&s, target));
}

/// With `keep_commits: 1`, the head that a publication is replacing stays bound until
/// the snapshot swap: a pin of it deleted after the trim, followed by a source hold
/// that captures the still-live state, leaves the held commit with its binding.
#[test]
fn the_replaced_head_stays_bound_until_the_snapshot_swap() {
    let s = bound_store(Retention {
        keep_commits: Some(1),
        ..Default::default()
    });
    bump(&s, 2);
    let target = s.head_commit().seq;
    let original = s.configuration_binding_at(target, &preparation()).unwrap();
    assert!(original.configuration().is_some());
    s.create_snapshot("head", &At::Commit(target), None)
        .unwrap();
    let hold = uuid::Uuid::from_u128(5);
    let fired = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let f = fired.clone();
    s.set_failpoint(
        "memory-past-remembered",
        Some(Arc::new(move |store: &Store| {
            if f.swap(true, Ordering::SeqCst) {
                return;
            }
            // history is trimmed for the new head, and the target is still live
            assert_eq!(store.snapshot().commit, target);
            assert!(store.delete_snapshot("head").unwrap());
            store
                .acquire_hold(
                    OwnerKind::Evidence,
                    hold,
                    &[CommitRef {
                        branch_id: store.dataset_id(),
                        seq: target,
                    }],
                )
                .unwrap();
        })),
    );
    insert(&s, target + 1);
    s.set_failpoint("memory-past-remembered", None);
    assert!(fired.load(Ordering::SeqCst));
    assert_eq!(s.head_commit().seq, target + 1);
    assert!(mem(&s).held.contains_key(&target));
    assert_exact(&s);
    assert_eq!(
        s.configuration_binding_at(target, &preparation()).unwrap(),
        original
    );
    assert!(evidence_read_is_bound(&s, target));
    s.release_holds(OwnerKind::Evidence, &[hold]).unwrap();
    assert_exact(&s);
    assert!(!mem(&s).configurations.contains_key(&target));
}

// ----------------------------------------------------- quiet-host timing ------
//
// Wall-clock comparisons of samples taken at different times flake on a shared host,
// so these run only on request (`--ignored`) on a quiet one. The work-count tests above
// carry the default suite's check.

/// The median time of one publication's history upkeep with `retained` commits in the
/// window: the trim and the configuration step of `remember_past` and
/// `publish_configured`, on a history whose window and binding map hold `retained`
/// commits with a few pins beside them.
fn history_upkeep_median(retained: u64, rounds: usize, incremental: bool) -> Duration {
    let base = model_base();
    let mut m = MemHistory::default();
    m.retention = Retention {
        keep_commits: Some(retained),
        ..Default::default()
    };
    let state = |seq: u64| {
        let mut s = mem_history::past(&base);
        s.commit = seq;
        Arc::new(s)
    };
    for seq in 0..retained {
        m.window.push_back(state(seq));
        m.configurations.insert(seq, binding(seq));
    }
    for p in 0..16u64 {
        m.pins.insert(format!("p{p}"), (pin(p * 3), state(p * 3)));
    }
    let mut head = retained;
    m.configurations.insert(head, binding(head));
    m.trim_configurations(head);
    m.show_head(head);
    let ts = |_: u64| None;
    let mut samples = Vec::with_capacity(rounds);
    for _ in 0..rounds {
        let prev = head;
        head += 1;
        let snap = state(prev);
        let started = Instant::now();
        m.window.push_back(snap);
        if incremental {
            m.trim(head, 0, &ts);
            m.configurations.insert(head, binding(head));
            m.trim_configurations(head);
            m.show_head(head);
        } else {
            swept_trim(&mut m, head, 0, &ts);
            m.configurations.insert(head, binding(head));
            swept_configurations(&mut m, head);
        }
        samples.push(started.elapsed());
    }
    // a count of `retained` keeps the states of the `retained - 1` commits before the head
    assert_eq!(m.window.len() as u64, retained - 1);
    samples.sort();
    samples[samples.len() / 2]
}

/// Publication's history upkeep costs the same with 100K retained commits as with 1K,
/// where the full sweep grows with the window.
#[test]
#[ignore = "wall-clock timing: run on a quiet host"]
fn publication_history_upkeep_does_not_grow_with_the_retained_window() {
    let small = history_upkeep_median(1_000, 2_000, true);
    let medium = history_upkeep_median(50_000, 2_000, true);
    let large = history_upkeep_median(100_000, 2_000, true);
    let swept_large = history_upkeep_median(100_000, 21, false);
    eprintln!(
        "history upkeep median: 1K {small:?}, 50K {medium:?}, 100K {large:?}; full sweep at 100K {swept_large:?}"
    );
    // a generous bound for shared test hosts: an O(N) step is 100 times slower at 100K
    let bound = small.max(Duration::from_micros(2)) * 8;
    assert!(medium <= bound, "50K: {medium:?} against 1K: {small:?}");
    assert!(large <= bound, "100K: {large:?} against 1K: {small:?}");
    assert!(
        swept_large > large * 10,
        "the full sweep at 100K ({swept_large:?}) is the cost removed ({large:?})"
    );
}

/// The same check through real publications of an in-memory store with configuration
/// history on: a commit with 20K retained commits costs about what one with 1K does.
#[test]
#[ignore = "wall-clock timing: run on a quiet host"]
fn store_publication_latency_does_not_grow_with_the_retained_window() {
    let s = bound_store(Retention {
        keep_commits: Some(1_000_000),
        ..Default::default()
    });
    let measure = |s: &Store| {
        let mut samples: Vec<Duration> = (0..300)
            .map(|_| {
                let n = s.head_commit().seq + 1;
                let started = Instant::now();
                insert(s, n);
                started.elapsed()
            })
            .collect();
        samples.sort();
        samples[samples.len() / 2]
    };
    bump(&s, 1_000);
    let small = measure(&s);
    bump(&s, 19_000);
    assert!(mem(&s).window.len() >= 20_000);
    assert!(mem(&s).configurations.len() >= 20_000);
    let large = measure(&s);
    eprintln!("publication median: 1K retained {small:?}, 20K retained {large:?}");
    assert!(
        large <= small * 3,
        "20K retained: {large:?} against 1K retained: {small:?}"
    );
}

#[test]
fn age_trim_bulk_middle_eviction_full_expiry_and_disable_cleanup() {
    let base = model_base();
    let state = |seq: u64| {
        let mut s = mem_history::past(&base);
        s.commit = seq;
        Arc::new(s)
    };
    let mut m = MemHistory::default();
    m.retention = Retention {
        keep_commits: Some(50),
        ..Default::default()
    };
    let mut times = BTreeMap::new();
    for seq in 0..40u64 {
        m.window.push_back(state(seq));
        // Alternate old and fresh timestamps so >8 non-adjacent middle states expire at once.
        let t = if seq > 0 && seq < 35 && seq % 2 == 1 {
            100
        } else {
            10_000
        };
        times.insert(seq + 1, t);
    }
    let ts = |s: u64| times.get(&s).copied();
    // Switch count-only window to age-only: already-expired states are retired directly
    // without being inserted into the age index, and >8 middle states leave via linear merge.
    m.retention = Retention {
        keep_commits: None,
        keep_age_ms: Some(500),
        ..Default::default()
    };
    let mut reference = MemHistory::default();
    reference.retention = m.retention;
    for s in &m.window {
        reference.window.push_back(Arc::clone(s));
    }
    m.trim(40, 10_200, &ts);
    swept_trim(&mut reference, 40, 10_200, &ts);
    let actual: Vec<u64> = m.window.iter().map(|s| s.commit).collect();
    let expected: Vec<u64> = reference.window.iter().map(|s| s.commit).collect();
    assert_eq!(actual, expected);
    assert!(actual.len() < 40 && !actual.is_empty());

    // Advance past every remaining timestamp: full-window expiry clears the index in one pass.
    m.trim(40, 50_000, &ts);
    swept_trim(&mut reference, 40, 50_000, &ts);
    assert!(m.window.is_empty());
    assert!(reference.window.is_empty());

    // Disabling age retention frees the expiry scratch buffer.
    m.retention = Retention::default();
    m.trim(40, 50_000, &ts);
    assert_eq!(m.age_scratch_capacity(), 0);
}
