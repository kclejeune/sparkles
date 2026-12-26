//! Reading and recovering a family's order stay within the memory that they admit.
use super::caller_allocations::{measure_caller_moving_realloc, serial};
use oxrdf::{GraphName, NamedNode, Quad};
use sparkles_core::{
    Error, Result,
    access::Preparation,
    commit::{CommitInfo, CommitKind},
    replication::compute_changes_hash,
    replication::v2::{
        AnchorKind, Body, DataCommit, EnvelopeV2, EventV2, FormerIdentity, IdentityMap,
        SettingsUpdate, StreamCut, TermEvidence, TermStart,
    },
    store::DiffOp,
    store::family_log::{FamilyLog, Found, read_journal, recover},
    task::Control,
};
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use uuid::Uuid;

const MIB: u64 = 1 << 20;

/// The file's read buffer, paths and error texts, which no budget counts.
const SLACK: u64 = 64 << 10;

/// Run `operation` under each budget, in MiB. Whether it finishes or is refused, its heap
/// never grows past the budget. The first `refused` budgets are too small and the rest are
/// enough. The caller holds [`serial`] from before its fixtures, whose allocations would
/// otherwise count in the window of another test.
fn stays_within<T>(budgets: &[u64], refused: usize, operation: impl Fn(&Preparation) -> Result<T>) {
    for (i, budget) in budgets.iter().map(|b| b * MIB).enumerate() {
        let preparation = Preparation::new(Control::none(), budget).unwrap();
        let (result, window) = measure_caller_moving_realloc(|| operation(&preparation));
        let peak = window.global_peak_delta as u64;
        assert!(peak <= budget + SLACK, "{peak} bytes under {budget}");
        match result {
            Ok(_) => assert!(i >= refused, "{budget} bytes were enough"),
            Err(Error::BudgetExceeded(_)) => assert!(i < refused, "{budget} bytes were refused"),
            Err(e) => panic!("{e}"),
        }
    }
}

fn genesis() -> StreamCut {
    StreamCut::genesis(Uuid::from_u128(0x51), Uuid::from_u128(0xd1)).unwrap()
}

fn settings(files: BTreeMap<String, Option<Vec<u8>>>) -> EnvelopeV2 {
    let event = EventV2::SettingsUpdate(SettingsUpdate {
        previous_tag: String::new(),
        tag: "a".into(),
        files,
        prefixes: BTreeMap::new(),
        managed: None,
        evidence: None,
    });
    EnvelopeV2::new(genesis().next_header().unwrap(), event, Body::None).unwrap()
}

/// A cut after `n` promotions of main, and the term start of the next one.
fn long_ancestry(n: u64) -> (StreamCut, EnvelopeV2) {
    let mut cut = genesis();
    let mut identities = IdentityMap::genesis(cut.dataset_id);
    identities.predecessor = [7; 32];
    identities.members[0].former = (1..=n)
        .map(|i| FormerIdentity {
            id: Uuid::from_u128(0x1_0000 + u128::from(i)),
            end: 0,
            end_stream_pos: i,
        })
        .collect();
    cut.lineage = identities.digest().unwrap();
    cut.stream_pos = n + 5;
    cut.marker_pos = n + 1;
    cut.record_hash = [1; 32];
    cut.anchor = AnchorKind::Chain;
    cut.term = Some(TermEvidence {
        decision: [2; 32],
        identities: identities.clone(),
    });
    cut.check().unwrap();

    let new_id = Uuid::from_u128(0xd2);
    let identities = identities.promoted(new_id, 0, cut.stream_pos).unwrap();
    let mut header = cut.next_header().unwrap();
    header.dataset_id = new_id;
    header.lineage = identities.digest().unwrap();
    let term = TermStart {
        previous_dataset_id: cut.dataset_id,
        fork_pos: cut.stream_pos,
        fork_hash: cut.record_hash,
        decision: TermStart::local_decision(
            cut.stream_id,
            cut.dataset_id,
            cut.stream_pos,
            cut.record_hash,
            header.lineage,
        ),
        identities,
    };
    let env = EnvelopeV2::new(header, EventV2::TermStart(term), Body::None).unwrap();
    (cut, env)
}

fn install(path: &Path, cut: &StreamCut, event: &EnvelopeV2) {
    FamilyLog::install(path, cut, [event]).unwrap();
}

/// A payload of 4 MiB is held twice, in its frame and decoded.
#[test]
fn a_large_journal_event_is_held_twice() {
    let _lock = serial();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("family.log");
    let content = Some(vec![7; 4 << 20]);
    install(
        &path,
        &genesis(),
        &settings(BTreeMap::from([("queries.json".into(), content)])),
    );
    stays_within(&[1, 3, 5, 7, 9, 32], 4, |p| read_journal(&path, p));
}

/// Short entries take far more memory decoded than in their frame.
#[test]
fn a_journal_event_of_many_entries_is_admitted_as_it_grows() {
    let _lock = serial();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("family.log");
    let files = (0..50_000).map(|i| (format!("f{i}"), None)).collect();
    install(&path, &genesis(), &settings(files));
    assert!(std::fs::metadata(&path).unwrap().len() < MIB);
    stays_within(&[1, 2, 4, 16, 32], 3, |p| read_journal(&path, p));
}

/// The identities of a term start are decoded, checked and compared, and recovery keeps a
/// copy of them.
#[test]
fn a_long_ancestry_is_admitted_by_the_journal_and_by_recovery() {
    let _lock = serial();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("family.log");
    let (cut, term) = long_ancestry(20_000);
    install(&path, &cut, &term);
    stays_within(&[1, 2, 3, 16], 3, |p| read_journal(&path, p));

    let sources = [vec![Found::Event(Arc::new(term))]];
    let required = cut.stream_pos + 1;
    stays_within(&[1, 2, 3, 8], 3, |p| recover(&cut, &sources, required, p));
    // the cut alone needs less than the cut and the event
    stays_within(&[1, 3], 1, |p| recover(&cut, &[], 0, p));
}

/// Checking the quads of a data commit takes memory for each of them. Recovery refuses one
/// among the events before that, however large it is.
#[test]
fn a_data_commit_among_the_events_is_refused_before_its_quads_are_checked() {
    let _lock = serial();
    let node = |s: String| NamedNode::new(s).unwrap();
    let changes: Vec<_> = (0..20_000)
        .map(|i| {
            let quad = Quad::new(
                node(format!("http://example.org/s{i}")),
                node("http://example.org/p".into()),
                node("http://example.org/o".into()),
                GraphName::DefaultGraph,
            );
            (DiffOp::Add, quad)
        })
        .collect();
    let cut = genesis();
    let quads = changes.len() as u64;
    let event = EventV2::DataCommit(DataCommit {
        branch_id: cut.dataset_id,
        commit: CommitInfo {
            seq: 1,
            timestamp_ms: 1,
            kind: CommitKind::Update,
            inserted: quads,
            deleted: 0,
            quads,
            generation: 0,
            bulk: false,
            exact: true,
            reconstructed: false,
            default_graph: true,
            unvalidated: false,
        },
        next_bnode: 0,
        message: None,
        digest: None,
        merged_from: None,
        bnode_map: None,
        configuration: None,
        control: None,
        changes: compute_changes_hash(&changes),
    });
    let header = cut.next_header().unwrap();
    let commit = EnvelopeV2::new(header, event, Body::Changes(changes)).unwrap();
    let sources = [vec![Found::Event(Arc::new(commit))]];
    let preparation = Preparation::new(Control::none(), MIB).unwrap();
    let (result, window) =
        measure_caller_moving_realloc(|| recover(&cut, &sources, 1, &preparation));
    assert!(matches!(result, Err(Error::Corrupt(_))), "{result:?}");
    let peak = window.global_peak_delta as u64;
    assert!(peak <= SLACK, "{peak} bytes to refuse a data commit");
}
