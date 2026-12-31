//! Stateful checks of persistent branches, approved merges and snapshot isolation.
use oxrdf::{GraphName, NamedNode};
use proptest::{prelude::*, test_runner::RngSeed};
use sparkles_core::{
    branch::{
        BranchOptions, CommitRef, DeleteOptions, MAIN, MergeApproval, MergeOptions, MergeOutcome,
    },
    history::At,
    sparql::update::update,
    store::{CompactOptions, DiffOp, Snapshot, Store},
};
use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;
use uuid::Uuid;

#[test]
fn deleting_an_intermediate_merge_preserves_transitive_ancestry() {
    for (cold, retire) in [(false, false), (true, false), (true, true)] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("ds");
        let mut store = Store::open(&root, Default::default()).unwrap();
        for name in ["a", "b"] {
            store
                .create_branch(name, &BranchOptions::default())
                .unwrap();
        }
        update(
            &store,
            "INSERT DATA { <urn:s> <urn:p> <urn:v> }",
            &Default::default(),
        )
        .unwrap();
        for (src, dst) in [(MAIN, "b"), ("b", "a")] {
            assert!(matches!(
                store.merge(src, dst, &Default::default()).unwrap(),
                MergeOutcome::Merged(_)
            ));
        }
        if retire {
            let from_b = BranchOptions {
                from: "b".into(),
                ..Default::default()
            };
            store.create_branch("child", &from_b).unwrap();
            store
                .delete_branch_with(
                    "b",
                    &DeleteOptions {
                        force: true,
                        reparent: true,
                        ..Default::default()
                    },
                )
                .unwrap();
        }
        if cold {
            drop(store);
            store = Store::open(&root, Default::default()).unwrap();
        }
        store
            .delete_branch(if retire { "child" } else { "b" }, true)
            .unwrap();
        let table = sparkles_core::store::read_branch_table(&root)
            .unwrap()
            .unwrap();
        assert_eq!(table["format"], 9);
        let check = |s: &Store| {
            assert!(matches!(
                s.merge(MAIN, "a", &Default::default()).unwrap(),
                MergeOutcome::UpToDate(_)
            ));
        };
        check(&store);
        drop(store);
        check(&Store::open(&root, Default::default()).unwrap());
    }
}

#[test]
fn cold_deletion_archives_only_committed_merge_records() {
    use std::panic::{AssertUnwindSafe, catch_unwind};

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("ds");
    let store = Store::open(&root, Default::default()).unwrap();
    let id = store
        .create_branch("a", &BranchOptions::default())
        .unwrap()
        .id;
    update(
        &store,
        "INSERT DATA { <urn:s> <urn:p> <urn:v> }",
        &Default::default(),
    )
    .unwrap();
    assert!(matches!(
        store.merge(MAIN, "a", &Default::default()).unwrap(),
        MergeOutcome::Merged(_)
    ));
    update(
        &store,
        "INSERT DATA { <urn:t> <urn:p> <urn:v> }",
        &Default::default(),
    )
    .unwrap();
    let branch = store.branch("a").unwrap();
    let committed = branch.head_commit().seq;
    let log = branch.root().unwrap().join("merges.bin");
    let len = std::fs::metadata(&log).unwrap().len();
    branch.set_failpoint(
        "merge-recorded",
        Some(Arc::new(|_| panic!("crash before WAL commit"))),
    );
    assert!(
        catch_unwind(AssertUnwindSafe(|| store.merge(
            MAIN,
            "a",
            &Default::default()
        )))
        .is_err()
    );
    assert_eq!(std::fs::metadata(&log).unwrap().len(), 2 * len);
    drop(branch);
    drop(store);

    let store = Store::open(&root, Default::default()).unwrap();
    assert!(
        store
            .try_resident_branch(id, &Default::default())
            .unwrap()
            .is_none()
    );
    store.delete_branch("a", true).unwrap();
    drop(store);
    let table = sparkles_core::store::read_branch_table(&root)
        .unwrap()
        .unwrap();
    let merges = table["deleted"][0]["merges"].as_array().unwrap();
    assert_eq!(merges.len(), 1);
    assert_eq!(merges[0]["seq"], committed);
    Store::open(&root, Default::default()).unwrap();
}

// Copy a valid merge record to a different member. It names that member
// as its own parent, or predates its first possible commit.
fn misplaced_log(root: &std::path::Path, self_parent: bool) {
    let store = Store::open(root, Default::default()).unwrap();
    let donor = store
        .create_branch("donor", &BranchOptions::default())
        .unwrap();
    if self_parent {
        // The damaged member also needs its upstream's files and history.
        store
            .create_branch(
                "a",
                &BranchOptions {
                    from: "donor".into(),
                    ..Default::default()
                },
            )
            .unwrap();
    }
    let source = if self_parent { "a" } else { MAIN };
    update(
        &store.branch(source).unwrap(),
        "INSERT DATA { <urn:s> <urn:p> <urn:v> }",
        &Default::default(),
    )
    .unwrap();
    if !self_parent {
        store.create_branch("a", &BranchOptions::default()).unwrap();
    }
    assert!(matches!(
        store.merge(source, "donor", &Default::default()).unwrap(),
        MergeOutcome::Merged(_)
    ));
    let id = store.branch_id_of("a").unwrap();
    drop(store);
    let log = |id: Uuid| {
        root.join("branches")
            .join(id.to_string())
            .join("merges.bin")
    };
    std::fs::copy(log(donor.id), log(id)).unwrap();
}

#[test]
fn invalid_member_log_cannot_poison_the_branch_table_on_delete() {
    for self_parent in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("ds");
        misplaced_log(&root, self_parent);
        let store = Store::open(&root, Default::default()).unwrap();
        if self_parent {
            // Exercise archival from the resident merge cache as well as disk.
            drop(store.branch("a").unwrap());
        }
        let file = root.join("branches.json");
        let before = std::fs::read(&file).unwrap();
        assert!(matches!(
            store.delete_branch("a", true),
            Err(sparkles_core::error::Error::Corrupt(_))
        ));
        assert_eq!(std::fs::read(file).unwrap(), before);
        drop(store);
        Store::open(&root, Default::default())
            .unwrap()
            .branch_id_of("a")
            .unwrap();
    }
}

#[test]
fn startup_keeps_an_unreferenced_retired_branch_with_invalid_history() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("ds");
    misplaced_log(&root, true);
    // Simulate startup after the last dependent disappeared.
    let path = root.join("branches.json");
    let mut table = sparkles_core::store::read_branch_table(&root)
        .unwrap()
        .unwrap();
    let retired = table["branches"].take();
    assert_eq!(retired[0]["name"], "donor");
    assert_eq!(retired[1]["name"], "a");
    let branches = root.join("branches");
    let upstream = branches.join(retired[0]["id"].as_str().unwrap());
    let member = branches.join(retired[1]["id"].as_str().unwrap());
    let log = std::fs::read(member.join("merges.bin")).unwrap();
    table["branches"] = serde_json::json!([]);
    table["retired"] = retired.clone();
    table["format"] = 2.into();
    std::fs::write(path, serde_json::to_vec_pretty(&table).unwrap()).unwrap();
    let check_retired = |store: &Store| {
        assert_eq!(std::fs::read(member.join("merges.bin")).unwrap(), log);
        assert!(upstream.is_dir());
        assert!(store.branch_id_of("a").is_err());
        assert!(store.branch_id_of("donor").is_err());
        let table = sparkles_core::store::read_branch_table(&root)
            .unwrap()
            .unwrap();
        assert_eq!(table["retired"], retired);
    };
    let store = Store::open(&root, Default::default()).unwrap();
    check_retired(&store);
    let parent = store
        .create_branch("other", &BranchOptions::default())
        .unwrap();
    let healthy = store
        .create_branch(
            "healthy",
            &BranchOptions {
                from: "other".into(),
                ..Default::default()
            },
        )
        .unwrap();
    store
        .delete_branch_with(
            "other",
            &DeleteOptions {
                force: true,
                reparent: true,
                ..Default::default()
            },
        )
        .unwrap();
    // Both retired leaves are now candidates, but only "other" can be pruned.
    store.delete_branch("healthy", false).unwrap();
    check_retired(&store);
    drop(store);
    let store = Store::open(&root, Default::default()).unwrap();
    check_retired(&store);
    for entry in [parent, healthy] {
        assert!(store.branch_id_of(&entry.name).is_err());
        assert!(!branches.join(entry.id.to_string()).exists());
    }
}

#[test]
fn deleted_common_merge_base_is_gone_before_and_after_reopen() {
    use Action::{Delete, Fork, Merge, Reopen};
    run(&[
        Fork(0), // b starts from main
        Action::Write(1, Write::Add, Quad { cell: 1, value: 1 }),
        Merge(1, 1, false), // a into main
        Merge(1, 0, false), // a into b
        Delete(0),          // a was the common second parent
        Merge(0, 0, false),
        Reopen,
        Merge(1, 0, false),
    ]);
}

// Two graphs share subjects and a predicate. A cell can hold several objects.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
struct Quad {
    cell: u8,
    value: u8,
}

impl Quad {
    fn rdf(self) -> oxrdf::Quad {
        let iri = |name: &str| NamedNode::new(format!("urn:{name}")).unwrap();
        oxrdf::Quad::new(
            iri(&format!("s{}", self.cell / 2)),
            iri("p"),
            iri(&format!("v{}", self.value)),
            if self.cell.is_multiple_of(2) {
                GraphName::DefaultGraph
            } else {
                iri("g").into()
            },
        )
    }
}

type Quads = BTreeSet<Quad>;

fn check_snapshot(snapshot: &Snapshot, expected: &Quads) {
    let mut actual = BTreeSet::new();
    snapshot
        .for_each_quad(|ids| {
            let quad = snapshot.quad_to_terms(ids).unwrap();
            assert!(actual.insert(quad.to_string()), "duplicate {quad}");
            Ok(())
        })
        .unwrap();
    assert_eq!(
        actual,
        expected.iter().map(|q| q.rdf().to_string()).collect()
    );
}

fn apply(store: &Store, before: &Quads, after: &Quads) {
    let mut txn = store.write();
    let mut labels = Default::default();
    for quad in before.difference(after) {
        let ids = txn.encode_quad(&quad.rdf(), &mut labels).unwrap();
        assert!(txn.delete(ids).unwrap());
    }
    for quad in after.difference(before) {
        let ids = txn.encode_quad(&quad.rdf(), &mut labels).unwrap();
        assert!(txn.insert(ids).unwrap());
    }
    txn.commit().unwrap();
}

// The hook runs after building the new generation and before publishing it.
// The scoped writer must commit inside this window, independent of scheduling.
fn compact(store: &Store, before: &Quads, after: &Quads) {
    let pin = store.snapshot();
    let (old, new) = (before.clone(), after.clone());
    store.set_failpoint(
        "compact-built",
        Some(Arc::new({
            let pin = pin.clone();
            move |branch| {
                std::thread::scope(|scope| {
                    let writer = scope.spawn(|| apply(branch, &old, &new));
                    check_snapshot(&pin, &old);
                    writer.join().unwrap();
                    check_snapshot(&pin, &old);
                    check_snapshot(&branch.snapshot(), &new);
                });
            }
        })),
    );
    let report = store
        .compact_with(&CompactOptions::new().with_threads(1))
        .unwrap();
    store.set_failpoint("compact-built", None);
    assert_eq!(report.abandoned, None);
    assert_eq!(report.caught_up_commits, 1);
    check_snapshot(&pin, before);
    check_snapshot(&store.snapshot(), after);
}

type Name = &'static str;
const NAMES: [Name; 4] = [MAIN, "a", "b", "c"];

// A fork shares the exact commit until its first write. Each later commit
// includes itself and both parents' histories, even for a fast-forward merge.
struct Commit {
    at: CommitRef,
    ancestors: BTreeSet<usize>,
    data: Quads,
}

struct Model {
    ids: HashMap<Name, Uuid>,
    parents: HashMap<Uuid, Uuid>,
    heads: HashMap<Name, usize>,
    commits: Vec<Commit>,
    pins: Vec<(Arc<Snapshot>, usize)>,
    reviewed: Option<(Name, Name, MergeOptions)>,
}

impl Model {
    fn new(store: &Store) -> Self {
        let id = store.dataset_id();
        Self {
            ids: HashMap::from([(MAIN, id)]),
            parents: HashMap::new(),
            heads: HashMap::from([(MAIN, 0)]),
            commits: vec![Commit {
                at: CommitRef {
                    branch_id: id,
                    seq: 0,
                },
                ancestors: BTreeSet::from([0]),
                data: Quads::new(),
            }],
            pins: Vec::new(),
            reviewed: None,
        }
    }

    fn head(&self, name: Name) -> &Commit {
        &self.commits[self.heads[name]]
    }

    fn record(&mut self, name: Name, data: Quads, second: Option<Name>) {
        let prev = self.head(name);
        let mut ancestors = prev.ancestors.clone();
        if let Some(source) = second {
            ancestors.extend(&self.head(source).ancestors);
        }
        let index = self.commits.len();
        ancestors.insert(index);
        self.commits.push(Commit {
            at: CommitRef {
                branch_id: self.ids[name],
                seq: prev.at.seq + 1,
            },
            ancestors,
            data,
        });
        self.heads.insert(name, index);
    }

    fn check(&self, store: &Store) {
        let listed = store.listed_branch_names();
        assert_eq!(listed.len(), self.ids.len());
        for name in NAMES {
            let Some(id) = self.ids.get(name) else {
                continue;
            };
            assert_eq!(listed[id], name);
            let branch = store.branch(name).unwrap();
            let snap = branch.snapshot();
            assert_eq!(branch.dataset_id(), *id);
            assert_eq!(snap.commit, self.head(name).at.seq, "{name}");
            check_snapshot(&snap, &self.head(name).data);
        }
        for (pin, index) in &self.pins {
            check_snapshot(pin, &self.commits[*index].data);
        }
    }

    // Replay the last approval once a write or name reuse invalidates it.
    // A changed target head alone does not invalidate a source review.
    fn check_review(&mut self, store: &Store) {
        let Some((source, target, opts)) = &self.reviewed else {
            return;
        };
        let (Some(src), Some(dst)) = (self.ids.get(source), self.ids.get(target)) else {
            return;
        };
        let expected = if Some(*src) != opts.expect_source_id || Some(*dst) != opts.expect_target_id
        {
            "precondition-failed"
        } else if Some(self.head(source).at.seq) != opts.expect_source {
            "head-moved"
        } else {
            return;
        };
        assert_eq!(
            store.merge(source, target, opts).unwrap_err().code(),
            expected
        );
        self.reviewed = None;
    }

    // A deleted upstream stays on disk only while a descendant needs it.
    fn directories(&self) -> BTreeSet<Uuid> {
        let mut required = BTreeSet::new();
        for &id in self.ids.values() {
            let mut cur = id;
            while let Some(parent) = self.parents.get(&cur) {
                required.insert(cur);
                cur = *parent;
            }
        }
        required
    }

    fn reopen(&mut self, store: Store) -> Store {
        self.pins.clear();
        let root = store.root().unwrap().to_owned();
        drop(store);
        let store = Store::open(&root, Default::default()).unwrap();
        self.check(&store);
        for name in NAMES {
            if !self.ids.contains_key(name) {
                assert_eq!(store.branch(name).err().unwrap().code(), "no-such-branch");
            }
        }
        let mut actual = BTreeSet::new();
        let branches = root.join("branches");
        if branches.exists() {
            for dir in std::fs::read_dir(branches).unwrap() {
                let dir = dir.unwrap();
                assert!(dir.file_type().unwrap().is_dir());
                actual.insert(dir.file_name().to_str().unwrap().parse::<Uuid>().unwrap());
            }
        }
        assert_eq!(actual, self.directories());
        store
    }

    fn fork(&mut self, store: &Store, from: Name, name: Name) {
        let opts = BranchOptions {
            from: from.into(),
            ..Default::default()
        };
        let info = store.create_branch(name, &opts).unwrap();
        assert!(self.parents.insert(info.id, self.ids[from]).is_none());
        self.ids.insert(name, info.id);
        self.heads.insert(name, self.heads[from]);
    }

    fn delete(&mut self, store: &Store, name: Name) {
        store
            .delete_branch_with(
                name,
                &DeleteOptions {
                    force: true,
                    reparent: true,
                    ..Default::default()
                },
            )
            .unwrap();
        self.ids.remove(name);
        self.heads.remove(name);
        assert_eq!(store.branch(name).err().unwrap().code(), "no-such-branch");
    }

    fn diff(&self, store: &Store, from: Name, to: Name) {
        let diff = store
            .branch_diff(from, &At::Head, to, &At::Head, &Default::default())
            .unwrap();
        let a = &self.head(from).data;
        let b = &self.head(to).data;
        let expected: BTreeSet<_> = a
            .difference(b)
            .map(|q| (DiffOp::Remove, q.rdf().to_string()))
            .chain(b.difference(a).map(|q| (DiffOp::Add, q.rdf().to_string())))
            .collect();
        assert_eq!(diff.len(), expected.len());
        assert_eq!(
            diff.iter()
                .map(|(op, q)| (op, q.to_string()))
                .collect::<BTreeSet<_>>(),
            expected
        );
    }

    fn merge(&mut self, store: &Store, source: Name, target: Name, review: bool) {
        let src = self.head(source);
        let dst = self.head(target);
        // The newest common commit in creation order is a maximal common
        // ancestor. Select it explicitly only for criss-cross histories.
        let common = src
            .ancestors
            .intersection(&dst.ancestors)
            .copied()
            .collect::<BTreeSet<_>>();
        let base = &self.commits[*common.last().unwrap()];
        let mut opts = MergeOptions::default();
        if !common.is_subset(&base.ancestors) {
            opts.base = Some(base.at);
        }
        if base.at.branch_id != self.ids[MAIN] && !self.directories().contains(&base.at.branch_id) {
            // A removed second parent remains an ancestor, even though its
            // data is no longer available to compute the three-way merge.
            let maximal: BTreeSet<_> = common
                .iter()
                .filter(|&&i| {
                    !common
                        .iter()
                        .any(|&j| i != j && self.commits[j].ancestors.contains(&i))
                })
                .map(|&i| self.commits[i].at)
                .collect();
            assert_eq!(
                store
                    .merge_base(source, target)
                    .unwrap()
                    .into_iter()
                    .collect::<BTreeSet<_>>(),
                maximal
            );
            assert_eq!(
                store.merge(source, target, &opts).unwrap_err().code(),
                "merge-base-gone"
            );
            self.check(store);
            return;
        }
        let (next, conflicts) = three_way(&base.data, &src.data, &dst.data);
        let up_to_date = base.at == src.at;
        if review {
            govern(store, target, true);
            if !up_to_date && conflicts == 0 {
                assert_eq!(
                    store.merge(source, target, &opts).unwrap_err().code(),
                    "change-request-required"
                );
                self.check(store);
            }
            opts.expect_source_id = Some(self.ids[source]);
            opts.expect_target_id = Some(self.ids[target]);
            opts.expect_source = Some(src.at.seq);
            opts.approval = Some(MergeApproval {
                request: "cr-1".into(),
            });
        }
        match store.merge(source, target, &opts).unwrap() {
            MergeOutcome::UpToDate(_) => assert!(up_to_date),
            MergeOutcome::Conflicts(report) => {
                assert_ne!(conflicts, 0);
                assert_eq!(report.conflicts, conflicts);
            }
            MergeOutcome::Merged(report) => {
                assert!(!up_to_date);
                assert_eq!(conflicts, 0);
                assert_eq!(report.fast_forward, base.at == dst.at);
                self.record(target, next, Some(source));
            }
        }
        if review {
            self.reviewed = Some((source, target, opts));
            govern(store, target, false);
        }
    }
}

fn govern(store: &Store, name: Name, required: bool) {
    if required {
        store.set_branch_protected(name, true).unwrap();
    }
    store
        .set_change_requests(name, required, None, &Default::default())
        .unwrap();
    assert_eq!(store.change_requests(name).unwrap(), required);
    if !required {
        store.set_branch_protected(name, false).unwrap();
    }
}

fn three_way(base: &Quads, src: &Quads, dst: &Quads) -> (Quads, u64) {
    let mut merged = dst.clone();
    let mut conflicts = 0;
    for cell in 0..CELLS {
        let values = |data: &Quads| {
            data.iter()
                .filter(|q| q.cell == cell)
                .copied()
                .collect::<Quads>()
        };
        let (original, theirs, ours) = (values(base), values(src), values(dst));
        if ours == original {
            merged.retain(|q| q.cell != cell);
            merged.extend(theirs);
        } else if theirs != original && theirs != ours {
            conflicts += 1;
        }
    }
    (merged, conflicts)
}

const CELLS: u8 = 6;

#[derive(Debug, Clone, Copy)]
enum Write {
    Add,
    Delete,
    Replace,
    Sparql,
    Compact,
}

impl Model {
    fn write(&mut self, store: &Store, name: Name, op: Write, q: Quad) {
        let before = &self.head(name).data;
        let mut next = before.clone();
        match op {
            Write::Add => {
                next.insert(q);
            }
            Write::Delete => {
                if !next.remove(&q) {
                    next.pop_first();
                }
            }
            Write::Replace => {
                next.retain(|other| other.cell != q.cell);
                next.insert(q);
            }
            Write::Sparql | Write::Compact => {
                if !next.remove(&q) {
                    next.insert(q);
                }
            }
        }
        if &next == before {
            return;
        }
        let branch = store.branch(name).unwrap();
        match op {
            Write::Compact => compact(&branch, before, &next),
            Write::Sparql => {
                let verb = if next.contains(&q) {
                    "INSERT"
                } else {
                    "DELETE"
                };
                let rdf = q.rdf();
                let triple = format!("{} {} {}", rdf.subject, rdf.predicate, rdf.object);
                let data = match rdf.graph_name {
                    GraphName::DefaultGraph => triple,
                    graph => format!("GRAPH {graph} {{ {triple} }}"),
                };
                update(
                    &branch,
                    &format!("{verb} DATA {{ {data} }}"),
                    &Default::default(),
                )
                .unwrap();
            }
            _ => apply(&branch, before, &next),
        }
        self.record(name, next, None);
    }
}

#[derive(Debug, Clone, Copy)]
enum Action {
    Fork(u8),
    Write(u8, Write, Quad),
    Pin(u8),
    Diff(u8, u8),
    Merge(u8, u8, bool),
    Delete(u8),
    Reopen,
}

fn action() -> impl Strategy<Value = Action> {
    let write = prop_oneof![
        Just(Write::Add),
        Just(Write::Delete),
        Just(Write::Replace),
        Just(Write::Sparql),
        Just(Write::Compact)
    ];
    let choice = 0u8..12;
    prop_oneof![
        3 => choice.clone().prop_map(Action::Fork),
        10 => (choice.clone(), write, 0..CELLS, 0u8..4)
            .prop_map(|(n, op, cell, value)| Action::Write(n, op, Quad { cell, value })),
        2 => choice.clone().prop_map(Action::Pin),
        2 => (choice.clone(), choice.clone()).prop_map(|(a, b)| Action::Diff(a, b)),
        4 => (choice.clone(), choice.clone(), any::<bool>()).prop_map(|(a, b, r)| Action::Merge(a, b, r)),
        2 => choice.prop_map(Action::Delete),
        1 => Just(Action::Reopen),
    ]
}

// Resolve indices against live names in a fixed order so shrinking a trace
// never requires discarding actions that depended on a removed fork.
fn run(actions: &[Action]) {
    let dir = tempfile::tempdir().unwrap();
    let mut store = Store::open(&dir.path().join("ds"), Default::default()).unwrap();
    let mut model = Model::new(&store);
    model.write(&store, MAIN, Write::Add, Quad { cell: 0, value: 0 });
    model.fork(&store, MAIN, "a");
    model.check(&store);
    for &action in actions {
        let live: Vec<_> = NAMES
            .into_iter()
            .filter(|n| model.ids.contains_key(n))
            .collect();
        let pick = |i: u8| live[i as usize % live.len()];
        let other =
            |i: u8, j: u8| live[(i as usize + 1 + j as usize % (live.len() - 1)) % live.len()];
        match action {
            Action::Write(n, op, q) => model.write(&store, pick(n), op, q),
            Action::Pin(n) => {
                let name = pick(n);
                model
                    .pins
                    .push((store.branch(name).unwrap().snapshot(), model.heads[name]));
            }
            Action::Reopen => store = model.reopen(store),
            Action::Fork(i) => {
                if let Some(name) = NAMES.into_iter().find(|n| !model.ids.contains_key(n)) {
                    model.fork(&store, pick(i), name);
                } else {
                    model.diff(&store, pick(i), other(i, 0));
                }
            }
            _ if live.len() == 1 => model.fork(&store, MAIN, "a"),
            Action::Diff(i, j) => model.diff(&store, pick(i), other(i, j)),
            Action::Merge(i, j, r) => model.merge(&store, pick(i), other(i, j), r),
            Action::Delete(i) => model.delete(&store, other(0, i)),
        }
        model.check_review(&store);
        model.check(&store);
    }
    drop(model.reopen(store));
    dir.close().unwrap();
}

#[test]
fn reviewed_merges_and_retired_upstreams() {
    use Action::{Delete, Diff, Fork, Merge, Pin, Reopen};
    let write = |n, op, cell, value| Action::Write(n, op, Quad { cell, value });
    run(&[
        Pin(1),
        write(1, Write::Sparql, 1, 1),
        Merge(1, 0, true), // fast-forward
        write(0, Write::Replace, 0, 2),
        write(1, Write::Compact, 1, 1),
        Merge(1, 0, true), // independent changes in two graphs
        write(0, Write::Replace, 2, 2),
        write(1, Write::Replace, 2, 3),
        Merge(1, 0, true), // conflicting changes to one cell
        Diff(1, 0),
        Fork(1),
        Delete(0), // b still needs a
        Reopen,
        Fork(0),   // reuse a
        Delete(1), // b was the last dependent
        Reopen,
    ]);
}

fn config() -> ProptestConfig {
    let mut config = ProptestConfig::default();
    if std::env::var_os("PROPTEST_CASES").is_none() {
        // Each trace syncs several real branch stores and always reopens.
        config.cases = 5;
    }
    if config.rng_seed == RngSeed::Random {
        config.rng_seed = RngSeed::Fixed(0x5a17_2026);
    }
    config
}

proptest! {
    #![proptest_config(config())]
    #[test]
    fn branch_compaction(actions in prop::collection::vec(action(), 8..25)) {
        run(&actions);
    }
}
