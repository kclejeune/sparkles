//! Branches and merges: the acceptance examples of F09 at the library level.

use super::*;
use crate::branch::{
    BranchOptions, CommitRef, ConflictScope, MAIN, MergeOptions, MergeOutcome, Resolution, Take,
};
use crate::history::At;
use std::collections::BTreeSet;

const XSD_INT: &str = "http://www.w3.org/2001/XMLSchema#integer";

pub(super) fn int(n: i64) -> String {
    format!("\"{n}\"^^<{XSD_INT}>")
}

/// Apply lines `+<s> <p> <o> .` and `-…` (N-Quads) in one commit. Blank-node labels of
/// stored nodes (`_:b…`) name them; others are new nodes scoped to the call.
pub(super) fn apply(s: &Store, lines: &str) -> Receipt {
    let mut t = s.write();
    let mut labels = std::collections::HashMap::new();
    for line in lines.lines().map(str::trim).filter(|l| !l.is_empty()) {
        let (op, rest) = line.split_at(1);
        let q = oxttl::NQuadsParser::new()
            .for_slice(rest.as_bytes())
            .next()
            .expect("a quad")
            .expect("valid N-Quads");
        // a stored node's label names it; other labels make new nodes
        for b in [&q.subject]
            .into_iter()
            .filter_map(|s| match s {
                NamedOrBlankNode::BlankNode(b) => Some(b.clone()),
                _ => None,
            })
            .chain(match &q.object {
                Term::BlankNode(b) => Some(b.clone()),
                _ => None,
            })
        {
            if let Some(id) = parse_bnode_label(b.as_str()) {
                labels.insert(b.as_str().to_string(), id);
            }
        }
        let ids = t.encode_quad(&q, &mut labels).unwrap();
        match op {
            "+" => {
                t.insert(ids).unwrap();
            }
            "-" => {
                t.delete(ids).unwrap();
            }
            _ => panic!("bad op {op}"),
        }
    }
    t.commit().unwrap()
}

pub(super) fn dump_snap(snap: &Snapshot) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    snap.for_each_quad(|q| {
        out.insert(crate::annotations::nquads_line(
            &snap.quad_to_terms(q).unwrap(),
        ));
        Ok(())
    })
    .unwrap();
    out
}

pub(super) fn dump(s: &Store) -> BTreeSet<String> {
    dump_snap(&s.snapshot())
}

pub(super) fn has(s: &Store, needle: &str) -> bool {
    dump(s).iter().any(|l| l.contains(needle))
}

pub(super) fn setup() -> (tempfile::TempDir, Store) {
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(&dir.path().join("ds"), StoreOptions::default()).unwrap();
    apply(&s, &format!("+<urn:a> <urn:age> {} .", int(30)));
    apply(&s, "+<urn:b> <urn:name> \"B\" .");
    (dir, s)
}

pub(super) fn merge(s: &Store, src: &str, tgt: &str, o: &MergeOptions) -> MergeOutcome {
    s.merge(src, tgt, o).unwrap()
}

pub(super) fn merged(o: MergeOutcome) -> crate::branch::MergeReport {
    match o {
        MergeOutcome::Merged(r) => r,
        o => panic!("not merged: {o:?}"),
    }
}

pub(super) fn code(e: &Error) -> &'static str {
    match e {
        Error::Branch(b) => b.code,
        e => panic!("not a branch error: {e}"),
    }
}

#[test]
fn a1_create_and_isolate() {
    let (dir, s) = setup();
    let info = s.create_branch("dev", &BranchOptions::default()).unwrap();
    assert_eq!(info.from.as_ref().unwrap().seq, 2);
    assert!(info.storage.linked);
    let bdir = dir.path().join("ds/branches").join(info.id.to_string());
    assert!(bdir.join("gen-0001/link.json").exists());
    assert!(
        !bdir.join("gen-0001/meta.json").exists(),
        "no index is built"
    );
    let dev = s.branch("dev").unwrap();
    assert_eq!(dump(&dev), dump(&s));
    // the branch reads main's index files through the same cached blocks
    let (a, b) = (dev.snapshot(), s.snapshot());
    for (x, y) in a.generation.perms.iter().zip(b.generation.perms.iter()) {
        assert_eq!(x.uid, y.uid);
    }
    assert!(Arc::ptr_eq(dev.cache(), s.cache()));
    assert_eq!(apply(&dev, "+<urn:c> <urn:p> <urn:x> .").commit.seq, 3);
    assert_eq!(apply(&s, "+<urn:d> <urn:p> <urn:x> .").commit.seq, 3);
    assert!(has(&s, "urn:d") && !has(&s, "urn:c"));
    assert!(has(&dev, "urn:c") && !has(&dev, "urn:d"));
    let log = s
        .branch_commits("dev", CommitRange::Latest, 10)
        .unwrap()
        .into_iter()
        .map(|c| (c.commit.seq, c.branch.unwrap()))
        .collect::<Vec<_>>();
    assert_eq!(
        log,
        vec![
            (3, "dev".to_string()),
            (2, "main".into()),
            (1, "main".into()),
            (0, "main".into())
        ]
    );
    // a reopen replays the inherited segment and the branch's own log
    let (main_dump, dev_dump) = (dump(&s), dump(&dev));
    drop(dev);
    drop(s);
    let s = Store::open(&dir.path().join("ds"), StoreOptions::default()).unwrap();
    assert_eq!(dump(&s), main_dump);
    assert_eq!(dump(&s.branch("dev").unwrap()), dev_dump);
    assert_eq!(s.branches().unwrap().len(), 2);
}

#[test]
fn a3_fast_forward_and_up_to_date() {
    let (_dir, s) = setup();
    s.create_branch("dev", &BranchOptions::default()).unwrap();
    let dev = s.branch("dev").unwrap();
    apply(&dev, "+<urn:c> <urn:p> <urn:x> .");
    let p = s.preview_merge("dev", "main", &Default::default()).unwrap();
    assert!(p.fast_forward);
    assert_eq!(p.inserted, 1);
    let r = merged(merge(&s, "dev", "main", &Default::default()));
    let c = r.commit.unwrap().commit;
    assert_eq!((c.seq, c.kind), (3, CommitKind::Merge));
    assert_eq!(dump(&s), dump(&dev));
    let m = s.merge_record(3).unwrap();
    assert_eq!(m.source.seq, 3);
    assert_eq!(m.source.branch_id, dev.dataset_id());
    assert!(matches!(
        merge(&s, "dev", "main", &Default::default()),
        MergeOutcome::UpToDate(_)
    ));
    assert_eq!(s.head_commit().seq, 3);
}

#[test]
fn a4_clean_three_way_merge() {
    let (_dir, s) = setup();
    s.create_branch("dev", &BranchOptions::default()).unwrap();
    let dev = s.branch("dev").unwrap();
    apply(&dev, "+<urn:c> <urn:p> <urn:x> .");
    apply(&s, "+<urn:d> <urn:p> <urn:x> .");
    let only = MergeOptions {
        ff_only: true,
        ..Default::default()
    };
    assert_eq!(
        code(&s.merge("dev", "main", &only).unwrap_err()),
        "not-fast-forward"
    );
    let dev_before = dump(&dev);
    let r = merged(merge(&s, "dev", "main", &Default::default()));
    assert!(!r.fast_forward);
    assert_eq!(r.base.as_ref().unwrap().seq, 2);
    assert_eq!(r.base.as_ref().unwrap().branch.as_deref(), Some("main"));
    for x in ["urn:a", "urn:b", "urn:c", "urn:d"] {
        assert!(has(&s, x), "{x}");
    }
    assert_eq!(dump(&dev), dev_before);
}

pub(super) fn a5_state() -> (tempfile::TempDir, Store) {
    let (dir, s) = setup();
    s.create_branch("dev", &BranchOptions::default()).unwrap();
    let dev = s.branch("dev").unwrap();
    apply(
        &s,
        &format!(
            "-<urn:a> <urn:age> {} .\n+<urn:a> <urn:age> {} .",
            int(30),
            int(31)
        ),
    );
    apply(
        &dev,
        &format!(
            "-<urn:a> <urn:age> {} .\n+<urn:a> <urn:age> {} .",
            int(30),
            int(32)
        ),
    );
    drop(dev);
    (dir, s)
}

pub(super) fn ages(s: &Store) -> Vec<String> {
    dump(s)
        .into_iter()
        .filter(|l| l.contains("urn:age"))
        .map(|l| l.split('"').nth(1).unwrap().to_string())
        .collect()
}

#[test]
fn a5_cell_conflicts_and_resolutions() {
    let (_dir, s) = a5_state();
    let head = s.head_commit().seq;
    let MergeOutcome::Conflicts(c) = merge(&s, "dev", "main", &Default::default()) else {
        panic!("expected conflicts");
    };
    assert_eq!(c.conflicts, 1);
    assert_eq!(c.cells[0].base, vec![int(30)]);
    assert_eq!(c.cells[0].ours, vec![int(31)]);
    assert_eq!(c.cells[0].theirs, vec![int(32)]);
    assert_eq!(c.cells[0].subject, "<urn:a>");
    assert_eq!(c.cells[0].predicate.as_deref(), Some("<urn:age>"));
    assert_eq!(s.head_commit().seq, head, "nothing is committed");

    for (o, want) in [
        (
            MergeOptions {
                on_conflict: Some(Take::Theirs),
                ..Default::default()
            },
            vec!["32"],
        ),
        (
            MergeOptions {
                resolutions: vec![Resolution {
                    graph: GraphName::DefaultGraph,
                    subject: Some(Term::NamedNode(named("urn:a"))),
                    predicate: Some(named("urn:age")),
                    take: Take::Objects(vec![Term::Literal(oxrdf::Literal::new_typed_literal(
                        "33",
                        named(XSD_INT),
                    ))]),
                }],
                ..Default::default()
            },
            vec!["33"],
        ),
        (
            MergeOptions {
                on_conflict: Some(Take::Union),
                ..Default::default()
            },
            vec!["31", "32"],
        ),
        (
            MergeOptions {
                scope: ConflictScope::Quad,
                ..Default::default()
            },
            vec!["31", "32"],
        ),
        (
            MergeOptions {
                on_conflict: Some(Take::Ours),
                ..Default::default()
            },
            vec!["31"],
        ),
        (
            MergeOptions {
                on_conflict: Some(Take::Base),
                ..Default::default()
            },
            vec!["30"],
        ),
    ] {
        let (_d, s) = a5_state();
        let r = merged(merge(&s, "dev", "main", &o));
        assert_eq!(ages(&s), want);
        assert_eq!(r.conflicts_found, u64::from(o.scope != ConflictScope::Quad));
    }
    // both sides making the same change do not conflict
    let (_d, s) = setup();
    s.create_branch("dev", &BranchOptions::default()).unwrap();
    let change = format!(
        "-<urn:a> <urn:age> {} .\n+<urn:a> <urn:age> {} .",
        int(30),
        int(31)
    );
    apply(&s, &change);
    apply(&s.branch("dev").unwrap(), &change);
    let r = merged(merge(&s, "dev", "main", &Default::default()));
    assert_eq!(r.conflicts_found, 0);
    // a merge commit is made even with no net change
    assert_eq!(r.commit.unwrap().commit.inserted, 0);
    assert_eq!(ages(&s), vec!["31"]);
}

#[test]
fn a6_subject_scope() {
    let (_dir, s) = setup();
    apply(&s, "+<urn:a> <urn:name> \"A\" .");
    s.create_branch("dev", &BranchOptions::default()).unwrap();
    let dev = s.branch("dev").unwrap();
    apply(
        &s,
        &format!(
            "-<urn:a> <urn:age> {} .\n-<urn:a> <urn:name> \"A\" .",
            int(30)
        ),
    );
    apply(
        &dev,
        &format!(
            "-<urn:a> <urn:age> {} .\n+<urn:a> <urn:age> {} .",
            int(30),
            int(40)
        ),
    );
    let MergeOutcome::Conflicts(c) = merge(&s, "dev", "main", &Default::default()) else {
        panic!()
    };
    assert_eq!(c.cells.len(), 1);
    assert_eq!(c.cells[0].predicate.as_deref(), Some("<urn:age>"));
    let sub = MergeOptions {
        scope: ConflictScope::Subject,
        ..Default::default()
    };
    let MergeOutcome::Conflicts(c) = merge(&s, "dev", "main", &sub) else {
        panic!()
    };
    assert_eq!(c.cells.len(), 1);
    assert_eq!(c.cells[0].predicate, None);
    assert_eq!(c.cells[0].subject, "<urn:a>");
    // with the cell scope, resolved for the age, the name only main deleted is deleted
    let o = MergeOptions {
        on_conflict: Some(Take::Ours),
        ..Default::default()
    };
    merged(merge(&s, "dev", "main", &o));
    assert!(!has(&s, "\"A\""));
}

#[test]
fn a7_stale_resolutions() {
    let (_dir, s) = a5_state();
    let MergeOutcome::Conflicts(c) = merge(&s, "dev", "main", &Default::default()) else {
        panic!()
    };
    apply(&s, "+<urn:e> <urn:p> <urn:x> .");
    let o = MergeOptions {
        expect_source: Some(c.source.seq),
        expect_target: Some(c.target.seq),
        on_conflict: Some(Take::Theirs),
        ..Default::default()
    };
    assert_eq!(code(&s.merge("dev", "main", &o).unwrap_err()), "head-moved");
    assert!(matches!(
        merge(&s, "dev", "main", &Default::default()),
        MergeOutcome::Conflicts(_)
    ));
    let o = MergeOptions {
        resolutions: vec![Resolution {
            graph: GraphName::DefaultGraph,
            subject: Some(Term::NamedNode(named("urn:b"))),
            predicate: None,
            take: Take::Ours,
        }],
        on_conflict: Some(Take::Ours),
        ..Default::default()
    };
    assert_eq!(
        code(&s.merge("dev", "main", &o).unwrap_err()),
        "invalid-merge"
    );
}

#[test]
fn a8_blank_nodes_keep_their_labels_and_structures_stay_whole() {
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(&dir.path().join("ds"), StoreOptions::default()).unwrap();
    apply(&s, "+<urn:a> <urn:addr> _:x .\n+_:x <urn:city> \"Oslo\" .");
    s.create_branch("dev", &BranchOptions::default()).unwrap();
    let dev = s.branch("dev").unwrap();
    let label = |st: &Store| {
        dump(st)
            .into_iter()
            .find(|l| l.contains("urn:addr"))
            .unwrap()
            .split(' ')
            .nth(2)
            .unwrap()
            .to_string()
    };
    let x = label(&s);
    assert_eq!(label(&dev), x);
    // a node made on dev carries dev's ordinal in its high bits
    apply(&dev, "+<urn:z> <urn:p> _:new .");
    let z = dump(&dev)
        .into_iter()
        .find(|l| l.contains("urn:z"))
        .unwrap()
        .split(' ')
        .nth(2)
        .unwrap()
        .to_string();
    let payload = crate::id::parse_bnode_payload(z.trim_start_matches("_:")).unwrap();
    assert_eq!(crate::branch::bnode_ordinal(payload), 1);
    merged(merge(&s, "dev", "main", &Default::default()));
    assert!(
        dump(&s).iter().any(|l| l.contains(&z)),
        "the label survives the merge"
    );
    apply(&s, "+<urn:y> <urn:p> _:other .");
    let y = dump(&s).into_iter().find(|l| l.contains("urn:y")).unwrap();
    assert!(!y.contains(&z));
    // both sides replace the address: resolving as ours leaves no orphan of dev's
    let swap = |st: &Store, city: &str| {
        apply(
            st,
            &format!(
                "-<urn:a> <urn:addr> {x} .\n-{x} <urn:city> \"Oslo\" .\n+<urn:a> <urn:addr> _:n .\n+_:n <urn:city> \"{city}\" ."
            ),
        );
    };
    swap(&s, "Bergen");
    swap(&dev, "Trondheim");
    let MergeOutcome::Conflicts(c) = merge(&s, "dev", "main", &Default::default()) else {
        panic!()
    };
    assert_eq!(c.cells.len(), 1);
    let ours = MergeOptions {
        on_conflict: Some(Take::Ours),
        ..Default::default()
    };
    merged(merge(&s, "dev", "main", &ours));
    let d = dump(&s);
    assert!(!d.iter().any(|l| l.contains("Trondheim")), "{d:?}");
    assert!(d.iter().any(|l| l.contains("Bergen")));
}

#[test]
fn a8_theirs_removes_ours_orphans() {
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(&dir.path().join("ds"), StoreOptions::default()).unwrap();
    apply(&s, "+<urn:a> <urn:addr> <urn:old> .");
    s.create_branch("dev", &BranchOptions::default()).unwrap();
    let dev = s.branch("dev").unwrap();
    apply(
        &s,
        "-<urn:a> <urn:addr> <urn:old> .\n+<urn:a> <urn:addr> _:m .\n+_:m <urn:city> \"Bergen\" .",
    );
    apply(
        &dev,
        "-<urn:a> <urn:addr> <urn:old> .\n+<urn:a> <urn:addr> _:d .\n+_:d <urn:city> \"Trondheim\" .",
    );
    let theirs = MergeOptions {
        on_conflict: Some(Take::Theirs),
        ..Default::default()
    };
    merged(merge(&s, "dev", "main", &theirs));
    let d = dump(&s);
    assert!(!d.iter().any(|l| l.contains("Bergen")), "{d:?}");
    assert!(d.iter().any(|l| l.contains("Trondheim")));
    assert_eq!(d.len(), 2, "{d:?}");
}

#[test]
fn a9_inferred_graph_is_left_out_unless_included() {
    let (_dir, s) = setup();
    s.create_branch("dev", &BranchOptions::default()).unwrap();
    let dev = s.branch("dev").unwrap();
    apply(
        &dev,
        "+<urn:t> <urn:type> <urn:C> .\n+<urn:t> <urn:type> <urn:D> <urn:x-sparkles:inferred> .",
    );
    let r = merged(merge(&s, "dev", "main", &Default::default()));
    assert_eq!(r.inferences_excluded, Some(1));
    assert!(has(&s, "<urn:C>") && !has(&s, "<urn:D>"));
    let (_dir, s) = setup();
    s.create_branch("dev", &BranchOptions::default()).unwrap();
    apply(
        &s.branch("dev").unwrap(),
        "+<urn:t> <urn:type> <urn:D> <urn:x-sparkles:inferred> .",
    );
    let o = MergeOptions {
        include_inferences: true,
        ..Default::default()
    };
    merged(merge(&s, "dev", "main", &o));
    assert!(has(&s, "<urn:D>"));
}

#[test]
fn a11_protected_branches_take_merges_only() {
    let (_dir, s) = setup();
    s.create_branch("dev", &BranchOptions::default()).unwrap();
    s.set_branch_protected("main", true).unwrap();
    let mut t = s.write();
    let q = t
        .encode_quad(
            &Quad::new(
                named("urn:q"),
                named("urn:p"),
                named("urn:x"),
                GraphName::DefaultGraph,
            ),
            &mut Default::default(),
        )
        .unwrap();
    t.insert(q).unwrap();
    assert_eq!(code(&t.commit().unwrap_err()), "branch-protected");
    apply(&s.branch("dev").unwrap(), "+<urn:c> <urn:p> <urn:x> .");
    merged(merge(&s, "dev", "main", &Default::default()));
    assert!(has(&s, "urn:c"));
    s.set_branch_protected("main", false).unwrap();
    apply(&s, "+<urn:q> <urn:p> <urn:x> .");
}

#[test]
fn a12_deletion() {
    let (dir, s) = setup();
    s.create_branch("dev", &BranchOptions::default()).unwrap();
    let id = s.branch_id_of("dev").unwrap();
    apply(&s.branch("dev").unwrap(), "+<urn:c> <urn:p> <urn:x> .");
    assert_eq!(
        code(&s.delete_branch("dev", false).unwrap_err()),
        "unmerged"
    );
    assert_eq!(
        code(&s.delete_branch("main", false).unwrap_err()),
        "invalid-branch"
    );
    s.create_branch(
        "child",
        &BranchOptions {
            from: "dev".into(),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        code(&s.delete_branch("dev", true).unwrap_err()),
        "has-children"
    );
    s.delete_branch("child", true).unwrap();
    s.delete_branch("dev", true).unwrap();
    assert!(!dir.path().join("ds/branches").join(id.to_string()).exists());
    assert_eq!(code(&s.branch("dev").err().unwrap()), "no-such-branch");
    // a merged branch deletes without force; the name can be used again
    s.create_branch("dev", &BranchOptions::default()).unwrap();
    assert_ne!(s.branch_id_of("dev").unwrap(), id);
    apply(&s.branch("dev").unwrap(), "+<urn:c> <urn:p> <urn:x> .");
    merged(merge(&s, "dev", "main", &Default::default()));
    s.delete_branch("dev", false).unwrap();
}

#[test]
fn a13_holds_keep_the_upstream_generation_until_the_branch_compacts() {
    let (dir, s) = setup();
    s.compact().unwrap();
    let held = s.snapshot().generation.name.clone();
    apply(&s, "+<urn:m1> <urn:p> <urn:x> .");
    s.create_branch("dev", &BranchOptions::default()).unwrap();
    let dev = s.branch("dev").unwrap();
    apply(&dev, "+<urn:d1> <urn:p> <urn:x> .");
    // main moves on, so its next generation's base is past dev's starting commit
    apply(&s, "+<urn:m2> <urn:p> <urn:x> .");
    let before = dump(&dev);
    s.compact().unwrap();
    assert_ne!(s.snapshot().generation.name, held);
    let h = s.history();
    let g = h.generations.iter().find(|g| g.name == held).unwrap();
    let holds: Vec<String> = g.held_by.iter().map(|h| h.to_string()).collect();
    assert!(holds.contains(&"branch:dev".to_string()), "{holds:?}");
    assert!(holds.contains(&"branch-base:dev".to_string()), "{holds:?}");
    assert!(dir.path().join("ds").join(&held).exists());
    assert_eq!(dump(&dev), before);
    // the branch's own rebuild releases the link hold
    dev.compact().unwrap();
    assert_eq!(dev.snapshot().generation.name, "gen-0002");
    assert!(dev.snapshot().generation.linked().is_none());
    let info = s.branch_info("dev").unwrap();
    assert!(!info.storage.linked);
    s.compact().unwrap();
    let h = s.history();
    let holds: Vec<String> = h
        .generations
        .iter()
        .filter(|g| g.name == held)
        .flat_map(|g| g.held_by.iter().map(|h| h.to_string()))
        .collect();
    assert_eq!(holds, vec!["branch-base:dev".to_string()]);
    assert_eq!(dump(&dev), before);
    // a merge still works after the branch rebuilt
    merged(merge(&s, "dev", "main", &Default::default()));
    assert!(has(&s, "urn:d1"));
    drop(dev);
    drop(s);
    let s = Store::open(&dir.path().join("ds"), StoreOptions::default()).unwrap();
    assert!(has(&s.branch("dev").unwrap(), "urn:d1"));
}

#[test]
fn timeline_pages_read_the_correct_owner_across_a_fork() {
    let (_dir, main) = setup();
    main.create_branch("dev", &BranchOptions::default())
        .unwrap();
    let dev = main.branch("dev").unwrap();
    apply(&dev, "+<urn:dev> <urn:p> <urn:x> .");
    apply(&main, "+<urn:main> <urn:p> <urn:y> .");
    let mut page = Vec::new();
    main.timeline_page(&dev, 0, 1, &mut page).unwrap();
    assert_eq!(page.iter().map(|c| c.seq).collect::<Vec<_>>(), [0, 1]);
    main.timeline_page(&dev, 2, 3, &mut page).unwrap();
    assert_eq!(page.iter().map(|c| c.seq).collect::<Vec<_>>(), [2, 3]);
    assert_eq!(page[1].timestamp_ms, dev.head_commit().timestamp_ms);
    assert!(main.timeline_page(&dev, 0, 512, &mut page).is_err());
    assert!(page.is_empty());
}

#[test]
fn a14_reading_inherited_commits() {
    let (_dir, s) = setup();
    s.create_branch("dev", &BranchOptions::default()).unwrap();
    let dev = s.branch("dev").unwrap();
    apply(&dev, "+<urn:c> <urn:p> <urn:x> .");
    dev.create_snapshot("x", &At::Head, None).unwrap();
    s.create_snapshot("onmain", &At::Commit(1), None).unwrap();
    let (snap, r) = s
        .branch_snapshot_at("dev", &At::Commit(1), &Default::default())
        .unwrap();
    assert_eq!(r.commit.seq, 1);
    assert_eq!(dump_snap(&snap).len(), 1);
    let e = dev
        .snapshot_at(&At::Commit(1), &Default::default())
        .err()
        .unwrap();
    assert_eq!(crate::branch::inherited_commit(&e).unwrap().seq, 1);
    let (snap, _) = s
        .branch_snapshot_at("dev", &At::Snapshot("x".into()), &Default::default())
        .unwrap();
    assert!(dump_snap(&snap).iter().any(|l| l.contains("urn:c")));
    assert!(matches!(
        s.branch_snapshot_at("dev", &At::Snapshot("onmain".into()), &Default::default()),
        Err(Error::NotFound(_))
    ));
    // the starting commit itself is readable on the branch
    let (snap, _) = dev
        .snapshot_at(&At::Commit(2), &Default::default())
        .unwrap();
    assert_eq!(dump_snap(&snap), {
        let (m, _) = s.snapshot_at(&At::Commit(2), &Default::default()).unwrap();
        dump_snap(&m)
    });
}

#[test]
fn a15_crash_during_creation() {
    use std::panic::{AssertUnwindSafe, catch_unwind};
    for (point, exists) in [
        ("branch-create-built", false),
        ("branch-create-renamed", false),
        ("branch-create-committed", true),
    ] {
        let (dir, s) = setup();
        s.set_failpoint(point, Some(Arc::new(|_: &Store| panic!("crash"))));
        let r = catch_unwind(AssertUnwindSafe(|| {
            s.create_branch("dev", &BranchOptions::default())
        }));
        assert!(r.is_err());
        drop(s);
        let s = Store::open(&dir.path().join("ds"), StoreOptions::default()).unwrap();
        let dirs: Vec<String> = std::fs::read_dir(dir.path().join("ds/branches"))
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        if exists {
            assert_eq!(dirs.len(), 1, "{point}: {dirs:?}");
            assert_eq!(dump(&s.branch("dev").unwrap()), dump(&s));
        } else {
            assert!(dirs.is_empty(), "{point}: {dirs:?}");
            assert!(s.branch("dev").is_err(), "{point}");
            // and the name is free
            s.create_branch("dev", &BranchOptions::default()).unwrap();
        }
    }
}

#[test]
fn a15_crash_between_the_merge_record_and_the_log() {
    use std::panic::{AssertUnwindSafe, catch_unwind};
    let (dir, s) = setup();
    s.create_branch("dev", &BranchOptions::default()).unwrap();
    apply(&s.branch("dev").unwrap(), "+<urn:c> <urn:p> <urn:x> .");
    apply(&s, "+<urn:d> <urn:p> <urn:x> .");
    let head = s.head_commit().seq;
    s.set_failpoint(
        "merge-recorded",
        Some(Arc::new(|_: &Store| panic!("crash"))),
    );
    let r = catch_unwind(AssertUnwindSafe(|| {
        s.merge("dev", "main", &Default::default())
    }));
    assert!(r.is_err());
    drop(s);
    let s = Store::open(&dir.path().join("ds"), StoreOptions::default()).unwrap();
    assert_eq!(s.head_commit().seq, head);
    assert!(s.merge_record(head + 1).is_none());
    assert_eq!(
        std::fs::metadata(dir.path().join("ds/merges.bin"))
            .unwrap()
            .len(),
        0
    );
    // and the merge goes through after the reopen
    merged(merge(&s, "dev", "main", &Default::default()));
    assert!(has(&s, "urn:c"));
}

#[test]
fn a15_unwind_after_merge_record_poisons_writer_against_seq_reuse() {
    use std::panic::{AssertUnwindSafe, catch_unwind};
    let (dir, s) = setup();
    s.create_branch("dev", &BranchOptions::default()).unwrap();
    apply(&s.branch("dev").unwrap(), "+<urn:c> <urn:p> <urn:x> .");
    apply(&s, "+<urn:d> <urn:p> <urn:x> .");
    let head = s.head_commit().seq;
    s.set_failpoint(
        "merge-recorded",
        Some(Arc::new(|_: &Store| panic!("crash"))),
    );
    let r = catch_unwind(AssertUnwindSafe(|| {
        s.merge("dev", "main", &Default::default())
    }));
    assert!(r.is_err());
    s.set_failpoint("merge-recorded", None);
    // An ordinary write before reopen must not reuse `head + 1`, which already has a
    // merge record on disk.
    assert!(matches!(
        s.try_write_with(CommitKind::Update, Default::default()),
        Err(Error::Poisoned)
    ));
    assert_eq!(s.head_commit().seq, head);
    drop(s);
    let s = Store::open(&dir.path().join("ds"), StoreOptions::default()).unwrap();
    assert_eq!(s.head_commit().seq, head);
    assert!(s.merge_record(head + 1).is_none());
    assert_eq!(
        std::fs::metadata(dir.path().join("ds/merges.bin"))
            .unwrap()
            .len(),
        0
    );
    merged(merge(&s, "dev", "main", &Default::default()));
    assert!(has(&s, "urn:c"));
}

#[test]
fn a15_a_generation_only_a_branch_holds_survives_main_collection() {
    let (dir, s) = setup();
    s.compact().unwrap();
    let held = s.snapshot().generation.name.clone();
    s.create_branch("dev", &BranchOptions::default()).unwrap();
    let dev_dump = dump(&s.branch("dev").unwrap());
    s.compact().unwrap();
    s.compact().unwrap();
    drop(s);
    assert!(dir.path().join("ds").join(&held).exists());
    // main opened alone honours the holds of branches.json
    let s = Store::open(&dir.path().join("ds"), StoreOptions::default()).unwrap();
    assert!(dir.path().join("ds").join(&held).exists());
    assert_eq!(dump(&s.branch("dev").unwrap()), dev_dump);
}

#[test]
fn a17_criss_cross_merges_need_a_chosen_base() {
    let (_dir, s) = setup();
    s.create_branch("dev", &BranchOptions::default()).unwrap();
    let dev = s.branch("dev").unwrap();
    apply(&s, "+<urn:m1> <urn:p> <urn:x> .");
    apply(&dev, "+<urn:d1> <urn:p> <urn:x> .");
    // each merges the other's head as it was before either merge
    let (m_head, d_head) = (s.head_commit().seq, dev.head_commit().seq);
    merged(merge(&s, "dev", "main", &Default::default()));
    let o = MergeOptions {
        expect_target: Some(d_head),
        ..Default::default()
    };
    // merge main's pre-merge head into dev: emulate with a merge record of main@m_head
    let r = s.merge("main", "dev", &o).unwrap();
    let _ = (r, m_head);
    apply(&s, "+<urn:m2> <urn:p> <urn:x> .");
    apply(&dev, "+<urn:d2> <urn:p> <urn:x> .");
    let bases = s.merge_base("dev", "main").unwrap();
    // main merged dev@3, dev merged main@4 (which holds dev@3): dev@3 ⊂ main@4, a
    // single base
    assert_eq!(bases.len(), 1, "{bases:?}");
    merged(merge(&s, "dev", "main", &Default::default()));
    assert_eq!(dump(&s), {
        let mut d = dump(&dev);
        d.insert(dump(&s).into_iter().find(|l| l.contains("urn:m2")).unwrap());
        d
    });
}

#[test]
fn a17_true_criss_cross_uses_a_virtual_base() {
    let (_dir, s) = setup();
    s.create_branch("dev", &BranchOptions::default()).unwrap();
    let dev = s.branch("dev").unwrap();
    apply(&s, "+<urn:m1> <urn:p> <urn:x> .");
    apply(&dev, "+<urn:d1> <urn:p> <urn:x> .");
    let main_set = s.branching.set().unwrap();
    let (m1, d1) = (s.head_commit().seq, dev.head_commit().seq);
    // main merges dev@d1 and dev merges main@m1, each from the other's pre-merge head
    merged(merge(&s, "dev", "main", &Default::default()));
    {
        // a merge of main@m1 into dev, made by hand: the toggles of main since the base
        let set = main_set.clone();
        let base = set
            .merge_bases(
                CommitRef {
                    branch_id: s.dataset_id(),
                    seq: m1,
                },
                CommitRef {
                    branch_id: dev.dataset_id(),
                    seq: d1,
                },
            )
            .unwrap()[0];
        let t = s
            .toggles(
                &set,
                base,
                CommitRef {
                    branch_id: s.dataset_id(),
                    seq: m1,
                },
                &Default::default(),
            )
            .unwrap();
        let mut txn = dev.write_as(CommitKind::Merge);
        txn.force = true;
        txn.merge = Some(branching::MergeRec {
            seq: 0,
            source: CommitRef {
                branch_id: s.dataset_id(),
                seq: m1,
            },
            resolved: 0,
            flags: 0,
        });
        for (k, add) in t {
            let q = merge::tests_quad_ids(&mut txn, &k).unwrap();
            if add {
                txn.insert(q).unwrap();
            } else {
                txn.delete(q).unwrap();
            }
        }
        txn.commit().unwrap();
    }
    apply(&s, "+<urn:m2> <urn:p> <urn:x> .");
    apply(&dev, "+<urn:d2> <urn:p> <urn:x> .");
    assert_eq!(s.merge_base("dev", "main").unwrap().len(), 2);
    let head = s.head_commit().seq;
    let preview = s.preview_merge("dev", "main", &Default::default()).unwrap();
    assert!(preview.base.is_none());
    assert_eq!(preview.conflicts_found, 0);
    assert_eq!(s.head_commit().seq, head, "a virtual base never commits");
    let report = merged(merge(&s, "dev", "main", &Default::default()));
    assert!(report.base.is_none());
    assert_eq!(report.inserted, 1);
    for x in ["urn:m1", "urn:m2", "urn:d1", "urn:d2"] {
        assert!(has(&s, x), "{x}");
    }
}

/// Make a merge with a historical second parent to construct genuine criss-cross
/// histories, without publishing fake merge records or bypassing the merge planner.
pub(super) fn merge_historical(s: &Store, source: &str, seq: u64, target: &str, o: &MergeOptions) {
    let set = s.owned_set().unwrap();
    let source = s.branch(source).unwrap();
    let target = s.branch(target).unwrap();
    let sc = CommitRef {
        branch_id: source.dataset_id(),
        seq,
    };
    let tc = CommitRef {
        branch_id: target.dataset_id(),
        seq: target.head_commit().seq,
    };
    let base = set.merge_bases(sc, tc).unwrap()[0];
    let report =
        crate::branch::MergeReport::new(set.named(sc), set.named(tc), Some(set.named(base)));
    let step = s
        .three_way(
            set,
            &target,
            report,
            base,
            sc,
            tc,
            o,
            false,
            merge::Writing {
                kind: CommitKind::Merge,
                message: "historical merge".into(),
                record: Some(branching::MergeRec {
                    seq: 0,
                    source: sc,
                    resolved: 0,
                    flags: 0,
                }),
                force: true,
                what: "historical merge".into(),
            },
        )
        .unwrap();
    assert!(matches!(step, merge::Step::Done(MergeOutcome::Merged(_))));
}

#[test]
fn virtual_base_conflicts_fail_closed_and_explicit_base_remains_available() {
    let (_dir, s) = setup();
    s.create_branch("dev", &BranchOptions::default()).unwrap();
    let dev = s.branch("dev").unwrap();
    apply(
        &s,
        &format!(
            "-<urn:a> <urn:age> {} .\n+<urn:a> <urn:age> {} .",
            int(30),
            int(31)
        ),
    );
    apply(
        &dev,
        &format!(
            "-<urn:a> <urn:age> {} .\n+<urn:a> <urn:age> {} .",
            int(30),
            int(32)
        ),
    );
    let m1 = s.head_commit().seq;
    let theirs = MergeOptions {
        on_conflict: Some(Take::Theirs),
        ..Default::default()
    };
    merged(merge(&s, "dev", "main", &theirs));
    merge_historical(&s, "main", m1, "dev", &theirs);
    let before = dump(&s);
    let head = s.head_commit().seq;
    // A final merge rule must not silently resolve ambiguity in the ancestors.
    let e = s.merge("dev", "main", &theirs).unwrap_err();
    assert_eq!(code(&e), "ambiguous-merge-base");
    let Error::Branch(e) = e else { unreachable!() };
    assert_eq!(e.candidates.len(), 2);
    assert_eq!(s.head_commit().seq, head);
    assert_eq!(dump(&s), before);
    let bases: Vec<CommitRef> = e
        .candidates
        .iter()
        .map(|c| CommitRef {
            branch_id: c.branch_id,
            seq: c.seq,
        })
        .collect();
    let explicit = MergeOptions {
        base: Some(bases[0]),
        ..theirs
    };
    // Astra r4 2: an unchanged-target merge is refused before a virtual base is built,
    // and a named base still lets it judge the target against that base
    let unchanged = || MergeOptions {
        require_unchanged_target: true,
        ..Default::default()
    };
    let e = s.merge("dev", "main", &unchanged()).unwrap_err();
    assert_eq!(code(&e), "not-fast-forward", "{e}");
    assert!(e.to_string().contains("2 merge bases"), "{e}");
    for base in &bases {
        let named = MergeOptions {
            base: Some(*base),
            ..unchanged()
        };
        if let Err(e) = s.preview_merge("dev", "main", &named) {
            assert_eq!(code(&e), "not-fast-forward", "{e}");
            assert!(!e.to_string().contains("merge bases"), "{e}");
        }
    }
    assert_eq!(dump(&s), before);
    merged(merge(&s, "dev", "main", &explicit));
}

/// Astra r4 1: with nothing new on the source, an unchanged-target merge answers up to
/// date only when the target holds the base's quads, and a later commit with no net
/// change keeps it up to date.
#[test]
fn unchanged_target_gates_an_up_to_date_merge() {
    let (_dir, s) = setup();
    s.create_branch("dev", &BranchOptions::default()).unwrap();
    let dev = s.branch("dev").unwrap();
    apply(&dev, "+_:x <urn:p> <urn:o> .");
    merged(merge(&s, "dev", "main", &Default::default()));
    let unchanged = MergeOptions {
        require_unchanged_target: true,
        ..Default::default()
    };
    assert!(matches!(
        merge(&s, "dev", "main", &unchanged),
        MergeOutcome::UpToDate(_)
    ));
    // a commit that adds and a commit that removes the same quad leave no net change
    apply(&s, "+<urn:t> <urn:p> <urn:x> .");
    apply(&s, "-<urn:t> <urn:p> <urn:x> .");
    assert!(matches!(
        merge(&s, "dev", "main", &unchanged),
        MergeOutcome::UpToDate(_)
    ));
    // without the option an edited target is up to date, with it the target changed
    apply(&s, "+<urn:own> <urn:p> <urn:x> .");
    assert!(matches!(
        merge(&s, "dev", "main", &Default::default()),
        MergeOutcome::UpToDate(_)
    ));
    let e = s.merge("dev", "main", &unchanged).unwrap_err();
    assert_eq!(code(&e), "not-fast-forward", "{e}");
    apply(&s, "-<urn:own> <urn:p> <urn:x> .");
    // a relabelled blank node at the same count is a change too
    let line = dump(&s)
        .into_iter()
        .find(|l| l.contains("<urn:p> <urn:o>"))
        .unwrap();
    let label = line.split_whitespace().next().unwrap().to_string();
    apply(
        &s,
        &format!("-{label} <urn:p> <urn:o> .\n+_:fresh <urn:p> <urn:o> ."),
    );
    let e = s.preview_merge("dev", "main", &unchanged).unwrap_err();
    assert!(e.to_string().contains("differ by identity"), "{e}");
}

/// Astra r5 6: combining `ff_only` with `require_unchanged_target` refuses a diverged
/// pair from topology (`not-fast-forward`) before reading historical base records, even
/// after retention has trimmed the base commit, while keeping the unchanged-target proof
/// on the up-to-date path.
#[test]
fn ff_only_with_unchanged_target_refuses_diverged_pair_without_base_history() {
    let (_dir, s) = setup();
    s.create_branch("dev", &BranchOptions::default()).unwrap();
    let dev = s.branch("dev").unwrap();
    apply(&dev, "+<urn:base> <urn:p> <urn:o> .");
    let base_seq = dev.head_commit().seq;
    merged(merge(&s, "dev", "main", &Default::default()));
    let both = MergeOptions {
        ff_only: true,
        require_unchanged_target: true,
        ..Default::default()
    };

    // On the up-to-date path (base == sc), the unchanged-target proof still catches an
    // edited target even when ff_only is also set.
    apply(&s, "+<urn:target-edit> <urn:p> <urn:o> .");
    let e = s.preview_merge("dev", "main", &both).unwrap_err();
    assert_eq!(code(&e), "not-fast-forward", "{e}");
    assert!(e.to_string().contains("quads and the merge base"), "{e}");

    // Advance dev and prune both retention history and the commit catalog so the merge
    // base's commit metadata record is unavailable.
    dev.set_retention(crate::history::Retention {
        keep_commits: Some(1),
        keep_age_ms: None,
        max_bytes: Some(1),
    })
    .unwrap();
    for i in 0..4 {
        apply(&dev, &format!("+<urn:d{i}> <urn:p> <urn:o> ."));
        dev.compact().unwrap();
    }
    dev.history_tick().unwrap();
    dev.set_catalog_horizon(crate::history::CatalogHorizon {
        keep_commits: Some(1),
        keep_age_ms: None,
    })
    .unwrap();
    assert!(
        dev.resolve(&At::Commit(base_seq)).is_err(),
        "the base commit metadata must be unavailable after catalog pruning"
    );

    // dev and main have now diverged from the unavailable single merge base on dev.
    for e in [
        s.preview_merge("dev", "main", &both).unwrap_err(),
        s.merge("dev", "main", &both).unwrap_err(),
    ] {
        assert_eq!(code(&e), "not-fast-forward", "{e}");
    }
    // Without ff_only, require_unchanged_target still needs the base commit record.
    let unchanged_only = MergeOptions {
        require_unchanged_target: true,
        ..Default::default()
    };
    let e = s.preview_merge("dev", "main", &unchanged_only).unwrap_err();
    assert_eq!(code(&e), "merge-base-gone", "{e}");
}

#[test]
fn recursive_virtual_bases_preserve_blank_nodes_and_survive_restart() {
    let (dir, s) = setup();
    s.create_branch("dev", &BranchOptions::default()).unwrap();
    let dev = s.branch("dev").unwrap();
    apply(&s, "+_:main <urn:p> \"main\" .");
    apply(&dev, "+_:dev <urn:p> \"dev\" .");
    for level in 0..4 {
        let before = s.head_commit().seq;
        merged(merge(&s, "dev", "main", &Default::default()));
        merge_historical(&s, "main", before, "dev", &Default::default());
        apply(&s, &format!("+<urn:m{level}> <urn:p> <urn:x> ."));
        apply(&dev, &format!("+<urn:d{level}> <urn:p> <urn:x> ."));
        assert_eq!(s.merge_base("main", "dev").unwrap().len(), 2);
    }
    let expected: BTreeSet<_> = dump(&s).union(&dump(&dev)).cloned().collect();
    drop(dev);
    drop(s);
    let s = Store::open(&dir.path().join("ds"), StoreOptions::default()).unwrap();
    let cancelled = MergeOptions {
        cancel: Some(Arc::new(AtomicBool::new(true))),
        ..Default::default()
    };
    assert!(matches!(
        s.merge("dev", "main", &cancelled),
        Err(Error::Cancelled)
    ));
    let limited = MergeOptions {
        max_quads: 1,
        ..Default::default()
    };
    assert!(matches!(
        s.merge("dev", "main", &limited),
        Err(Error::BudgetExceeded(_))
    ));
    let before = s.head_commit().seq;
    let report = merged(merge(&s, "dev", "main", &Default::default()));
    assert!(report.base.is_none());
    assert_eq!(s.head_commit().seq, before + 1);
    assert_eq!(dump(&s), expected);
    assert_eq!(dump(&s).iter().filter(|q| q.starts_with("_:b")).count(), 2);
}

#[test]
fn three_virtual_base_candidates_merge_symmetrically() {
    let (_dir, s) = setup();
    s.create_branch("a", &BranchOptions::default()).unwrap();
    s.create_branch("b", &BranchOptions::default()).unwrap();
    let a = s.branch("a").unwrap();
    let b = s.branch("b").unwrap();
    apply(&s, "+<urn:main1> <urn:p> <urn:x> .");
    apply(&a, "+<urn:a1> <urn:p> <urn:x> .");
    apply(&b, "+<urn:b1> <urn:p> <urn:x> .");
    let main1 = s.head_commit().seq;
    merged(merge(&s, "a", "main", &Default::default()));
    merged(merge(&s, "b", "main", &Default::default()));
    merge_historical(&s, "main", main1, "a", &Default::default());
    merged(merge(&s, "b", "a", &Default::default()));
    apply(&s, "+<urn:main2> <urn:p> <urn:x> .");
    apply(&a, "+<urn:a2> <urn:p> <urn:x> .");
    assert_eq!(s.merge_base("main", "a").unwrap().len(), 3);
    let left = s.preview_merge("a", "main", &Default::default()).unwrap();
    let right = s.preview_merge("main", "a", &Default::default()).unwrap();
    assert!(left.base.is_none() && right.base.is_none());
    assert_eq!((left.inserted, left.deleted), (1, 0));
    assert_eq!((right.inserted, right.deleted), (1, 0));
    assert_eq!(left.conflicts_found + right.conflicts_found, 0);
    merged(merge(&s, "a", "main", &Default::default()));
    for term in ["urn:main1", "urn:main2", "urn:a1", "urn:a2", "urn:b1"] {
        assert!(has(&s, term));
    }
}

#[test]
fn memory_virtual_base_retains_fork_snapshots() {
    let s = Store::in_memory(StoreOptions::default());
    s.create_branch("dev", &BranchOptions::default()).unwrap();
    let dev = s.branch("dev").unwrap();
    apply(&s, "+<urn:m> <urn:p> <urn:x> .");
    apply(&dev, "+<urn:d> <urn:p> <urn:x> .");
    let before = s.head_commit().seq;
    merged(merge(&s, "dev", "main", &Default::default()));
    merge_historical(&s, "main", before, "dev", &Default::default());
    apply(&s, "+<urn:m2> <urn:p> <urn:x> .");
    apply(&dev, "+<urn:d2> <urn:p> <urn:x> .");
    let report = merged(merge(&s, "dev", "main", &Default::default()));
    assert!(report.base.is_none());
    assert_eq!(report.inserted, 1);
    for term in ["urn:m", "urn:d", "urn:m2", "urn:d2"] {
        assert!(has(&s, term));
    }
}

/// A criss-cross whose ancestors both changed the same cell, which the merges
/// accepted under `o`. The next merge under `o` synthesizes the virtual base with
/// the same options, so it merges instead of reporting an ambiguous base.
fn criss_cross_same_cell(p: &str, o: &MergeOptions) {
    let (_dir, s) = setup();
    s.create_branch("dev", &BranchOptions::default()).unwrap();
    let dev = s.branch("dev").unwrap();
    apply(&s, &format!("+<urn:a> <{p}> <urn:T1> ."));
    apply(&dev, &format!("+<urn:a> <{p}> <urn:T2> ."));
    let m1 = s.head_commit().seq;
    merged(merge(&s, "dev", "main", o));
    merge_historical(&s, "main", m1, "dev", o);
    apply(&s, "+<urn:m2> <urn:p> <urn:x> .");
    apply(&dev, "+<urn:d2> <urn:p> <urn:x> .");
    assert_eq!(s.merge_base("dev", "main").unwrap().len(), 2);
    let report = merged(merge(&s, "dev", "main", o));
    assert!(report.base.is_none());
    assert_eq!((report.inserted, report.deleted), (1, 0));
    for term in ["urn:T1", "urn:T2", "urn:m2", "urn:d2"] {
        assert!(has(&s, term), "{term}");
    }
}

#[test]
fn virtual_base_honours_exempt_predicates() {
    let rdf_type = "http://www.w3.org/1999/02/22-rdf-syntax-ns#type";
    let o = MergeOptions {
        exempt: vec![NamedNode::new(rdf_type).unwrap()],
        ..Default::default()
    };
    criss_cross_same_cell(rdf_type, &o);
}

#[test]
fn virtual_base_honours_the_quad_scope() {
    let o = MergeOptions {
        scope: ConflictScope::Quad,
        ..Default::default()
    };
    criss_cross_same_cell("urn:kind", &o);
}

#[test]
fn virtual_base_carries_deletes_of_both_ancestors() {
    let (_dir, s) = setup();
    apply(&s, "+<urn:c> <urn:p> <urn:x> .\n+<urn:e> <urn:p> <urn:x> .");
    s.create_branch("dev", &BranchOptions::default()).unwrap();
    let dev = s.branch("dev").unwrap();
    // each side deletes a different quad that the other keeps
    apply(
        &s,
        "-<urn:c> <urn:p> <urn:x> .\n+<urn:m1> <urn:p> <urn:x> .",
    );
    apply(
        &dev,
        &format!(
            "-<urn:e> <urn:p> <urn:x> .\n-<urn:a> <urn:age> {} .",
            int(30)
        ),
    );
    let m1 = s.head_commit().seq;
    merged(merge(&s, "dev", "main", &Default::default()));
    merge_historical(&s, "main", m1, "dev", &Default::default());
    // after the criss-cross each side deletes one more quad
    apply(&s, "-<urn:b> <urn:name> \"B\" .");
    apply(&dev, "-<urn:m1> <urn:p> <urn:x> .");
    assert_eq!(s.merge_base("dev", "main").unwrap().len(), 2);
    let preview = s.preview_merge("dev", "main", &Default::default()).unwrap();
    assert!(preview.base.is_none());
    assert_eq!((preview.inserted, preview.deleted), (0, 1));
    let report = merged(merge(&s, "dev", "main", &Default::default()));
    assert!(report.base.is_none());
    assert_eq!((report.inserted, report.deleted), (0, 1));
    // nothing deleted on either side comes back
    for term in ["urn:c>", "urn:e>", "urn:age", "urn:name", "urn:m1"] {
        assert!(!has(&s, term), "{term}");
    }
    // and the other way, main's later delete reaches dev
    let back = merged(merge(&s, "main", "dev", &Default::default()));
    assert_eq!(back.deleted, 1);
    assert_eq!(dump(&s), dump(&dev));
}

#[test]
fn relink_preserves_history_blank_nodes_and_child_branches_after_restart() {
    let (dir, s) = setup();
    s.compact().unwrap();
    s.create_branch("dev", &BranchOptions::default()).unwrap();
    let dev = s.branch("dev").unwrap();
    apply(&dev, "+_:dev <urn:p> \"first\" .");
    let pinned = dev.head_commit().seq;
    dev.create_snapshot("before", &At::Head, None).unwrap();
    let before = dump(&dev);
    apply(&dev, "+<urn:dev> <urn:p> <urn:branch-only> .");
    let head = dev.head_commit().seq;
    let id = dev.dataset_id();
    let expected = dump(&dev);
    apply(
        &s,
        "-<urn:b> <urn:name> \"B\" .\n+<urn:main> <urn:p> <urn:main-only> .",
    );
    s.compact().unwrap();
    let shared = s.snapshot().generation.name.clone();
    let report = s.relink_branch("dev", &Default::default()).unwrap();
    assert_eq!(report.mode, "relink");
    assert_eq!((dev.dataset_id(), dev.head_commit().seq), (id, head));
    assert_eq!(dump(&dev), expected);
    assert_eq!(
        dump_snap(
            &dev.snapshot_at(&At::Commit(pinned), &Default::default())
                .unwrap()
                .0
        ),
        before
    );
    assert!(
        dev.snapshot()
            .generation
            .linked()
            .unwrap()
            .base_dir()
            .ends_with(&shared)
    );
    assert!(
        !dev.snapshot()
            .generation
            .dir
            .as_ref()
            .unwrap()
            .join("spo.dat")
            .exists()
    );
    s.create_branch(
        "child",
        &BranchOptions {
            from: "dev".into(),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(dump(&s.branch("child").unwrap()), expected);
    drop(dev);
    drop(s);
    let s = Store::open(&dir.path().join("ds"), StoreOptions::default()).unwrap();
    let dev = s.branch("dev").unwrap();
    assert_eq!(dump(&dev), expected);
    assert_eq!(dump(&s.branch("child").unwrap()), expected);
    assert_eq!(
        dump_snap(
            &dev.snapshot_at(&At::Snapshot("before".into()), &Default::default())
                .unwrap()
                .0
        ),
        before
    );
    apply(&dev, "+_:dev <urn:p> \"second\" .");
    let nodes: BTreeSet<_> = dump(&dev)
        .iter()
        .filter(|line| line.starts_with("_:b"))
        .map(|line| line.split(' ').next().unwrap().to_string())
        .collect();
    assert_eq!(
        nodes.len(),
        2,
        "blank-node allocation must not reuse overlay IDs"
    );
    s.compact().unwrap();
    assert!(
        dir.path().join("ds").join(&shared).exists(),
        "the relinked generation stays held"
    );
}

#[test]
fn relink_catches_up_concurrent_branch_commits_without_changing_their_identity() {
    let (_dir, s) = setup();
    s.create_branch("dev", &BranchOptions::default()).unwrap();
    let dev = s.branch("dev").unwrap();
    apply(&dev, "+<urn:before> <urn:p> <urn:x> .");
    apply(&s, "+<urn:upstream> <urn:p> <urn:x> .");
    s.compact().unwrap();
    let (ready_tx, ready_rx) = std::sync::mpsc::channel();
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    let done_rx = Arc::new(Mutex::new(done_rx));
    dev.set_failpoint(
        "compact-built",
        Some(Arc::new(move |_| {
            ready_tx.send(()).unwrap();
            done_rx
                .lock()
                .recv_timeout(std::time::Duration::from_secs(10))
                .unwrap();
        })),
    );
    std::thread::scope(|scope| {
        let build = scope.spawn(|| s.relink_branch("dev", &Default::default()).unwrap());
        ready_rx
            .recv_timeout(std::time::Duration::from_secs(10))
            .unwrap();
        let receipt = apply(&dev, "+_:during <urn:p> \"catch-up\" .");
        done_tx.send(()).unwrap();
        let report = build.join().unwrap();
        assert_eq!(report.caught_up_commits, 1);
        assert_eq!(dev.head_commit().seq, receipt.commit.seq);
        assert_eq!(
            dev.commit(receipt.commit.seq).unwrap().kind,
            receipt.commit.kind
        );
    });
    assert!(has(&dev, "catch-up"));
    assert!(!has(&dev, "upstream"));
}

#[test]
fn relink_crash_boundaries_recover_the_same_state_and_pins() {
    use std::panic::{AssertUnwindSafe, catch_unwind};
    for point in [
        "compact-built",
        "compact-before-current",
        "relink-held",
        "relink-current",
    ] {
        let (dir, s) = setup();
        s.create_branch("dev", &BranchOptions::default()).unwrap();
        let dev = s.branch("dev").unwrap();
        apply(&dev, "+_:dev <urn:p> \"before-crash\" .");
        dev.create_snapshot("keep", &At::Head, None).unwrap();
        let expected = dump(&dev);
        let head = dev.head_commit().seq;
        apply(&s, "+<urn:later> <urn:p> <urn:x> .");
        s.compact().unwrap();
        dev.set_failpoint(point, Some(Arc::new(|_| panic!("crash"))));
        assert!(
            catch_unwind(AssertUnwindSafe(
                || s.relink_branch("dev", &Default::default())
            ))
            .is_err()
        );
        drop(dev);
        drop(s);
        let s = Store::open(&dir.path().join("ds"), StoreOptions::default()).unwrap();
        let dev = s.branch("dev").unwrap();
        assert_eq!(dev.head_commit().seq, head, "{point}");
        assert_eq!(dump(&dev), expected, "{point}");
        assert_eq!(
            dump_snap(
                &dev.snapshot_at(&At::Snapshot("keep".into()), &Default::default())
                    .unwrap()
                    .0
            ),
            expected,
            "{point}"
        );
        apply(&dev, "+_:fresh <urn:p> \"after-crash\" .");
        assert_eq!(
            dump(&dev)
                .iter()
                .filter(|line| line.starts_with("_:b"))
                .count(),
            2,
            "{point}"
        );
    }
}

/// A relink that crashed after recording its hold on main's generation, and before
/// the branch's `CURRENT` named the relinked generation, leaves a hold that nothing
/// needs. Main's open releases it even when the branch is never opened again, and
/// main's next compaction can then collect that generation.
#[test]
fn main_open_releases_the_hold_of_an_unpublished_relink() {
    let (dir, s) = setup();
    s.create_branch("dev", &BranchOptions::default()).unwrap();
    let dev = s.branch("dev").unwrap();
    apply(&dev, "+<urn:dev> <urn:p> <urn:x> .");
    apply(&s, "+<urn:later> <urn:p> <urn:x> .");
    s.compact().unwrap();
    let shared = s.snapshot().generation.name.clone();
    let number = commit::generation_number(&shared);
    let held = |s: &Store| {
        let set = s.owned_set().unwrap();
        set.holds_on(s.dataset_id())
            .0
            .iter()
            .any(|(no, _)| *no == number)
    };
    // The image of the files at the crash point. An in-process failure releases the
    // hold as it unwinds, so only a crash leaves it behind.
    let image = dir.path().join("crash");
    let (from, to) = (dir.path().join("ds"), image.clone());
    dev.set_failpoint(
        "relink-held",
        Some(Arc::new(move |_| {
            super::compaction_tests::copy_dir(&from, &to)
        })),
    );
    s.relink_branch("dev", &Default::default()).unwrap();
    drop(dev);
    drop(s);
    let held_on_disk = || {
        let t: serde_json::Value =
            serde_json::from_slice(&std::fs::read(image.join(BRANCHES_FILE)).unwrap()).unwrap();
        t["branches"].as_array().unwrap().iter().any(|e| {
            e["holds"]
                .as_array()
                .is_some_and(|h| h.iter().any(|h| h["generation"] == shared.as_str()))
        })
    };
    assert!(held_on_disk(), "the hold precedes the branch's CURRENT");
    let s = Store::open(&image, StoreOptions::default()).unwrap();
    assert!(!held(&s), "main's open released the stale hold");
    assert!(!held_on_disk(), "the release is durable");
    apply(&s, "+<urn:after> <urn:p> <urn:x> .");
    s.compact().unwrap();
    assert!(
        !image.join(&shared).exists(),
        "nothing holds the generation of the unpublished relink"
    );
    // the branch still reads its own linked generation
    let dev = s.branch("dev").unwrap();
    assert!(has(&dev, "urn:dev") && !has(&dev, "urn:later"));
}

#[test]
fn cancelled_relink_and_damaged_overlay_fail_closed() {
    let (dir, s) = setup();
    s.create_branch("dev", &BranchOptions::default()).unwrap();
    let dev = s.branch("dev").unwrap();
    apply(&dev, "+<urn:branch> <urn:p> <urn:x> .");
    s.compact().unwrap();
    let generation = dev.snapshot().generation.name.clone();
    let cancelled = CompactOptions {
        cancel: Some(Arc::new(AtomicBool::new(true))),
        ..Default::default()
    };
    assert!(matches!(
        s.relink_branch("dev", &cancelled),
        Err(Error::Cancelled)
    ));
    assert_eq!(dev.snapshot().generation.name, generation);
    s.relink_branch("dev", &Default::default()).unwrap();
    let overlay = dev
        .snapshot()
        .generation
        .dir
        .as_ref()
        .unwrap()
        .join(link::OVERLAY_FILE);
    s.create_branch(
        "child",
        &BranchOptions {
            from: "dev".into(),
            ..Default::default()
        },
    )
    .unwrap();
    drop(dev);
    drop(s);
    let mut bytes = std::fs::read(&overlay).unwrap();
    bytes[0] ^= 1;
    std::fs::write(&overlay, &bytes).unwrap();
    assert!(matches!(
        link::read_link_file(overlay.parent().unwrap()),
        Err(Error::Corrupt(_))
    ));
    for quick in [false, true] {
        let report = crate::check::check(
            &dir.path().join("ds"),
            &crate::check::CheckOptions { quick },
        )
        .unwrap();
        assert_eq!(report.status, crate::check::Status::Error);
        assert!(report.checks.iter().any(|c| {
            c.name == "branches"
                && c.issues
                    .iter()
                    .any(|i| i.message.contains("invalid base overlay"))
        }));
    }
    assert_eq!(std::fs::read(&overlay).unwrap(), bytes);
    let s = Store::open(&dir.path().join("ds"), StoreOptions::default()).unwrap();
    assert!(matches!(s.branch("dev"), Err(Error::Corrupt(_))));
    assert!(matches!(s.branch("child"), Err(Error::Corrupt(_))));
}

#[test]
fn relink_capture_materializes_parent_and_child_without_overlay_dependencies() {
    let (dir, s) = setup();
    s.create_branch("dev", &Default::default()).unwrap();
    let dev = s.branch("dev").unwrap();
    apply(&dev, "+_:dev <urn:p> \"first\" .");
    apply(&s, "+<urn:main-only> <urn:p> <urn:x> .");
    s.compact().unwrap();
    s.relink_branch("dev", &Default::default()).unwrap();
    s.create_branch(
        "child",
        &BranchOptions {
            from: "dev".into(),
            ..Default::default()
        },
    )
    .unwrap();
    for name in ["dev", "child"] {
        let branch = s.branch(name).unwrap();
        let expected = dump(&branch);
        let capture = branch
            .materialized_backup_capture(
                name,
                &MemoryCaptureOptions {
                    tmp_dir: dir.path().join(format!("scratch-{name}")),
                    ..Default::default()
                },
            )
            .unwrap();
        assert!(capture.materialized && !capture.in_memory);
        assert!(
            !capture
                .files
                .iter()
                .any(|file| file.path.ends_with("link.json") || file.path.ends_with("base.delta"))
        );
        let path = dir.path().join(format!("restored-{name}"));
        capture.write_to(&path).unwrap();
        let restored = Store::open(&path, Default::default()).unwrap();
        assert_eq!(dump(&restored), expected);
        assert!(restored.snapshot().generation.linked().is_none());
        apply(&restored, "+_:fresh <urn:p> \"second\" .");
        assert_eq!(
            dump(&restored)
                .iter()
                .filter(|q| q.starts_with("_:b"))
                .count(),
            2
        );
    }
}

#[test]
fn relink_cancellation_waiting_for_branch_writer_does_not_wait_for_its_release() {
    let (_dir, s) = setup();
    s.create_branch("dev", &Default::default()).unwrap();
    let dev = s.branch("dev").unwrap();
    let writer = dev.write();
    let cancel = Arc::new(AtomicBool::new(false));
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::scope(|scope| {
        let flag = cancel.clone();
        scope.spawn(|| {
            tx.send(s.relink_branch(
                "dev",
                &CompactOptions {
                    cancel: Some(flag),
                    ..Default::default()
                },
            ))
            .unwrap();
        });
        std::thread::sleep(std::time::Duration::from_millis(30));
        cancel.store(true, Ordering::Relaxed);
        assert!(matches!(
            rx.recv_timeout(std::time::Duration::from_secs(3)).unwrap(),
            Err(Error::Cancelled)
        ));
        drop(writer);
    });
}

#[test]
fn late_rebuild_cancellation_does_not_wait_for_retained_writer() {
    let mut blocked = Vec::new();
    for relink in [false, true] {
        for point in [
            "compact-indexed",
            "compact-catching-up",
            "compact-caught-up",
        ] {
            let (_dir, s) = setup();
            s.create_branch("dev", &Default::default()).unwrap();
            let dev = s.branch("dev").unwrap();
            let before = dump(&dev);
            let generation = dev.snapshot().generation.name.clone();
            let cancel = Arc::new(AtomicBool::new(false));
            let (entered_tx, entered_rx) = std::sync::mpsc::channel();
            let (resume_tx, resume_rx) = std::sync::mpsc::channel();
            let resume_rx = Mutex::new(resume_rx);
            dev.set_failpoint(
                point,
                Some(Arc::new(move |_| {
                    entered_tx.send(()).unwrap();
                    resume_rx.lock().recv().unwrap();
                })),
            );
            let (result_tx, result_rx) = std::sync::mpsc::channel();
            std::thread::scope(|scope| {
                scope.spawn(|| {
                    let options = CompactOptions {
                        cancel: Some(cancel.clone()),
                        ..Default::default()
                    };
                    let result = if relink {
                        s.relink_branch("dev", &options)
                    } else {
                        dev.compact_with(&options)
                    };
                    result_tx.send(result).unwrap();
                });
                entered_rx
                    .recv_timeout(std::time::Duration::from_secs(3))
                    .unwrap();
                let mut writer = dev.write();
                // Admission waits are deliberately entered with cancellation still off;
                // the cleanup checkpoint cancels before the worker can leave its hook.
                if point == "compact-indexed" {
                    cancel.store(true, Ordering::Relaxed);
                }
                resume_tx.send(()).unwrap();
                if point != "compact-indexed" {
                    cancel.store(true, Ordering::Relaxed);
                }
                let result = result_rx.recv_timeout(std::time::Duration::from_millis(300));
                if result.is_err() {
                    blocked.push((relink, point));
                }
                // A retained writer is still usable after rebuild cancellation. This also
                // drains an inactive tap lazily without waiting for its former run.
                let g = writer
                    .intern(&Term::NamedNode(
                        NamedNode::new("urn:cancel-writer").unwrap(),
                    ))
                    .unwrap();
                let p = writer
                    .intern(&Term::NamedNode(NamedNode::new("urn:p").unwrap()))
                    .unwrap();
                let o = writer
                    .intern(&Term::NamedNode(NamedNode::new("urn:o").unwrap()))
                    .unwrap();
                writer.insert([g, p, o, Id::DEFAULT_GRAPH]).unwrap();
                writer.commit().unwrap();
                let result = result.unwrap_or_else(|_| {
                    result_rx
                        .recv_timeout(std::time::Duration::from_secs(3))
                        .unwrap()
                });
                assert!(matches!(result, Err(Error::Cancelled)));
            });
            dev.set_failpoint(point, None);
            assert_eq!(dev.snapshot().generation.name, generation);
            assert!(dump(&dev).is_superset(&before));
            assert!(dev.writer.lock().tap.is_none());
            assert!(!dev.compaction.running.load(Ordering::Acquire));
            let after = dump(&dev);
            s.relink_branch("dev", &Default::default()).unwrap();
            assert_eq!(dump(&dev), after);
        }
    }
    assert!(
        blocked.is_empty(),
        "cancellation waited for writer: {blocked:?}"
    );
}

#[test]
fn a20_diff_across_branches() {
    let (_dir, s) = setup();
    s.create_branch("dev", &BranchOptions::default()).unwrap();
    let dev = s.branch("dev").unwrap();
    apply(
        &dev,
        "+<urn:c> <urn:p> <urn:x> .\n-<urn:b> <urn:name> \"B\" .",
    );
    apply(&s, "+<urn:d> <urn:p> <urn:x> .");
    let d = s
        .branch_diff("main", &At::Head, "dev", &At::Head, &Default::default())
        .unwrap();
    let (main, dev_d) = (dump(&s), dump(&dev));
    let added: BTreeSet<String> = dev_d.difference(&main).cloned().collect();
    let removed: BTreeSet<String> = main.difference(&dev_d).cloned().collect();
    let got_add: BTreeSet<String> = d
        .iter()
        .filter(|(op, _)| *op == diff::DiffOp::Add)
        .map(|(_, q)| crate::annotations::nquads_line(&q))
        .collect();
    let got_rm: BTreeSet<String> = d
        .iter()
        .filter(|(op, _)| *op == diff::DiffOp::Remove)
        .map(|(_, q)| crate::annotations::nquads_line(&q))
        .collect();
    assert_eq!(got_add, added);
    assert_eq!(got_rm, removed);
}

#[test]
fn branches_of_branches_and_the_depth_limit() {
    let dir = tempfile::tempdir().unwrap();
    let opts = StoreOptions {
        max_branch_depth: 2,
        ..Default::default()
    };
    let s = Store::open(&dir.path().join("ds"), opts).unwrap();
    apply(&s, "+<urn:a> <urn:p> <urn:x> .");
    let mut from = "main".to_string();
    for (i, name) in ["b1", "b2", "b3"].iter().enumerate() {
        s.create_branch(
            name,
            &BranchOptions {
                from: from.clone(),
                ..Default::default()
            },
        )
        .unwrap();
        let b = s.branch(name).unwrap();
        apply(&b, &format!("+<urn:{name}> <urn:p> <urn:x> ."));
        assert_eq!(dump(&b).len(), i + 2);
        from = name.to_string();
    }
    // b3's link would chain three segments: it was built instead
    let info = s.branch_info("b3").unwrap();
    assert!(!info.storage.linked);
    assert_eq!(info.storage.generation, "gen-0001");
    assert!(s.branch_info("b2").unwrap().storage.linked);
    let want = dump(&s.branch("b3").unwrap());
    drop(s);
    let s = Store::open(&dir.path().join("ds"), StoreOptions::default()).unwrap();
    assert_eq!(dump(&s.branch("b3").unwrap()), want);
    // merges up the chain
    merged(merge(&s, "b3", "b2", &Default::default()));
    merged(merge(&s, "b2", "b1", &Default::default()));
    merged(merge(&s, "b1", "main", &Default::default()));
    assert_eq!(dump(&s), want);
}

#[test]
fn limits_and_names() {
    let dir = tempfile::tempdir().unwrap();
    let opts = StoreOptions {
        max_branches: 2,
        ..Default::default()
    };
    let s = Store::open(&dir.path().join("ds"), opts).unwrap();
    for bad in ["", "head", "123", "-x", "a/b", &"x".repeat(65)] {
        assert_eq!(
            code(&s.create_branch(bad, &Default::default()).unwrap_err()),
            "invalid-branch",
            "{bad}"
        );
    }
    assert_eq!(
        code(&s.create_branch("main", &Default::default()).unwrap_err()),
        "branch-exists"
    );
    s.create_branch("dev", &Default::default()).unwrap();
    assert_eq!(
        code(&s.create_branch("dev", &Default::default()).unwrap_err()),
        "branch-exists"
    );
    assert_eq!(
        code(&s.create_branch("dev2", &Default::default()).unwrap_err()),
        "branch-limit"
    );
    let mem = Store::in_memory(Default::default());
    mem.create_branch("dev", &Default::default()).unwrap();
    assert_eq!(mem.branches().unwrap().len(), 2);
}

/// A21: random histories. After each merge with `union` and the quad scope, the
/// target equals the three-way rule applied to dumps of the base, ours and theirs.
#[test]
fn a21_random_histories_follow_the_three_way_rule() {
    let mut x = 0x9e37_79b9_7f4a_7c15u64;
    let mut next = move || {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        x
    };
    let runs: usize = std::env::var("SPARKLES_A21_RUNS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(40);
    for run in 0..runs {
        let dir = tempfile::tempdir().unwrap();
        let opts = StoreOptions {
            bulk_threshold: 40,
            ..Default::default()
        };
        let s = Store::open(&dir.path().join("ds"), opts).unwrap();
        let names = ["main", "b1", "b2"];
        // a dump per (branch, seq), for the base state
        let mut states: std::collections::HashMap<(uuid::Uuid, u64), BTreeSet<String>> =
            Default::default();
        let record = |s: &Store, st: &mut std::collections::HashMap<_, _>, name: &str| {
            let b = s.branch(name).unwrap();
            st.insert((b.dataset_id(), b.head_commit().seq), dump(&b));
        };
        record(&s, &mut states, "main");
        let mut created = vec!["main"];
        for _step in 0..30 {
            let r = next() % 100;
            let name = created[(next() as usize) % created.len()];
            if r < 55 {
                // a write: inserts and deletes over a small universe
                let b = s.branch(name).unwrap();
                let mut lines = String::new();
                for _ in 0..(1 + next() % 4) {
                    let (sx, px, ox) = (next() % 4, next() % 3, next() % 4);
                    let g = if next() % 4 == 0 { " <urn:g>" } else { "" };
                    let op = if next() % 3 == 0 { "-" } else { "+" };
                    lines.push_str(&format!("{op}<urn:s{sx}> <urn:p{px}> <urn:o{ox}>{g} .\n"));
                }
                if next() % 5 == 0 {
                    lines.push_str("+<urn:s0> <urn:p0> _:fresh .\n");
                }
                apply(&b, &lines);
                drop(b);
                record(&s, &mut states, name);
            } else if r < 62 {
                // a bulk commit or a compaction
                let b = s.branch(name).unwrap();
                if next() % 2 == 0 {
                    b.compact().unwrap();
                } else {
                    let mut nt = String::new();
                    for i in 0..50 {
                        nt.push_str(&format!(
                            "<urn:bulk{run}x{i}> <urn:p0> <urn:o{}> .\n",
                            i % 3
                        ));
                    }
                    b.load(&[Source::from_bytes(
                        nt.into_bytes(),
                        crate::io::RdfFormat::NTriples,
                        None,
                    )])
                    .unwrap();
                    drop(b);
                    record(&s, &mut states, name);
                }
            } else if r < 72 && created.len() < names.len() {
                let new = names[created.len()];
                s.create_branch(
                    new,
                    &BranchOptions {
                        from: name.to_string(),
                        ..Default::default()
                    },
                )
                .unwrap();
                created.push(new);
                record(&s, &mut states, new);
            } else if created.len() > 1 {
                let other = created[(next() as usize) % created.len()];
                if other == name {
                    continue;
                }
                let (src, tgt) = (s.branch(other).unwrap(), s.branch(name).unwrap());
                let sc = CommitRef {
                    branch_id: src.dataset_id(),
                    seq: src.head_commit().seq,
                };
                let tc = CommitRef {
                    branch_id: tgt.dataset_id(),
                    seq: tgt.head_commit().seq,
                };
                let (theirs, ours) = (dump(&src), dump(&tgt));
                drop((src, tgt));
                let set = s.branching.set().unwrap();
                let bases = set.merge_bases(sc, tc).unwrap();
                let base = bases[0];
                let o = MergeOptions {
                    scope: ConflictScope::Quad,
                    on_conflict: Some(Take::Union),
                    base: Some(base),
                    include_inferences: true,
                    ..Default::default()
                };
                let base_state = states
                    .get(&(base.branch_id, base.seq))
                    .cloned()
                    .unwrap_or_else(|| {
                        let n = set.name_of(base.branch_id).unwrap();
                        let (snap, _) = s
                            .branch_snapshot_at(&n, &At::Commit(base.seq), &Default::default())
                            .unwrap();
                        dump_snap(&snap)
                    });
                let out = s.merge(other, name, &o).unwrap();
                let tgt = s.branch(name).unwrap();
                let got = dump(&tgt);
                drop(tgt);
                // the three-way rule on the dumps, blank nodes by label
                let mut want = BTreeSet::new();
                for q in base_state.iter().chain(&ours).chain(&theirs) {
                    let (b, o_, t) = (base_state.contains(q), ours.contains(q), theirs.contains(q));
                    let keep = if o_ == t {
                        o_
                    } else if o_ == b {
                        t
                    } else {
                        o_
                    };
                    if keep {
                        want.insert(q.clone());
                    }
                }
                assert_eq!(got, want, "run {run}: merge {other} into {name}: {out:?}");
                record(&s, &mut states, name);
            }
        }
        // everything survives a reopen
        let all: Vec<(String, BTreeSet<String>)> = created
            .iter()
            .map(|n| (n.to_string(), dump(&s.branch(n).unwrap())))
            .collect();
        drop(s);
        let s = Store::open(&dir.path().join("ds"), StoreOptions::default()).unwrap();
        for (n, d) in all {
            assert_eq!(
                dump(&s.branch(&n).unwrap()),
                d,
                "run {run}: {n} after reopen"
            );
        }
    }
}

/// With the cell scope, the reported conflicts are those computed from the dumps.
#[test]
fn a21_cell_conflicts_match_the_dumps() {
    let mut x = 0x1234_5678_9abc_def1u64;
    let mut next = move || {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        x
    };
    for run in 0..30 {
        let dir = tempfile::tempdir().unwrap();
        let s = Store::open(&dir.path().join("ds"), StoreOptions::default()).unwrap();
        let mut init = String::new();
        for i in 0..6 {
            init.push_str(&format!(
                "+<urn:s{}> <urn:p{}> <urn:o{i}> .\n",
                i % 3,
                i % 2
            ));
        }
        apply(&s, &init);
        s.create_branch("dev", &Default::default()).unwrap();
        let dev = s.branch("dev").unwrap();
        let base = dump(&s);
        for st in [&s, &*dev] {
            let mut lines = String::new();
            for _ in 0..3 {
                let op = if next() % 2 == 0 { "-" } else { "+" };
                lines.push_str(&format!(
                    "{op}<urn:s{}> <urn:p{}> <urn:o{}> .\n",
                    next() % 3,
                    next() % 2,
                    next() % 6
                ));
            }
            apply(st, &lines);
        }
        let (ours, theirs) = (dump(&s), dump(&dev));
        let cell = |l: &String| l.split(' ').take(2).collect::<Vec<_>>().join(" ");
        let cells: BTreeSet<String> = base.iter().chain(&ours).chain(&theirs).map(cell).collect();
        let mut want = BTreeSet::new();
        for c in cells {
            let pick = |d: &BTreeSet<String>| -> BTreeSet<String> {
                d.iter().filter(|l| cell(l) == c).cloned().collect()
            };
            let (b, o, t) = (pick(&base), pick(&ours), pick(&theirs));
            if b != o && b != t && o != t {
                want.insert(c);
            }
        }
        let got: BTreeSet<String> = match s.merge("dev", "main", &Default::default()).unwrap() {
            MergeOutcome::Conflicts(c) => c
                .cells
                .iter()
                .map(|c| format!("{} {}", c.subject, c.predicate.clone().unwrap()))
                .collect(),
            _ => BTreeSet::new(),
        };
        assert_eq!(got, want, "run {run}");
    }
}

/// A linked branch whose delta adds no terms compacts partially, copying its upstream's
/// vocabulary.
#[test]
fn a_linked_branch_compacts_partially_from_its_upstreams_files() {
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(&dir.path().join("ds"), StoreOptions::default()).unwrap();
    let mut nt = String::new();
    for i in 0..2000 {
        nt.push_str(&format!("<urn:s{i}> <urn:p> <urn:o{}> .\n", i % 50));
    }
    s.load_base(&[Source::from_bytes(
        nt.into_bytes(),
        crate::io::RdfFormat::NTriples,
        None,
    )])
    .unwrap();
    s.create_branch("dev", &BranchOptions::default()).unwrap();
    let dev = s.branch("dev").unwrap();
    // only terms the base vocabulary has, and numbers
    apply(
        &dev,
        "+<urn:s1> <urn:p> <urn:o7> .\n-<urn:s2> <urn:p> <urn:o2> .\n+<urn:s3> <urn:p> \"5\"^^<http://www.w3.org/2001/XMLSchema#integer> .",
    );
    let before = dump(&dev);
    let r = dev
        .compact_with(&CompactOptions {
            partial: Some(PartialMode::Always),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(r.mode, "partial", "{r:?}");
    assert_eq!(dump(&dev), before);
    assert!(dev.snapshot().generation.linked().is_none());
    drop(dev);
    drop(s);
    let s = Store::open(&dir.path().join("ds"), StoreOptions::default()).unwrap();
    assert_eq!(dump(&s.branch("dev").unwrap()), before);
}

/// A18: the first rebuild of a linked branch adds a full index, so it is refused over the
/// dataset's quota, and the compaction status says so; writes that fit go on.
#[test]
fn a18_the_first_rebuild_of_a_linked_branch_keeps_the_quota() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("ds");
    let s = Store::open(&root, StoreOptions::default()).unwrap();
    let mut nt = String::new();
    for i in 0..5000 {
        nt.push_str(&format!("<urn:s{i}> <urn:p> \"value {i}\" .\n"));
    }
    s.load(&[Source::from_bytes(
        nt.into_bytes(),
        crate::io::RdfFormat::NTriples,
        None,
    )])
    .unwrap();
    s.create_branch("dev", &BranchOptions::default()).unwrap();
    let dev = s.branch("dev").unwrap();
    apply(&dev, "+<urn:new> <urn:p> <urn:x> .");
    // the change logs' background writer records the load and the branch's commit
    // after them: wait for it, and measure the directory afresh, or a later walk finds
    // more bytes than the quota was set from
    s.flush_change_log().unwrap();
    dev.flush_change_log().unwrap();
    s.quota.invalidate();
    let used = s.disk_usage();
    // Leave room for a small write while the staged index itself exceeds the quota.
    s.set_quota(Some(used + (16 << 10))).unwrap();
    let b = dev.compaction_blocker(false).expect("the quota blocks it");
    assert_eq!(b.reason, "quota", "{}", b.detail);
    let e = dev.compact().unwrap_err();
    assert!(
        matches!(&e, Error::BudgetExceeded(b) if b.kind == crate::BudgetKind::DatasetBytes),
        "{e}"
    );
    assert!(dev.snapshot().generation.linked().is_some());
    let id = s.branch_id_of("dev").unwrap();
    assert!(
        !root
            .join("branches")
            .join(id.to_string())
            .join("gen-0002")
            .exists()
    );
    // writes that fit still succeed
    apply(&dev, "+<urn:new2> <urn:p> <urn:x> .");
    assert!(has(&dev, "urn:new2"));
}

/// The scratch mark of C17 §5.7: set on a branch, kept across a reopen, listed, and
/// never on `main`.
#[test]
fn scratch_marks_persist() {
    let (dir, s) = setup();
    s.create_branch("try", &BranchOptions::default()).unwrap();
    assert!(s.branch_info("try").unwrap().scratch.is_none());
    let mark = crate::branch::Scratch {
        creator: "user:agent-7".into(),
        keep: false,
        shared_with: Vec::new(),
        review_queue: None,
    };
    let info = s.set_branch_scratch("try", Some(mark.clone())).unwrap();
    assert_eq!(info.scratch.as_ref().unwrap().creator, "user:agent-7");
    assert_eq!(
        code(&s.set_branch_scratch("main", Some(mark)).unwrap_err()),
        "invalid-branch"
    );
    drop(s);
    let s = Store::open(&dir.path().join("ds"), StoreOptions::default()).unwrap();
    let list = s.branches().unwrap();
    let b = |n: &str| list.iter().find(|b| b.name == n).unwrap().clone();
    assert_eq!(b("try").scratch.unwrap().creator, "user:agent-7");
    assert!(b("main").scratch.is_none());
    s.set_branch_scratch("try", None).unwrap();
    assert!(s.branch_info("try").unwrap().scratch.is_none());
}

/// A `git/` name stamps the table as format 5 while it is live, retired or deleted, so a
/// release that cannot read the name refuses the table instead of misreading it.
#[test]
fn git_tracking_names_keep_table_format_five_after_deletion_and_retirement() {
    for retire in [false, true] {
        let (dir, s) = setup();
        let format = || -> serde_json::Value {
            let t: serde_json::Value = serde_json::from_slice(
                &std::fs::read(dir.path().join("ds").join(BRANCHES_FILE)).unwrap(),
            )
            .unwrap();
            t["format"].clone()
        };
        let name = "git/origin/main";
        s.create_git_tracking_branch_with_memory_init(name, &BranchOptions::default(), |_, _| {
            Ok(|| ())
        })
        .unwrap();
        assert_eq!(format(), 5);
        if retire {
            s.create_branch(
                "child",
                &BranchOptions {
                    from: name.into(),
                    ..Default::default()
                },
            )
            .unwrap();
        }
        s.delete_branch_with(
            name,
            &crate::branch::DeleteOptions {
                force: true,
                reparent: retire,
                release_holds: false,
            },
        )
        .unwrap();
        assert!(s.branch_info(name).is_err());
        assert_eq!(format(), 5, "retire={retire}");
        drop(s);
        let s = Store::open(&dir.path().join("ds"), StoreOptions::default()).unwrap();
        assert_eq!(format(), 5, "retire={retire} after reopen");
        drop(s);
    }
}

#[test]
fn kept_scratch_marks_need_table_format_three() {
    let (dir, s) = setup();
    let table = || -> serde_json::Value {
        serde_json::from_slice(&std::fs::read(dir.path().join("ds").join(BRANCHES_FILE)).unwrap())
            .unwrap()
    };
    s.create_branch("try", &BranchOptions::default()).unwrap();
    let mark = |keep| crate::branch::Scratch {
        creator: "user:agent-7".into(),
        keep,
        shared_with: Vec::new(),
        review_queue: None,
    };
    s.set_branch_scratch("try", Some(mark(false))).unwrap();
    assert_eq!(table()["format"], 1, "a scratch mark alone is format 1");
    assert!(table()["branches"][0]["scratch"].get("keep").is_none());
    let info = s.set_branch_scratch("try", Some(mark(true))).unwrap();
    assert!(info.scratch.unwrap().keep);
    let t = table();
    assert_eq!(t["format"], 3, "{t}");
    assert_eq!(t["branches"][0]["scratch"]["keep"], true, "{t}");
    // a release that reads format 2 refuses the table instead of expiring the branch,
    // and this one refuses a format past its own (7, for scratch handoffs)
    crate::formats::check_settings(BRANCHES_FILE, &t).unwrap();
    let mut newer = t.clone();
    newer["format"] = 9.into();
    assert!(matches!(
        crate::formats::check_settings(BRANCHES_FILE, &newer),
        Err(Error::Unsupported(_))
    ));
    // handing off a scratch branch stamps format 7 and persists across reopen
    let handoff = crate::branch::Scratch {
        creator: "user:agent-7".into(),
        keep: true,
        shared_with: vec!["user:reviewer".into()],
        review_queue: None,
    };
    let info = s.set_branch_scratch("try", Some(handoff)).unwrap();
    assert_eq!(
        info.scratch.as_ref().unwrap().shared_with,
        vec!["user:reviewer"]
    );
    let t7 = table();
    assert_eq!(t7["format"], 7, "{t7}");
    assert_eq!(
        t7["branches"][0]["scratch"]["sharedWith"],
        serde_json::json!(["user:reviewer"]),
        "{t7}"
    );
    crate::formats::check_settings(BRANCHES_FILE, &t7).unwrap();
    drop(s);
    let s = Store::open(&dir.path().join("ds"), StoreOptions::default()).unwrap();
    let persisted = s.branch_info("try").unwrap().scratch.unwrap();
    assert!(persisted.keep);
    assert_eq!(persisted.shared_with, vec!["user:reviewer"]);
    assert!(persisted.allows_participant("user:agent-7"));
    assert!(persisted.allows_participant("user:reviewer"));
    assert!(!persisted.allows_participant("user:other"));
    // clearing the mark returns the table to format 1
    s.set_branch_scratch("try", None).unwrap();
    assert_eq!(table()["format"], 1);
}

/// P2-5: reparent-deleting a handed-off scratch branch with a child clears its scratch
/// mark on retirement and never serializes format-7 fields under an older table format.
#[test]
fn scratch_marks_reparent_delete_clears_handoff_and_keeps_format_valid() {
    let (dir, s) = setup();
    let table = || -> serde_json::Value {
        serde_json::from_slice(&std::fs::read(dir.path().join("ds").join(BRANCHES_FILE)).unwrap())
            .unwrap()
    };
    s.create_branch("parent", &BranchOptions::default())
        .unwrap();
    s.set_branch_scratch(
        "parent",
        Some(crate::branch::Scratch {
            creator: "user:worker".into(),
            keep: true,
            shared_with: vec!["user:reviewer".into()],
            review_queue: Some(crate::branch::ReviewQueue {
                kind: "sparqlUpdates".into(),
                agent: "worker".into(),
                target: "main".into(),
            }),
        }),
    )
    .unwrap();
    assert_eq!(table()["format"], 7);
    s.create_branch(
        "child",
        &BranchOptions {
            from: "parent".into(),
            ..Default::default()
        },
    )
    .unwrap();
    s.delete_branch_with(
        "parent",
        &crate::branch::DeleteOptions {
            force: true,
            reparent: true,
            release_holds: false,
        },
    )
    .unwrap();
    let t = table();
    assert_eq!(t["retired"].as_array().unwrap().len(), 1, "{t}");
    assert!(
        t["retired"][0].get("scratch").is_none(),
        "retired branch must clear active scratch/handoff mark: {t}"
    );
    assert_eq!(
        t["format"], 2,
        "retired without format-7 fields stays format 2: {t}"
    );
    crate::formats::check_settings(BRANCHES_FILE, &t).unwrap();
    drop(s);
    let s = Store::open(&dir.path().join("ds"), StoreOptions::default()).unwrap();
    assert!(s.branch_info("child").is_ok());
    assert!(s.branch_info("parent").is_err());
}

/// P2-6: a handoff or revocation concurrent with branch creation must not be overwritten
/// on disk by a stale branch-table clone.
#[test]
fn scratch_marks_handoff_concurrent_with_branch_create_persists() {
    let (dir, s) = setup();
    s.create_branch("handed", &BranchOptions::default())
        .unwrap();
    s.set_branch_scratch(
        "handed",
        Some(crate::branch::Scratch {
            creator: "user:worker".into(),
            keep: false,
            shared_with: Vec::new(),
            review_queue: None,
        }),
    )
    .unwrap();
    s.set_failpoint(
        "branch-create-before-table-write",
        Some(std::sync::Arc::new(|s_hook| {
            // Persist a handoff while `create_branch` is about to write `branches.json`.
            s_hook
                .set_branch_scratch(
                    "handed",
                    Some(crate::branch::Scratch {
                        creator: "user:worker".into(),
                        keep: true,
                        shared_with: vec!["user:reviewer".into()],
                        review_queue: None,
                    }),
                )
                .unwrap();
        })),
    );
    s.create_branch("other", &BranchOptions::default()).unwrap();
    s.set_failpoint("branch-create-before-table-write", None);
    drop(s);
    let reopened = Store::open(&dir.path().join("ds"), StoreOptions::default()).unwrap();
    assert!(reopened.branch_info("other").is_ok());
    let handed = reopened.branch_info("handed").unwrap().scratch.unwrap();
    assert!(handed.keep);
    assert_eq!(handed.shared_with, vec!["user:reviewer"]);
}

/// P2-8: canonical principal ID validation for `Scratch::validate_shared_with`.
#[test]
fn scratch_marks_validate_shared_with_canonical_ids() {
    use crate::branch::Scratch;
    let ok = Scratch::validate_shared_with(&[
        "user:claire".into(),
        " token:tok_1 ".into(),
        "user:claire".into(),
        "oidc:alice@example.org".into(),
        "proxy:svc".into(),
        "anonymous".into(),
        "local".into(),
    ])
    .unwrap();
    assert_eq!(
        ok,
        vec![
            "anonymous",
            "local",
            "oidc:alice@example.org",
            "proxy:svc",
            "token:tok_1",
            "user:claire",
        ]
    );
    for bad in [
        "",
        "   ",
        "claire",
        "user:",
        "user:   ",
        "user: leading",
        "unknown:bob",
        "anonymous:extra",
        "local:extra",
        "user:bad\nline",
        &format!("user:{}", "a".repeat(200)),
    ] {
        assert!(
            Scratch::validate_shared_with(&[bad.to_string()]).is_err(),
            "expected invalid principal id: {bad:?}"
        );
    }
    let too_many: Vec<String> = (0..=crate::branch::MAX_HANDOFF_RECIPIENTS)
        .map(|i| format!("user:u{i}"))
        .collect();
    assert!(Scratch::validate_shared_with(&too_many).is_err());
}

/// P1-3 (core): UUID-bound scratch update and delete refuse a replacement branch.
#[test]
fn scratch_marks_uuid_bound_update_and_delete_refuse_replacement() {
    let (_dir, s) = setup();
    let orig = s
        .create_branch("ephemeral", &BranchOptions::default())
        .unwrap();
    s.set_branch_scratch(
        "ephemeral",
        Some(crate::branch::Scratch {
            creator: "user:alice".into(),
            keep: false,
            shared_with: Vec::new(),
            review_queue: None,
        }),
    )
    .unwrap();
    // Replace branch under the same name.
    s.delete_branch("ephemeral", true).unwrap();
    let replacement = s
        .create_branch("ephemeral", &BranchOptions::default())
        .unwrap();
    assert_ne!(orig.id, replacement.id);
    s.set_branch_scratch(
        "ephemeral",
        Some(crate::branch::Scratch {
            creator: "user:bob".into(),
            keep: false,
            shared_with: Vec::new(),
            review_queue: None,
        }),
    )
    .unwrap();
    let err = s
        .update_branch_scratch_id("ephemeral", orig.id, None, |sc| {
            if let Some(sc) = sc {
                sc.shared_with = vec!["user:evil".into()];
            }
            Ok(())
        })
        .unwrap_err();
    assert_eq!(code(&err), "branch-changed");
    let err_del = s
        .delete_branch_with_id(
            "ephemeral",
            orig.id,
            &crate::branch::DeleteOptions {
                force: true,
                ..Default::default()
            },
        )
        .unwrap_err();
    assert_eq!(code(&err_del), "branch-changed");
    // Bob's replacement branch is untouched.
    let current = s.branch_info("ephemeral").unwrap();
    assert_eq!(current.id, replacement.id);
    assert_eq!(current.scratch.as_ref().unwrap().creator, "user:bob");
    assert!(current.scratch.as_ref().unwrap().shared_with.is_empty());
}

// Run potentially self-deadlocking operations in a child so the failing control
// can always be killed and reaped without stranding a test worker or temp store.
fn branch_reentrancy_subprocess(test: &str, scenario: &str) {
    use std::time::{Duration, Instant};
    let root = tempfile::tempdir().unwrap();
    let mut child = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", test, "--nocapture"])
        .env("SPARKLES_BRANCH_REENTRANCY", scenario)
        .env("SPARKLES_BRANCH_REENTRANCY_ROOT", root.path())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            assert!(status.success(), "{scenario} failed: {status}");
            return;
        }
        if Instant::now() >= deadline {
            child.kill().unwrap();
            child.wait().unwrap();
            panic!("{scenario} did not finish within 15 seconds; child killed and reaped");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn branch_reentrancy_case(operation: &str, memory: bool) {
    let root =
        std::path::PathBuf::from(std::env::var_os("SPARKLES_BRANCH_REENTRANCY_ROOT").unwrap());
    let s = if memory {
        Store::in_memory(Default::default())
    } else {
        Store::open(&root.join("ds"), Default::default()).unwrap()
    };
    s.create_branch("dev", &BranchOptions::default()).unwrap();
    s.set_branch_note("dev", Some("original".into())).unwrap();
    let dev = s.branch("dev").unwrap();
    let mut writer = dev.write();
    let result = match operation {
        "delete" => s.delete_branch("dev", false),
        "force" => s.delete_branch_with(
            "dev",
            &crate::branch::DeleteOptions {
                force: true,
                ..Default::default()
            },
        ),
        "note" => s
            .set_branch_note("dev", Some("replacement".into()))
            .map(|_| ()),
        "clear" => s.set_branch_note("dev", None).map(|_| ()),
        _ => panic!("unknown case {operation}"),
    };
    let error = result.unwrap_err();
    assert!(matches!(error, Error::Conflict(_)), "{error:?}");
    assert_eq!(error.code(), "conflict");
    let q = oxttl::NQuadsParser::new()
        .for_slice(b"<urn:retained> <urn:p> <urn:o> .")
        .next()
        .unwrap()
        .unwrap();
    let ids = writer.encode_quad(&q, &mut Default::default()).unwrap();
    writer.insert(ids).unwrap();
    writer.commit().unwrap();
    assert!(has(&dev, "urn:retained"));
    assert_eq!(
        s.branch_info("dev").unwrap().note.as_deref(),
        Some("original")
    );
    if operation == "note" || operation == "clear" {
        let note = (operation == "note").then(|| "replacement".to_string());
        assert_eq!(s.set_branch_note("dev", note.clone()).unwrap().note, note);
    } else {
        assert_eq!(
            code(&s.delete_branch("dev", false).unwrap_err()),
            "unmerged"
        );
        s.delete_branch("dev", true).unwrap();
        assert_eq!(code(&s.branch_info("dev").unwrap_err()), "no-such-branch");
    }
}

#[test]
fn branch_reentrancy_delete() {
    const TEST: &str = "store::branch_tests::branch_reentrancy_delete";
    if let Ok(scenario) = std::env::var("SPARKLES_BRANCH_REENTRANCY") {
        let (operation, storage) = scenario.split_once('-').unwrap();
        branch_reentrancy_case(operation, storage == "memory");
        return;
    }
    for scenario in [
        "delete-persistent",
        "force-persistent",
        "delete-memory",
        "force-memory",
    ] {
        branch_reentrancy_subprocess(TEST, scenario);
    }
}

#[test]
fn branch_reentrancy_note() {
    const TEST: &str = "store::branch_tests::branch_reentrancy_note";
    if let Ok(scenario) = std::env::var("SPARKLES_BRANCH_REENTRANCY") {
        let (operation, storage) = scenario.split_once('-').unwrap();
        branch_reentrancy_case(operation, storage == "memory");
        return;
    }
    for scenario in [
        "note-persistent",
        "clear-persistent",
        "note-memory",
        "clear-memory",
    ] {
        branch_reentrancy_subprocess(TEST, scenario);
    }
}

fn branch_reentrancy_controls(memory: bool) {
    let root =
        std::path::PathBuf::from(std::env::var_os("SPARKLES_BRANCH_REENTRANCY_ROOT").unwrap());
    let s = if memory {
        Store::in_memory(Default::default())
    } else {
        Store::open(&root.join("ds"), Default::default()).unwrap()
    };
    s.create_branch("dev", &Default::default()).unwrap();
    s.create_branch("peer", &Default::default()).unwrap();
    s.create_branch(
        "child",
        &BranchOptions {
            from: "dev".into(),
            ..Default::default()
        },
    )
    .unwrap();
    // A copied dataset has the same persistent UUIDs but distinct Store openings.
    let copy = if memory {
        Store::in_memory(Default::default())
    } else {
        super::compaction_tests::copy_dir(&root.join("ds"), &root.join("copy"));
        let copy = Store::open(&root.join("copy"), Default::default()).unwrap();
        assert_eq!(copy.dataset_id(), s.dataset_id());
        copy
    };
    let dev = s.branch("dev").unwrap();
    let writer = dev.write();
    assert!(matches!(s.branch_info("dev"), Err(Error::Conflict(_))));
    assert!(matches!(s.branch_info("child"), Err(Error::Conflict(_))));
    assert!(matches!(
        s.set_branch_note("child", Some("refused".into())),
        Err(Error::Conflict(_))
    ));
    assert!(matches!(
        s.set_branch_protected("dev", true),
        Err(Error::Conflict(_))
    ));
    assert!(matches!(
        s.set_branch_scratch("dev", None),
        Err(Error::Conflict(_))
    ));
    assert_eq!(
        code(
            &s.set_branch_note("dev", Some("x".repeat(1025)))
                .unwrap_err()
        ),
        "invalid-branch"
    );
    assert_eq!(
        code(&s.set_branch_note("missing", None).unwrap_err()),
        "no-such-branch"
    );
    assert_eq!(
        code(&s.delete_branch("missing", false).unwrap_err()),
        "no-such-branch"
    );
    assert_eq!(
        code(&s.delete_branch("main", true).unwrap_err()),
        "invalid-branch"
    );
    assert_eq!(
        code(&s.delete_branch("dev", false).unwrap_err()),
        "has-children"
    );
    assert_eq!(
        s.set_branch_note("peer", Some("allowed".into()))
            .unwrap()
            .note
            .as_deref(),
        Some("allowed")
    );
    s.delete_branch("peer", false).unwrap();
    // With no own commits, deleting child does not need dev's head. Only the
    // optional cleanup tail encounters the unrelated caller-owned dev writer.
    s.delete_branch("child", false).unwrap();
    copy.set_branch_note("main", Some("independent".into()))
        .unwrap();
    if !memory {
        copy.set_branch_note("dev", Some("independent".into()))
            .unwrap();
        copy.delete_branch("peer", false).unwrap();
    }
    drop(writer);
    assert!(!s.branch_info("dev").unwrap().protected);
    assert_eq!(s.set_branch_note("dev", None).unwrap().note, None);
    let writer = s.write();
    assert!(matches!(
        s.set_branch_note("main", Some("refused".into())),
        Err(Error::Conflict(_))
    ));
    assert!(matches!(
        s.set_branch_note("dev", Some("refused".into())),
        Err(Error::Conflict(_))
    ));
    drop(writer);
    assert_eq!(s.branch_info("main").unwrap().note, None);
    assert_eq!(s.branch_info("dev").unwrap().note, None);
    // Drop and unwind both remove the ownership entry, without poisoning Store.
    let refused = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _writer = dev.write();
        panic!("release writer through unwind");
    }));
    assert!(refused.is_err());
    s.set_branch_note("dev", Some("after unwind".into()))
        .unwrap();
    s.delete_branch("dev", false).unwrap();
}

fn branch_reentrancy_cross_thread(operation: &str, memory: bool) {
    use std::sync::mpsc;
    use std::time::Duration;
    let root =
        std::path::PathBuf::from(std::env::var_os("SPARKLES_BRANCH_REENTRANCY_ROOT").unwrap());
    let s = if memory {
        Store::in_memory(Default::default())
    } else {
        Store::open(&root.join("ds"), Default::default()).unwrap()
    };
    s.create_branch("dev", &Default::default()).unwrap();
    let dev = s.branch("dev").unwrap();
    let writer = dev.write();
    let (started_tx, started_rx) = mpsc::channel();
    let (done_tx, done_rx) = mpsc::channel();
    std::thread::scope(|scope| {
        let worker = scope.spawn(|| {
            started_tx.send(()).unwrap();
            let result = if operation == "note" {
                s.set_branch_note("dev", Some("waited".into())).map(|_| ())
            } else {
                s.delete_branch("dev", false)
            };
            done_tx.send(result).unwrap();
        });
        started_rx.recv_timeout(Duration::from_secs(3)).unwrap();
        let early = done_rx.recv_timeout(Duration::from_millis(100));
        // Always release before assertions or the scoped worker could strand a
        // failing control. The outer subprocess deadline bounds every other wait.
        drop(writer);
        assert!(
            matches!(early, Err(mpsc::RecvTimeoutError::Timeout)),
            "{early:?}"
        );
        done_rx
            .recv_timeout(Duration::from_secs(5))
            .unwrap()
            .unwrap();
        worker.join().unwrap();
    });
    if operation == "note" {
        assert_eq!(
            s.branch_info("dev").unwrap().note.as_deref(),
            Some("waited")
        );
    } else {
        assert_eq!(code(&s.branch_info("dev").unwrap_err()), "no-such-branch");
    }
}

fn branch_reentrancy_cleanup(main: bool) {
    let root =
        std::path::PathBuf::from(std::env::var_os("SPARKLES_BRANCH_REENTRANCY_ROOT").unwrap());
    let s = Store::open(&root.join("ds"), Default::default()).unwrap();
    apply(&s, "+<urn:initial> <urn:p> <urn:o> .");
    let dev = if main {
        None
    } else {
        s.create_branch("dev", &Default::default()).unwrap();
        let dev = s.branch("dev").unwrap();
        apply(&dev, "+<urn:branch-own> <urn:p> <urn:o> .");
        Some(dev)
    };
    let upstream: &Store = dev.as_ref().map_or(&s, |store| &**store);
    // Build an owned generation so a child holds exactly these old files.
    upstream.compact().unwrap();
    let held = upstream
        .root()
        .unwrap()
        .join(&upstream.snapshot().generation.name);
    s.create_branch(
        "child",
        &BranchOptions {
            from: if main { "main" } else { "dev" }.into(),
            ..Default::default()
        },
    )
    .unwrap();
    apply(upstream, "+<urn:later> <urn:p> <urn:o> .");
    upstream.compact().unwrap();
    assert!(
        held.exists(),
        "child must retain the old upstream generation"
    );
    let writer = upstream.write();
    s.delete_branch("child", false).unwrap();
    assert!(
        held.exists(),
        "unrelated caller-owned writer postpones collection"
    );
    drop(writer);
    assert_eq!(code(&s.branch_info("child").unwrap_err()), "no-such-branch");
    upstream.compact().unwrap();
    assert!(
        !held.exists(),
        "ordinary compaction collects the released generation"
    );
    assert!(has(upstream, "urn:initial") && has(upstream, "urn:later"));
}

#[test]
fn branch_reentrancy_independence_and_cleanup() {
    const TEST: &str = "store::branch_tests::branch_reentrancy_independence_and_cleanup";
    if let Ok(scenario) = std::env::var("SPARKLES_BRANCH_REENTRANCY") {
        match scenario.as_str() {
            "controls-memory" => branch_reentrancy_controls(true),
            "controls-persistent" => branch_reentrancy_controls(false),
            "cleanup-main" => branch_reentrancy_cleanup(true),
            "cleanup-branch" => branch_reentrancy_cleanup(false),
            _ => {
                let (operation, storage) = scenario.split_once('-').unwrap();
                branch_reentrancy_cross_thread(operation, storage == "memory");
            }
        }
        return;
    }
    for scenario in [
        "controls-memory",
        "controls-persistent",
        "note-memory",
        "note-persistent",
        "delete-memory",
        "delete-persistent",
        "cleanup-main",
        "cleanup-branch",
    ] {
        branch_reentrancy_subprocess(TEST, scenario);
    }
}

// Metadata that a rename or a refused rename must preserve. Head/size/divergence
// fields may change when the deliberately retained transaction commits.
fn rename_metadata(info: &crate::branch::BranchInfo) -> serde_json::Value {
    serde_json::json!({
        "id": info.id,
        "ordinal": info.ordinal,
        "from": info.from,
        "upstream": info.upstream,
        "mergeBase": info.merge_base,
        "protected": info.protected,
        "note": info.note,
        "createdMs": info.created_ms,
        "broken": info.broken,
        "scratch": info.scratch,
    })
}

fn branch_reentrancy_rename_case(owner: &str, memory: bool) {
    let root =
        std::path::PathBuf::from(std::env::var_os("SPARKLES_BRANCH_REENTRANCY_ROOT").unwrap());
    let path = root.join("ds");
    let s = if memory {
        Store::in_memory(Default::default())
    } else {
        Store::open(&path, Default::default()).unwrap()
    };
    apply(&s, "+<urn:base> <urn:p> <urn:o> .");
    let before = s
        .create_branch(
            "dev",
            &BranchOptions {
                note: Some("original".into()),
                ..Default::default()
            },
        )
        .unwrap();
    s.create_branch("taken", &BranchOptions::default()).unwrap();
    let before_metadata = rename_metadata(&before);
    let dev = s.branch("dev").unwrap();
    let holds = |store: &Store| {
        let set = store.branch_set().unwrap();
        (set.holds_on(store.dataset_id()), set.holds_on(before.id))
    };
    let before_holds = holds(&s);
    let table_path = path.join("branches.json");
    let identity_path = path
        .join("branches")
        .join(before.id.to_string())
        .join("branch.json");
    let disk_bytes = || {
        (!memory).then(|| {
            (
                std::fs::read(&table_path).unwrap(),
                std::fs::read(&identity_path).unwrap(),
            )
        })
    };
    let before_bytes = disk_bytes();
    let mut writer = if owner == "target" {
        dev.write()
    } else {
        s.write()
    };

    // Existing name/source validation retains precedence over ownership refusal.
    for (old, new, expected) in [
        ("main", "bad/name", "invalid-branch"),
        ("dev", "bad/name", "invalid-branch"),
        ("dev", "taken", "branch-exists"),
        ("missing", "taken", "branch-exists"),
        ("dev", "dev", "branch-exists"),
        ("missing", "renamed", "no-such-branch"),
    ] {
        assert_eq!(code(&s.rename_branch(old, new).unwrap_err()), expected);
    }
    let error = s.rename_branch("dev", "renamed").unwrap_err();
    assert!(matches!(error, Error::Conflict(_)), "{error:?}");
    assert_eq!(error.code(), "conflict");
    // Observe all commit-point side effects before release, but prove transaction
    // usability before asserting them so the red covers that property too.
    let observations = [
        ("old name/id", s.branch_id_of("dev").ok() == Some(before.id)),
        ("new name absent", s.branch_id_of("renamed").is_err()),
        ("resident name", dev.branch_name() == "dev"),
        ("holds", holds(&s) == before_holds),
        ("persistent metadata", disk_bytes() == before_bytes),
    ];
    let q = oxttl::NQuadsParser::new()
        .for_slice(b"<urn:retained> <urn:p> <urn:o> .")
        .next()
        .unwrap()
        .unwrap();
    let ids = writer.encode_quad(&q, &mut Default::default()).unwrap();
    writer.insert(ids).unwrap();
    writer.commit().unwrap();
    assert!(has(
        if owner == "target" { &dev } else { &s },
        "urn:retained"
    ));
    eprintln!(
        "{owner}/memory={memory}: transaction committed; refusal observations {observations:?}"
    );
    assert!(
        observations.iter().all(|(_, unchanged)| *unchanged),
        "rename returned Conflict after mutation: {observations:?}"
    );
    assert_eq!(
        rename_metadata(&s.branch_info("dev").unwrap()),
        before_metadata
    );
    drop(dev);
    // Reopening must independently see the refused old name before a successful retry.
    let s = if memory {
        s
    } else {
        drop(s);
        Store::open(&path, Default::default()).unwrap()
    };
    assert_eq!(s.branch_id_of("dev").unwrap(), before.id);
    assert_eq!(
        code(&s.branch_id_of("renamed").unwrap_err()),
        "no-such-branch"
    );
    assert_eq!(
        rename_metadata(&s.branch_info("dev").unwrap()),
        before_metadata
    );
    let renamed = s.rename_branch("dev", "renamed").unwrap();
    assert_eq!(rename_metadata(&renamed), before_metadata);
    assert_eq!(code(&s.branch_id_of("dev").unwrap_err()), "no-such-branch");
    let renamed_store = s.branch("renamed").unwrap();
    assert!(has(&renamed_store, "urn:base"));
    assert!(has(
        if owner == "target" {
            &renamed_store
        } else {
            &s
        },
        "urn:retained"
    ));
    drop(renamed_store);
    if !memory {
        drop(s);
        let s = Store::open(&path, Default::default()).unwrap();
        assert_eq!(s.branch_id_of("renamed").unwrap(), before.id);
        assert_eq!(code(&s.branch_id_of("dev").unwrap_err()), "no-such-branch");
        assert_eq!(
            rename_metadata(&s.branch_info("renamed").unwrap()),
            before_metadata
        );
        assert!(has(&s.branch("renamed").unwrap(), "urn:base"));
    }
}

#[test]
fn branch_reentrancy_rename() {
    const TEST: &str = "store::branch_tests::branch_reentrancy_rename";
    if let Ok(scenario) = std::env::var("SPARKLES_BRANCH_REENTRANCY") {
        let (owner, storage) = scenario.split_once('-').unwrap();
        branch_reentrancy_rename_case(owner, storage == "memory");
        return;
    }
    // Run every bounded control even when the unpatched implementation fails one.
    let mut failed = Vec::new();
    for scenario in [
        "target-memory",
        "target-persistent",
        "upstream-memory",
        "upstream-persistent",
    ] {
        if std::panic::catch_unwind(|| branch_reentrancy_subprocess(TEST, scenario)).is_err() {
            failed.push(scenario);
        }
    }
    assert!(failed.is_empty(), "failed rename scenarios: {failed:?}");
}

/// `branch_info(MAIN)` must not hold the branch table while it waits for the main
/// writer, since the history collector takes the writer and then the table. Every wait
/// is bounded, so a regression fails here instead of hanging the suite.
#[test]
fn main_branch_info_releases_the_table_before_it_waits_for_the_writer() {
    use std::sync::mpsc;
    use std::time::Duration;
    const WAIT: Duration = Duration::from_secs(10);
    let (_dir, s) = setup();
    s.create_branch("dev", &BranchOptions::default()).unwrap();
    let dev = s.branch("dev").unwrap();
    let dev_receipt = apply(&dev, "+<urn:dev> <urn:p> \"on-dev\" .");
    s.set_branch_protected(MAIN, true).unwrap();
    s.set_branch_note(MAIN, Some("primary".into())).unwrap();
    let (reached_tx, reached_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel::<()>();
    let reached_tx = Mutex::new(reached_tx);
    let release_rx = Mutex::new(release_rx);
    let hook: crate::store::backup::Failpoint = Arc::new(move |_| {
        reached_tx.lock().send(()).unwrap();
        // bounded, so a failed assertion still lets the paused reader finish
        let _ = release_rx.lock().recv_timeout(WAIT);
    });
    s.set_failpoint("branch-info-main-captured", Some(hook.clone()));
    let s = &s;
    std::thread::scope(|scope| {
        // Phase A: with the reader paused after its table read, the table is free and
        // a whole history tick (writer, history, then table) completes.
        let reader = scope.spawn(|| s.branch_info(MAIN).unwrap());
        reached_rx.recv_timeout(WAIT).unwrap();
        assert!(
            s.try_hold_branch_table_for_test(Duration::from_secs(5))
                .is_some(),
            "branch_info(MAIN) holds the branch table past its metadata read"
        );
        let (tick_tx, tick_rx) = mpsc::channel();
        scope.spawn(move || tick_tx.send(s.history_tick().map(|_| ())).unwrap());
        tick_rx
            .recv_timeout(WAIT)
            .expect("history_tick blocked behind branch_info(MAIN)")
            .unwrap();
        release_tx.send(()).unwrap();
        let info = reader.join().unwrap();
        assert_eq!(info.name, MAIN);
        assert!(info.protected);
        assert_eq!(info.note.as_deref(), Some("primary"));
        assert_eq!(info.head.unwrap().seq, s.head_commit().seq);
        // A protected main refuses the ordinary commit below. Unprotecting reads
        // branch_info(MAIN) itself, so it runs without the hook.
        s.set_failpoint("branch-info-main-captured", None);
        s.set_branch_protected(MAIN, false).unwrap();
        s.set_failpoint("branch-info-main-captured", Some(hook.clone()));

        // Phase B, the production interleaving: the reader waits for a writer that
        // another thread holds, and the collector's table step still proceeds.
        let reader = scope.spawn(|| s.branch_info(MAIN).unwrap());
        reached_rx.recv_timeout(WAIT).unwrap();
        let (held_tx, held_rx) = mpsc::channel();
        let (commit_tx, commit_rx) = mpsc::channel::<()>();
        let writer = scope.spawn(move || {
            let mut t = s.write();
            held_tx.send(()).unwrap();
            commit_rx.recv_timeout(WAIT).unwrap();
            let mut labels = std::collections::HashMap::new();
            let q = oxttl::NQuadsParser::new()
                .for_slice(b"<urn:during> <urn:p> \"writer\" .\n".as_slice())
                .next()
                .unwrap()
                .unwrap();
            let ids = t.encode_quad(&q, &mut labels).unwrap();
            t.insert(ids).unwrap();
            t.commit().unwrap()
        });
        held_rx.recv_timeout(WAIT).unwrap();
        release_tx.send(()).unwrap();
        assert!(
            s.try_hold_branch_table_for_test(Duration::from_secs(5))
                .is_some(),
            "branch_info(MAIN) holds the branch table while it waits for the writer"
        );
        let set = s.branching.set().unwrap();
        let _ = set.holds_on(s.branch_id());
        commit_tx.send(()).unwrap();
        let receipt = writer.join().unwrap();
        let info = reader.join().unwrap();
        assert_eq!(info.head.unwrap().seq, receipt.commit.seq);
        assert!(!info.protected);
        assert_eq!(info.note.as_deref(), Some("primary"));
    });
    s.set_failpoint("branch-info-main-captured", None);
    let names: Vec<_> = s.branches().unwrap().into_iter().map(|b| b.name).collect();
    assert_eq!(names, [MAIN, "dev"]);
    s.history_tick().unwrap();
    assert!(has(s, "writer"));
    assert!(has(&dev, "on-dev"));
    assert_eq!(dev.head_commit().seq, dev_receipt.commit.seq);
    let dev_info = s.branch_info("dev").unwrap();
    assert_eq!(dev_info.head.unwrap().seq, dev_receipt.commit.seq);
}

#[test]
fn a_state_belongs_to_its_own_branch_of_its_open_family_only() {
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(&dir.path().join("ds"), Default::default()).unwrap();
    s.create_branch("dev", &Default::default()).unwrap();
    let dev = s.branch("dev").unwrap();
    let mine = s.snapshot();
    assert!(s.holds_state(&mine));
    assert!(!dev.holds_state(&mine));
    assert!(dev.holds_state(&dev.snapshot()));
    assert!(!s.holds_state(&dev.snapshot()));
    // a separately opened copy has the same persisted ids and commit, not the same family
    super::compaction_tests::copy_dir(&dir.path().join("ds"), &dir.path().join("copy"));
    let copy = Store::open(&dir.path().join("copy"), Default::default()).unwrap();
    let theirs = copy.snapshot();
    assert_eq!(
        (theirs.dataset_id, theirs.branch_id, theirs.commit),
        (mine.dataset_id, mine.branch_id, mine.commit)
    );
    assert!(!s.holds_state(&theirs));
    assert!(!copy.holds_state(&mine));
    assert!(copy.holds_state(&theirs));
}

/// Astra r3 1, 2 and 7: a merge that requires an unchanged target runs over a target
/// whose head is a later commit with no net change, and refuses a target whose quads
/// changed by count or by stored identity, a relabelled blank node included.
#[test]
fn unchanged_target_merges_only_over_the_base_quads() {
    let (_dir, s) = setup();
    s.create_branch("dev", &BranchOptions::default()).unwrap();
    let dev = s.branch("dev").unwrap();
    apply(&dev, "+_:x <urn:p> <urn:o> .");
    assert!(merged(merge(&s, "dev", "main", &Default::default())).fast_forward);
    apply(&dev, "+<urn:c> <urn:p> <urn:x> .");
    let ff_only = MergeOptions {
        ff_only: true,
        ..Default::default()
    };
    assert_eq!(
        code(&s.merge("dev", "main", &ff_only).unwrap_err()),
        "not-fast-forward"
    );
    let unchanged = MergeOptions {
        require_unchanged_target: true,
        ..Default::default()
    };
    merged(merge(&s, "dev", "main", &unchanged));
    assert_eq!(dump(&s), dump(&dev));

    // main replaces the blank node with a fresh one, and dev deletes the quad
    let line = dump(&s)
        .into_iter()
        .find(|l| l.contains("<urn:p> <urn:o>"))
        .unwrap();
    let label = line.split_whitespace().next().unwrap().to_string();
    assert!(label.starts_with("_:"), "{line}");
    apply(
        &s,
        &format!("-{label} <urn:p> <urn:o> .\n+_:fresh <urn:p> <urn:o> ."),
    );
    let relabelled = dump(&s);
    assert_ne!(
        relabelled,
        dump(&dev),
        "the relabel is a change by identity"
    );
    assert_eq!(relabelled.len(), dump(&dev).len());
    apply(&dev, &format!("-{label} <urn:p> <urn:o> ."));
    // the target holds as many quads as the base, yet differs from it by identity
    let base = dump(&dev).len() + 1;
    assert_eq!(relabelled.len(), base);
    let e = s.merge("dev", "main", &unchanged).unwrap_err();
    assert_eq!(code(&e), "not-fast-forward", "{e}");
    assert!(e.to_string().contains("differ by identity"), "{e}");
    let bounded = MergeOptions {
        max_quads: 1,
        ..unchanged.clone()
    };
    let e = s.merge("dev", "main", &bounded).unwrap_err();
    assert!(matches!(e, Error::BudgetExceeded(_)), "{e}");
    assert_eq!(dump(&s), relabelled);

    // a target of another size is refused by the counts of the commit records
    apply(&s, "+<urn:extra> <urn:p> <urn:x> .");
    let e = s.preview_merge("dev", "main", &unchanged).unwrap_err();
    assert_eq!(code(&e), "not-fast-forward", "{e}");
    assert!(e.to_string().contains("quads and the merge base"), "{e}");
    for o in [
        MergeOptions {
            squash: true,
            ..unchanged.clone()
        },
        MergeOptions {
            replay: true,
            ..unchanged.clone()
        },
    ] {
        assert!(s.merge("dev", "main", &o).is_err());
    }
}

#[test]
fn delete_empty_branch_with_id_refuses_concurrent_commit_after_empty_check() {
    let dir = tempfile::tempdir().unwrap();
    let s = Arc::new(Store::open(&dir.path().join("ds"), Default::default()).unwrap());
    let info = s.create_branch("queue", &Default::default()).unwrap();
    let s_hook = s.clone();
    s.set_failpoint(
        "branch-delete-head-checked",
        Some(Arc::new(move |_| {
            let b = s_hook.branch("queue").unwrap();
            crate::sparql::update::update(
                &b,
                "INSERT DATA { <urn:s> <urn:p> \"concurrent-commit\" }",
                &Default::default(),
            )
            .unwrap();
        })),
    );
    let err = s
        .delete_empty_branch_with_id("queue", info.id)
        .expect_err("concurrent commit after empty check must prevent deletion");
    s.set_failpoint("branch-delete-head-checked", None);
    assert_eq!(code(&err), "unmerged", "{err}");
    let after = s.branch_info("queue").expect("queue branch must survive");
    assert_eq!(after.id, info.id);
    assert_eq!(after.ahead, 1);
    let b = s.branch("queue").unwrap();
    assert!(
        has(&b, "concurrent-commit"),
        "second submission's committed triple must remain intact"
    );
}

#[test]
fn diff_changes_and_branches_until_honor_cancel_while_writer_held() {
    let dir = tempfile::tempdir().unwrap();
    let s = Arc::new(Store::open(&dir.path().join("ds"), Default::default()).unwrap());
    crate::sparql::update::update(
        &s,
        "INSERT DATA { <urn:s> <urn:p> \"seed\" }",
        &Default::default(),
    )
    .unwrap();
    s.create_branch("dev", &Default::default()).unwrap();
    let _writer = s.write();

    let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let cancel_bg = cancel.clone();
    let s_bg = s.clone();
    let handle = std::thread::spawn(move || {
        let d = s_bg.diff(
            &crate::history::At::Commit(0),
            &crate::history::At::Commit(1),
            &crate::store::DiffOptions {
                cancel: Some(cancel_bg.clone()),
                ..Default::default()
            },
        );
        let c = s_bg.changes(
            0,
            &crate::store::ChangesOptions {
                cancel: Some(cancel_bg.clone()),
                ..Default::default()
            },
        );
        let b = s_bg.branches_until(&crate::guard::WriteOptions {
            cancel: Some(cancel_bg),
            ..Default::default()
        });
        (d.err(), c.err(), b.err())
    });
    std::thread::sleep(std::time::Duration::from_millis(40));
    cancel.store(true, std::sync::atomic::Ordering::Relaxed);
    let (d, c, b) = handle.join().unwrap();
    assert!(matches!(d, Some(Error::Cancelled)), "diff: {d:?}");
    assert!(matches!(c, Some(Error::Cancelled)), "changes: {c:?}");
    assert!(matches!(b, Some(Error::Cancelled)), "branches_until: {b:?}");
}

/// r3 P1.1: Branch deletion takes `holds.publishing.write()` and `holds.state` before
/// `metadata_publish_gate.write()`. Ordinary hold-taking publish hooks (jobs/evidence)
/// must not acquire `metadata_publish_gate`, and composed hooks must run ordinary
/// hold-taking hooks before taking `metadata_publish_gate.read()`, preventing deadlock.
#[test]
fn branch_delete_does_not_deadlock_with_hold_taking_and_composed_publish_hooks() {
    use std::sync::mpsc;
    use std::time::Duration;

    let dir = tempfile::tempdir().unwrap();
    let s = Arc::new(Store::open(&dir.path().join("ds"), Default::default()).unwrap());
    let r1 = apply(&s, "+<urn:seed> <urn:p> \"v1\" .");
    let main_ref = CommitRef {
        branch_id: s.dataset_id(),
        seq: r1.commit.seq,
    };

    for composed in [false, true] {
        let branch_name = if composed {
            "other-composed"
        } else {
            "other-hold"
        };
        s.create_branch(branch_name, &Default::default()).unwrap();
        let hold_id = uuid::Uuid::new_v4();
        s.acquire_hold(crate::managed::OwnerKind::Jobs, hold_id, &[main_ref])
            .unwrap();

        let (entered_tx, entered_rx) = mpsc::channel();
        let (resume_tx, resume_rx) = mpsc::channel::<()>();
        let entered_tx = Mutex::new(entered_tx);
        let resume_rx = Mutex::new(resume_rx);

        let s_hook = s.clone();
        let order = Arc::new(Mutex::new(Vec::<&'static str>::new()));
        let order_hold = order.clone();
        let hold_hook = crate::guard::PublishHook::new(move || {
            entered_tx.lock().send(()).unwrap();
            let _ = resume_rx.lock().recv_timeout(Duration::from_secs(5));
            order_hold.lock().push("hold");
            let _guard =
                s_hook.hold_publication(crate::managed::OwnerKind::Jobs, hold_id, &[main_ref])?;
            Ok(())
        });
        let hook = if composed {
            let order_meta = order.clone();
            // Deliberately compose branch_metadata FIRST and hold_hook SECOND to prove
            // `PublishHook::compose` preserves phase order (ordinary before gated).
            crate::guard::PublishHook::compose(
                crate::guard::PublishHook::branch_metadata(move || {
                    order_meta.lock().push("branch_metadata");
                    Ok(())
                }),
                hold_hook,
            )
        } else {
            hold_hook
        };

        let s_commit = s.clone();
        let commit_thread = std::thread::spawn(move || {
            let opts = crate::guard::WriteOptions {
                before_publish: Some(hook),
                ..Default::default()
            };
            let mut txn = s_commit
                .try_write_with(crate::commit::CommitKind::Transaction, opts)
                .unwrap();
            let q = oxttl::NQuadsParser::new()
                .for_slice(format!("<urn:after-{composed}> <urn:p> \"ok\" .").as_bytes())
                .next()
                .unwrap()
                .unwrap();
            let ids = txn.encode_quad(&q, &mut Default::default()).unwrap();
            txn.insert(ids).unwrap();
            txn.commit()
        });

        // Wait until the commit thread is paused right before `hold_publication`.
        entered_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("commit hook should start");

        // Concurrently delete an unrelated branch (takes holds.publishing.write(),
        // holds.state, and metadata_publish_gate.write()). Without scoped gating this
        // deadlocks against the paused commit thread.
        let s_del = s.clone();
        let del_name = branch_name.to_string();
        let del_thread = std::thread::spawn(move || s_del.delete_branch(&del_name, false));

        // Unblock the commit thread after giving deletion time to enter its lock sequence.
        std::thread::sleep(Duration::from_millis(40));
        let _ = resume_tx.send(());

        let (commit_tx, commit_rx) = mpsc::channel();
        let (del_tx, del_rx) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = commit_tx.send(commit_thread.join());
        });
        std::thread::spawn(move || {
            let _ = del_tx.send(del_thread.join());
        });

        let del_res = del_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("branch deletion must not deadlock with hold-taking publish hook")
            .expect("delete thread must not panic");
        del_res.expect("unrelated branch deletion should succeed");

        let commit_res = commit_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("commit must not deadlock with branch deletion")
            .expect("commit thread must not panic");
        commit_res.expect("commit with hold-taking hook should succeed");

        if composed {
            assert_eq!(
                *order.lock(),
                vec!["hold", "branch_metadata"],
                "composed hook must execute ordinary hold hook before branch-metadata hook"
            );
        }
        s.release_holds(crate::managed::OwnerKind::Jobs, &[hold_id])
            .unwrap();
    }
}

/// r3 P1.2: Empty-queue cleanup must recheck live child dependencies at deletion's commit
/// point, and concurrent fork registration must verify the captured source/segments are
/// still present in the branch table before inserting a child entry.
#[test]
fn delete_empty_branch_rechecks_concurrent_fork_and_fork_rechecks_deletion() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("ds");
    {
        let s = Arc::new(Store::open(&path, Default::default()).unwrap());
        apply(&s, "+<urn:seed> <urn:p> \"base\" .");

        // Side A: pause cleanup at `branch-delete-head-checked`, fork child from queue head.
        let q1 = s.create_branch("queue-a", &Default::default()).unwrap();
        let s_hook = s.clone();
        s.set_failpoint(
            "branch-delete-head-checked",
            Some(Arc::new(move |_| {
                s_hook
                    .create_branch(
                        "child-a",
                        &BranchOptions {
                            from: "queue-a".into(),
                            ..Default::default()
                        },
                    )
                    .unwrap();
            })),
        );
        let err = s
            .delete_empty_branch_with_id("queue-a", q1.id)
            .expect_err("cleanup must refuse after child was forked concurrently");
        s.set_failpoint("branch-delete-head-checked", None);
        assert_eq!(code(&err), "has-children", "{err}");
        assert_eq!(s.branch_info("queue-a").unwrap().id, q1.id);
        let child = s.branch("child-a").unwrap();
        assert!(has(&child, "urn:seed"));

        // Side B: pause `create_branch` after capturing start and before table insert,
        // delete the empty queue branch to completion, then resume fork -> must refuse.
        let q2 = s.create_branch("queue-b", &Default::default()).unwrap();
        let s_hook2 = s.clone();
        s.set_failpoint(
            "branch-create-before-table-insert",
            Some(Arc::new(move |_| {
                s_hook2
                    .delete_empty_branch_with_id("queue-b", q2.id)
                    .unwrap();
            })),
        );
        let fork_err = s
            .create_branch(
                "child-b",
                &BranchOptions {
                    from: "queue-b".into(),
                    ..Default::default()
                },
            )
            .expect_err("fork captured before queue deletion must fail cleanly");
        s.set_failpoint("branch-create-before-table-insert", None);
        assert!(
            matches!(code(&fork_err), "no-such-branch" | "branch-changed"),
            "unexpected fork error: {fork_err}"
        );
        assert!(s.branch_info("queue-b").is_err());
        assert!(s.branch_info("child-b").is_err());
    }

    // Reopen from disk to prove `child-a`'s persisted link still opens cleanly and no
    // dangling `child-b` entry was persisted.
    let reopened = Store::open(&path, Default::default()).unwrap();
    let child_reopened = reopened.branch("child-a").unwrap();
    assert!(has(&child_reopened, "urn:seed"));
    assert!(reopened.branch_info("queue-a").is_ok());
    assert!(reopened.branch_info("child-b").is_err());
}

/// r3 P2.3 (core): `branch_info_until` honors cancellation/deadline while `BranchSet::opening`
/// is held on a cold branch, and `diff_controlled` honors cancellation on state-dependent
/// triple masks.
#[test]
fn branch_info_until_and_diff_controlled_honor_cancellation() {
    use std::sync::mpsc;
    use std::time::Duration;

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("ds");
    {
        let s = Store::open(&path, Default::default()).unwrap();
        apply(&s, "+<urn:s> <urn:p> \"v1\" .");
        s.create_branch("cold", &Default::default()).unwrap();
    }
    // Reopen so `cold` is not cached in `BranchSet::stores`.
    let s = Arc::new(Store::open(&path, Default::default()).unwrap());
    let (hit_tx, hit_rx) = mpsc::channel();
    let (go_tx, go_rx) = mpsc::channel::<()>();
    let hit_tx = Mutex::new(hit_tx);
    let go_rx = Mutex::new(go_rx);
    s.set_failpoint(
        "branch-create-before-table-write",
        Some(Arc::new(move |_| {
            hit_tx.lock().send(()).unwrap();
            let _ = go_rx.lock().recv_timeout(Duration::from_secs(5));
        })),
    );
    let s_create = s.clone();
    let creator =
        std::thread::spawn(move || s_create.create_branch("slow-create", &Default::default()));
    hit_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("create_branch should hold BranchSet::opening");

    let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let cancel_bg = cancel.clone();
    let s_info = s.clone();
    let reader = std::thread::spawn(move || {
        s_info.branch_info_until(
            "cold",
            &crate::guard::WriteOptions {
                cancel: Some(cancel_bg),
                ..Default::default()
            },
        )
    });
    std::thread::sleep(Duration::from_millis(40));
    cancel.store(true, std::sync::atomic::Ordering::Relaxed);
    let info_err = reader
        .join()
        .unwrap()
        .expect_err("cold branch_info_until must cancel instead of blocking behind opening");
    assert!(matches!(info_err, Error::Cancelled), "{info_err:?}");

    s.set_failpoint("branch-create-before-table-write", None);
    let _ = go_tx.send(());
    creator.join().unwrap().unwrap();

    // Part 2: `diff_controlled` honors a cancelled `Preparation` on state-dependent triple rules.
    apply(&s, "+<urn:s2> <urn:p> \"v2\" .");
    let cancel_diff = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let prep = crate::access::Preparation::new(
        crate::task::Control::with_cancel(cancel_diff.clone()),
        1 << 20,
    )
    .unwrap();
    cancel_diff.store(true, std::sync::atomic::Ordering::Relaxed);
    let mut access = crate::access::GraphAccess::all();
    access.triples = Some(Arc::new(crate::access::triples::TripleRules {
        rules: vec![crate::access::triples::Rule {
            protection: Arc::new(crate::access::triples::Protection {
                name: "hide-class".into(),
                predicates: None,
                classes: Some(vec!["urn:Secret".into()]),
                subclasses: false,
                graphs: None,
                pattern: None,
                prefixes: Default::default(),
                hide_inferences: false,
            }),
            read: crate::access::Graphs::none(),
            write: crate::access::Graphs::All,
        }],
        caller: crate::access::triples::Caller::default(),
        limits: crate::access::triples::Limits::default(),
    }));
    let diff_res = s.diff_controlled(
        &crate::history::At::Commit(1),
        &crate::history::At::Commit(2),
        &crate::store::DiffOptions {
            graphs: Some(Arc::new(access)),
            ..Default::default()
        },
        &prep,
    );
    assert!(
        matches!(diff_res, Err(Error::Cancelled)),
        "diff_controlled must honor cancelled Preparation, got {:?}",
        diff_res.err()
    );
}

/// r3 P2.4: Historical reads (`snapshot_at(Head)`) settle pending grouped commits under
/// control instead of resolving against an unfenced `writer.head` and failing `HistoryGone`.
#[test]
fn snapshot_at_head_waits_for_grouped_commit_at_group_appended() {
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    let dir = tempfile::tempdir().unwrap();
    let s = Arc::new(
        Store::open(
            &dir.path().join("ds"),
            StoreOptions {
                group_commit: true,
                ..Default::default()
            },
        )
        .unwrap(),
    );
    let r1 = apply(&s, "+<urn:seed> <urn:p> \"v1\" .");
    assert_eq!(r1.commit.seq, 1);

    let (hit_tx, hit_rx) = mpsc::channel();
    let (go_tx, go_rx) = mpsc::channel::<()>();
    let hit_tx = Mutex::new(hit_tx);
    let go_rx = Mutex::new(go_rx);
    s.set_failpoint(
        "group-appended",
        Some(Arc::new(move |_| {
            hit_tx.lock().send(()).unwrap();
            let _ = go_rx.lock().recv_timeout(Duration::from_secs(5));
        })),
    );
    let s_w = s.clone();
    let writer = std::thread::spawn(move || apply(&s_w, "+<urn:s2> <urn:p> \"v2\" ."));
    hit_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("commit 2 should pause at group-appended");

    // Bounded read times out cleanly rather than returning `HistoryGone` for pending seq 2.
    let bounded = s.snapshot_at(
        &crate::history::At::Head,
        &crate::history::HistoryOptions {
            deadline: Some(Instant::now() + Duration::from_millis(120)),
            cancel: None,
        },
    );
    assert!(
        matches!(bounded, Err(Error::Timeout)),
        "expected Timeout while commit 2 is paused at group-appended, got {:?}",
        bounded.err()
    );

    // Default unbudgeted `snapshot_at(Head)` waits for commit 2 to publish and succeeds.
    let s_r = s.clone();
    let reader =
        std::thread::spawn(move || s_r.snapshot_at(&crate::history::At::Head, &Default::default()));
    std::thread::sleep(Duration::from_millis(40));
    s.set_failpoint("group-appended", None);
    let _ = go_tx.send(());

    let r2 = writer.join().unwrap();
    assert_eq!(r2.commit.seq, 2);
    let (snap, resolved) = reader
        .join()
        .unwrap()
        .expect("snapshot_at(Head) must succeed");
    assert_eq!(snap.commit, 2);
    assert_eq!(resolved.commit.seq, 2);
}

/// r3 P2.5: Unchanged bulk loads (both dry-run and real, including input-only prefixes)
/// and report-only replay (`preview_merge` with `replay: true`) must run `before_publish`.
#[test]
fn unchanged_bulk_load_and_report_only_replay_run_before_publish() {
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(&dir.path().join("ds"), Default::default()).unwrap();
    let ttl = "@prefix ex: <urn:ex:> .\nex:s ex:p \"same\" .\n";
    let base_src = crate::io::Source::from_bytes(
        b"<urn:ex:s> <urn:ex:p> \"same\" .\n".to_vec(),
        oxrdfio::RdfFormat::NTriples,
        None,
    );
    s.load(&[base_src]).unwrap();
    assert!(!s.prefixes().contains_key("ex"));

    // (1) Unchanged bulk load dry-run must run `before_publish` and refuse.
    let dry_src =
        crate::io::Source::from_bytes(ttl.as_bytes().to_vec(), oxrdfio::RdfFormat::Turtle, None);
    let dry_err = s
        .load_with(
            &[dry_src],
            crate::commit::CommitKind::Load,
            &crate::guard::WriteOptions {
                dry_run: Some(crate::preview::DryRun::default()),
                before_publish: Some(crate::guard::PublishHook::branch_metadata(|| {
                    Err(Error::PreconditionFailed("hook-refused-dry".into()))
                })),
                ..Default::default()
            },
        )
        .expect_err("unchanged bulk dry-run must invoke before_publish");
    assert!(
        matches!(dry_err, Error::PreconditionFailed(ref m) if m == "hook-refused-dry"),
        "expected hook refusal, got {dry_err:?}"
    );

    // (2) Real unchanged bulk load with input-only `@prefix` must refuse and add no prefix.
    let real_src =
        crate::io::Source::from_bytes(ttl.as_bytes().to_vec(), oxrdfio::RdfFormat::Turtle, None);
    let real_err = s
        .load_with(
            &[real_src],
            crate::commit::CommitKind::Load,
            &crate::guard::WriteOptions {
                before_publish: Some(crate::guard::PublishHook::branch_metadata(|| {
                    Err(Error::PreconditionFailed("hook-refused-real".into()))
                })),
                ..Default::default()
            },
        )
        .expect_err("unchanged bulk real load must invoke before_publish");
    assert!(
        matches!(real_err, Error::PreconditionFailed(ref m) if m == "hook-refused-real"),
        "expected hook refusal, got {real_err:?}"
    );
    assert!(
        !s.prefixes().contains_key("ex"),
        "refused unchanged bulk load must not publish input prefixes"
    );

    // (3) Report-only replay (`preview_merge` with `replay: true`) must invoke `before_publish`.
    s.create_branch("dev", &Default::default()).unwrap();
    let dev = s.branch("dev").unwrap();
    apply(&dev, "+<urn:dev> <urn:p> \"c1\" .");
    let replay_err = s
        .preview_merge(
            "dev",
            MAIN,
            &crate::branch::MergeOptions {
                replay: true,
                write: crate::guard::WriteOptions {
                    before_publish: Some(crate::guard::PublishHook::branch_metadata(|| {
                        Err(Error::PreconditionFailed("hook-refused-replay".into()))
                    })),
                    ..Default::default()
                },
                ..Default::default()
            },
        )
        .expect_err("report-only replay must invoke before_publish");
    assert!(
        matches!(replay_err, Error::PreconditionFailed(ref m) if m == "hook-refused-replay"),
        "expected hook refusal on report-only replay, got {replay_err:?}"
    );
}

/// r4 P2.1: `branch_info_until` and `branches_matching_until` must carry request controls
/// through ancestry traversal (`frontiers_until` / `merge_bases_until` -> `open_store_until`)
/// so a cold merge ancestor behind `BranchSet::opening` cannot block past the deadline, and
/// filtered listings skip non-matching cold branches without opening them.
#[test]
fn branch_info_until_bounds_cold_merge_ancestor_open() {
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("ds");
    {
        let s = Store::open(&root, Default::default()).unwrap();
        apply(&s, "+<urn:base> <urn:p> \"0\" .");
        s.create_branch("src", &Default::default()).unwrap();
        s.create_branch("target", &Default::default()).unwrap();
        let src = s.branch("src").unwrap();
        apply(&src, "+<urn:src> <urn:p> \"1\" .");
        let target = s.branch("target").unwrap();
        apply(&target, "+<urn:target> <urn:p> \"1\" .");
        s.merge("src", "target", &Default::default()).unwrap();
    }

    // Reopen so both branches are cold, then warm ONLY `target` (leaving merge ancestor `src` cold).
    let s = Arc::new(Store::open(&root, Default::default()).unwrap());
    let _warm_target = s.branch("target").unwrap();

    // Pause an unrelated `create_branch` while it holds `BranchSet::opening`.
    let (hit_tx, hit_rx) = mpsc::channel();
    let (go_tx, go_rx) = mpsc::channel::<()>();
    let hit_tx = Mutex::new(hit_tx);
    let go_rx = Mutex::new(go_rx);
    s.set_failpoint(
        "branch-create-before-table-write",
        Some(Arc::new(move |_| {
            hit_tx.lock().send(()).unwrap();
            let _ = go_rx.lock().recv_timeout(Duration::from_secs(5));
        })),
    );
    let s_c = s.clone();
    let creator = std::thread::spawn(move || s_c.create_branch("unrelated", &Default::default()));
    hit_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("unrelated create_branch should pause holding BranchSet::opening");

    // (1) Filtered listing that excludes `target`/`src` completes immediately without opening stores.
    let fast_start = Instant::now();
    let matched = s
        .branches_matching_until(
            &crate::guard::WriteOptions {
                deadline: Some(Instant::now() + Duration::from_millis(200)),
                ..Default::default()
            },
            |name, _| name == "does-not-exist",
        )
        .expect("filtered listing with no matches must not block on BranchSet::opening");
    assert!(matched.is_empty());
    assert!(
        fast_start.elapsed() < Duration::from_millis(150),
        "filtered listing took {:?}",
        fast_start.elapsed()
    );

    // (2) `branch_info_until("target")` needs cold merge ancestor `src`, so it must honor its
    // 75 ms deadline rather than blocking behind `BranchSet::opening`.
    let start = Instant::now();
    let err = s
        .branch_info_until(
            "target",
            &crate::guard::WriteOptions {
                deadline: Some(Instant::now() + Duration::from_millis(75)),
                ..Default::default()
            },
        )
        .expect_err("branch_info_until must time out while opening is held");
    let elapsed = start.elapsed();
    assert!(
        matches!(err, Error::Timeout),
        "expected Timeout on cold merge ancestor open, got {err:?}"
    );
    assert!(
        elapsed < Duration::from_millis(400),
        "branch_info_until blocked past its 75 ms deadline ({elapsed:?})"
    );

    // Release the creator and verify `branch_info_until("target")` succeeds afterward.
    s.set_failpoint("branch-create-before-table-write", None);
    let _ = go_tx.send(());
    creator.join().unwrap().unwrap();

    let info = s
        .branch_info_until(
            "target",
            &crate::guard::WriteOptions {
                deadline: Some(Instant::now() + Duration::from_secs(5)),
                ..Default::default()
            },
        )
        .expect("branch_info_until must succeed once opening is released");
    assert_eq!(info.name, "target");
    assert_eq!(info.ahead, 3);
}

/// r4 P2.2: `diff`, `diff_controlled` (two-mask path), and `changes` must honor request
/// controls and avoid reacquiring `writer` after their initial controlled head sample.
#[test]
fn diff_and_changes_honor_controls_under_post_head_contention() {
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    let dir = tempfile::tempdir().unwrap();
    let s = Arc::new(Store::open(&dir.path().join("ds"), Default::default()).unwrap());
    apply(&s, "+<urn:s1> <urn:p> \"v1\" .");
    apply(&s, "+<urn:s2> <urn:p> \"v2\" .");

    // Helper: install `fp` to hand off to a background thread that acquires a lock before
    // letting the reader proceed, returning the release sender and join handle.
    let hold_history_after = |store: &Arc<Store>, fp: &'static str| {
        let (locked_tx, locked_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let s_bg = store.clone();
        let locked_tx = Mutex::new(Some(locked_tx));
        let locked_rx = Mutex::new(locked_rx);
        let release_rx = Mutex::new(Some(release_rx));
        let bg_handle = Arc::new(Mutex::new(None::<std::thread::JoinHandle<()>>));
        let bg_slot = bg_handle.clone();
        store.set_failpoint(
            fp,
            Some(Arc::new(move |_| {
                let Some(ltx) = locked_tx.lock().take() else {
                    return;
                };
                let Some(rrx) = release_rx.lock().take() else {
                    return;
                };
                let s_lock = s_bg.clone();
                let h = std::thread::spawn(move || {
                    let _guard = s_lock.history.as_ref().unwrap().lock();
                    ltx.send(()).unwrap();
                    let _ = rrx.recv_timeout(Duration::from_secs(5));
                });
                *bg_slot.lock() = Some(h);
                locked_rx
                    .lock()
                    .recv_timeout(Duration::from_secs(5))
                    .expect("helper must acquire history lock");
            })),
        );
        (release_tx, bg_handle)
    };

    // (1) Ordinary persistent `diff` under post-head `history` lock contention must time out.
    {
        let (release_tx, bg) = hold_history_after(&s, "diff-after-head");
        let start = Instant::now();
        let err = match s.diff(
            &crate::history::At::Commit(1),
            &crate::history::At::Commit(2),
            &crate::store::DiffOptions {
                deadline: Some(Instant::now() + Duration::from_millis(80)),
                ..Default::default()
            },
        ) {
            Err(e) => e,
            Ok(_) => panic!("persistent diff must time out on post-head history lock contention"),
        };
        let elapsed = start.elapsed();
        assert!(
            matches!(err, Error::Timeout),
            "expected Timeout, got {err:?}"
        );
        assert!(
            elapsed < Duration::from_millis(400),
            "persistent diff blocked past deadline: {elapsed:?}"
        );
        s.set_failpoint("diff-after-head", None);
        let _ = release_tx.send(());
        if let Some(h) = bg.lock().take() {
            h.join().unwrap();
        }
    }

    // (2) Ordinary persistent `diff` under post-head `writer` lock contention must still
    // succeed without waiting on `writer` (`diff_plan_until` uses the sampled head cut).
    {
        let (locked_tx, locked_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let s_bg = s.clone();
        let locked_tx = Mutex::new(Some(locked_tx));
        let locked_rx = Mutex::new(locked_rx);
        let release_rx = Mutex::new(Some(release_rx));
        let bg = Arc::new(Mutex::new(None::<std::thread::JoinHandle<()>>));
        let bg_slot = bg.clone();
        s.set_failpoint(
            "diff-after-head",
            Some(Arc::new(move |_| {
                let Some(ltx) = locked_tx.lock().take() else {
                    return;
                };
                let Some(rrx) = release_rx.lock().take() else {
                    return;
                };
                let s_lock = s_bg.clone();
                let h = std::thread::spawn(move || {
                    let _guard = s_lock.writer.lock();
                    ltx.send(()).unwrap();
                    let _ = rrx.recv_timeout(Duration::from_secs(5));
                });
                *bg_slot.lock() = Some(h);
                locked_rx
                    .lock()
                    .recv_timeout(Duration::from_secs(5))
                    .expect("helper must acquire writer lock");
            })),
        );
        let d = s
            .diff(
                &crate::history::At::Commit(1),
                &crate::history::At::Commit(2),
                &crate::store::DiffOptions {
                    deadline: Some(Instant::now() + Duration::from_millis(500)),
                    ..Default::default()
                },
            )
            .expect("persistent diff must not reacquire writer after initial head sample");
        assert_eq!(d.added, 1);
        s.set_failpoint("diff-after-head", None);
        let _ = release_tx.send(());
        if let Some(h) = bg.lock().take() {
            h.join().unwrap();
        }
    }

    // (3) Two-mask `diff_controlled` under post-head `history` lock contention must time out.
    {
        let (release_tx, bg) = hold_history_after(&s, "diff-after-head");
        let prot = Arc::new(crate::access::triples::Protection {
            name: "secret-class".into(),
            predicates: None,
            classes: Some(vec!["urn:Secret".into()]),
            subclasses: false,
            graphs: None,
            pattern: None,
            prefixes: Default::default(),
            hide_inferences: false,
        });
        let mut access = crate::access::GraphAccess::all();
        access.triples = Some(Arc::new(crate::access::triples::TripleRules {
            rules: vec![crate::access::triples::Rule {
                protection: prot,
                read: crate::access::Graphs::none(),
                write: crate::access::Graphs::none(),
            }],
            caller: Default::default(),
            limits: Default::default(),
        }));
        let deadline = Instant::now() + Duration::from_millis(80);
        let prep = crate::access::Preparation::for_query_controls(
            &crate::sparql::QueryOptions::default(),
            Some(deadline),
            None,
            None,
        )
        .unwrap();
        let start = Instant::now();
        let err = match s.diff_controlled(
            &crate::history::At::Commit(1),
            &crate::history::At::Commit(2),
            &crate::store::DiffOptions {
                deadline: Some(deadline),
                graphs: Some(Arc::new(access)),
                ..Default::default()
            },
            &prep,
        ) {
            Err(e) => e,
            Ok(_) => {
                panic!("two-mask diff_controlled must time out on post-head history contention")
            }
        };
        let elapsed = start.elapsed();
        assert!(
            matches!(err, Error::Timeout),
            "expected Timeout, got {err:?}"
        );
        assert!(
            elapsed < Duration::from_millis(400),
            "two-mask diff_controlled blocked past deadline: {elapsed:?}"
        );
        s.set_failpoint("diff-after-head", None);
        let _ = release_tx.send(());
        if let Some(h) = bg.lock().take() {
            h.join().unwrap();
        }
    }

    // (4) Persistent `changes` under post-head `history` lock contention must time out.
    {
        let (release_tx, bg) = hold_history_after(&s, "changes-after-head");
        let start = Instant::now();
        let err = match s.changes(
            1,
            &crate::store::ChangesOptions {
                deadline: Some(Instant::now() + Duration::from_millis(80)),
                ..Default::default()
            },
        ) {
            Err(e) => e,
            Ok(_) => panic!("changes must time out on post-head history lock contention"),
        };
        let elapsed = start.elapsed();
        assert!(
            matches!(err, Error::Timeout),
            "expected Timeout, got {err:?}"
        );
        assert!(
            elapsed < Duration::from_millis(400),
            "changes blocked past deadline: {elapsed:?}"
        );
        s.set_failpoint("changes-after-head", None);
        let _ = release_tx.send(());
        if let Some(h) = bg.lock().take() {
            h.join().unwrap();
        }
    }
}

/// Regression test for r5 P2.2: persistent `changes` (both retained-WAL metadata lookup
/// and `HistoryGone` fallback) and change-log fallbacks in `changes` / `diff` must bound
/// catalog and change-log lock waits to the caller's deadline after the head sample.
#[test]
fn r5_p22_changes_and_diff_respect_controls_under_catalog_and_changelog_contention() {
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    let hold_catalog_after = |store: &Arc<Store>, fp: &'static str| {
        let (locked_tx, locked_rx) = mpsc::channel::<()>();
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let bg: Arc<parking_lot::Mutex<Option<std::thread::JoinHandle<()>>>> =
            Arc::new(parking_lot::Mutex::new(None));
        let locked_tx = Arc::new(parking_lot::Mutex::new(Some(locked_tx)));
        let locked_rx = Arc::new(parking_lot::Mutex::new(locked_rx));
        let release_rx = Arc::new(parking_lot::Mutex::new(Some(release_rx)));
        let s_bg = Arc::clone(store);
        let bg_slot = Arc::clone(&bg);
        store.set_failpoint(
            fp,
            Some(Arc::new(move |_| {
                let Some(ltx) = locked_tx.lock().take() else {
                    return;
                };
                let Some(rrx) = release_rx.lock().take() else {
                    return;
                };
                let s_thread = Arc::clone(&s_bg);
                let h = std::thread::spawn(move || {
                    let _g = s_thread.catalog.lock();
                    let _ = ltx.send(());
                    let _ = rrx.recv_timeout(Duration::from_secs(5));
                });
                *bg_slot.lock() = Some(h);
                locked_rx
                    .lock()
                    .recv_timeout(Duration::from_secs(5))
                    .expect("helper must acquire catalog lock");
            })),
        );
        (release_tx, bg)
    };

    let hold_changelog_after = |store: &Arc<Store>, fp: &'static str| {
        let (locked_tx, locked_rx) = mpsc::channel::<()>();
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let bg: Arc<parking_lot::Mutex<Option<std::thread::JoinHandle<()>>>> =
            Arc::new(parking_lot::Mutex::new(None));
        let locked_tx = Arc::new(parking_lot::Mutex::new(Some(locked_tx)));
        let locked_rx = Arc::new(parking_lot::Mutex::new(locked_rx));
        let release_rx = Arc::new(parking_lot::Mutex::new(Some(release_rx)));
        let s_bg = Arc::clone(store);
        let bg_slot = Arc::clone(&bg);
        store.set_failpoint(
            fp,
            Some(Arc::new(move |_| {
                let Some(ltx) = locked_tx.lock().take() else {
                    return;
                };
                let Some(rrx) = release_rx.lock().take() else {
                    return;
                };
                let s_thread = Arc::clone(&s_bg);
                let h = std::thread::spawn(move || {
                    let log = s_thread.change_log().expect("change log enabled");
                    let _g = log.hold_inner_for_test();
                    let _ = ltx.send(());
                    let _ = rrx.recv_timeout(Duration::from_secs(5));
                });
                *bg_slot.lock() = Some(h);
                locked_rx
                    .lock()
                    .recv_timeout(Duration::from_secs(5))
                    .expect("helper must acquire changelog inner lock");
            })),
        );
        (release_tx, bg)
    };

    // Part 1: Persistent store without change log -> retained-WAL metadata lookup AND
    // `HistoryGone` fallback must time out on post-head `catalog` lock contention.
    {
        let dir = tempfile::tempdir().unwrap();
        let s = Arc::new(
            Store::open(
                dir.path(),
                StoreOptions {
                    change_log: false,
                    ..StoreOptions::default()
                },
            )
            .unwrap(),
        );
        apply(&s, "+<urn:s1> <urn:p> <urn:o1> ."); // commit 1
        apply(&s, "+<urn:s2> <urn:p> <urn:o2> ."); // commit 2
        s.compact().unwrap(); // drops gen-1; gen-2 starts at 2
        apply(&s, "+<urn:s3> <urn:p> <urn:o3> ."); // commit 3 in retained WAL of gen-2

        // (1a) Normal retained-WAL `changes(2)` hits `meta(3)` -> `commit_until` on `catalog`.
        {
            let (release_tx, bg) = hold_catalog_after(&s, "changes-after-head");
            let start = Instant::now();
            let err = match s.changes(
                2,
                &crate::store::ChangesOptions {
                    deadline: Some(Instant::now() + Duration::from_millis(80)),
                    ..Default::default()
                },
            ) {
                Err(e) => e,
                Ok(_) => panic!("retained-WAL changes must time out under catalog contention"),
            };
            let elapsed = start.elapsed();
            assert!(
                matches!(err, Error::Timeout),
                "expected Timeout, got {err:?}"
            );
            assert!(
                elapsed < Duration::from_millis(400),
                "retained-WAL changes blocked past deadline: {elapsed:?}"
            );
            s.set_failpoint("changes-after-head", None);
            let _ = release_tx.send(());
            if let Some(h) = bg.lock().take() {
                h.join().unwrap();
            }
        }

        // (1b) `HistoryGone` fallback `changes(0)` hits `commit_until` before locking `hist`.
        {
            let (release_tx, bg) = hold_catalog_after(&s, "changes-after-head");
            let start = Instant::now();
            let err = match s.changes(
                0,
                &crate::store::ChangesOptions {
                    deadline: Some(Instant::now() + Duration::from_millis(80)),
                    ..Default::default()
                },
            ) {
                Err(e) => e,
                Ok(_) => panic!("HistoryGone fallback must time out under catalog contention"),
            };
            let elapsed = start.elapsed();
            assert!(
                matches!(err, Error::Timeout),
                "expected Timeout, got {err:?}"
            );
            assert!(
                elapsed < Duration::from_millis(400),
                "HistoryGone fallback blocked past deadline: {elapsed:?}"
            );
            s.set_failpoint("changes-after-head", None);
            let _ = release_tx.send(());
            if let Some(h) = bg.lock().take() {
                h.join().unwrap();
            }
        }
        // Without contention, `changes(0)` reports `HistoryGone` as expected.
        assert!(matches!(
            s.changes(0, &crate::store::ChangesOptions::default()),
            Err(Error::HistoryGone(_))
        ));
    }

    // Part 2: Persistent store WITH change log -> compacted commits fall back to the
    // change log in both `changes` and `diff`, and both must time out on post-head
    // `changelog.inner` lock contention.
    {
        let dir = tempfile::tempdir().unwrap();
        let s = Arc::new(
            Store::open(
                dir.path(),
                StoreOptions {
                    change_log: true,
                    ..StoreOptions::default()
                },
            )
            .unwrap(),
        );
        apply(&s, "+<urn:s1> <urn:p> <urn:o1> ."); // commit 1
        apply(&s, "+<urn:s2> <urn:p> <urn:o2> ."); // commit 2
        s.flush_change_log().unwrap();
        s.compact().unwrap(); // drops gen-1; commits 1..=2 now live only in change log
        apply(&s, "+<urn:s3> <urn:p> <urn:o3> ."); // commit 3
        s.flush_change_log().unwrap();

        // (2a) `changes(0)` change-log fallback under `changelog.inner` contention.
        {
            let (release_tx, bg) = hold_changelog_after(&s, "changes-after-head");
            let start = Instant::now();
            let err = match s.changes(
                0,
                &crate::store::ChangesOptions {
                    deadline: Some(Instant::now() + Duration::from_millis(80)),
                    ..Default::default()
                },
            ) {
                Err(e) => e,
                Ok(_) => panic!("changes change-log fallback must time out under log contention"),
            };
            let elapsed = start.elapsed();
            assert!(
                matches!(err, Error::Timeout),
                "expected Timeout, got {err:?}"
            );
            assert!(
                elapsed < Duration::from_millis(400),
                "changes change-log fallback blocked past deadline: {elapsed:?}"
            );
            s.set_failpoint("changes-after-head", None);
            let _ = release_tx.send(());
            if let Some(h) = bg.lock().take() {
                h.join().unwrap();
            }
        }
        // Without contention, `changes(0)` succeeds via the change log.
        let page = s
            .changes(0, &crate::store::ChangesOptions::default())
            .expect("changes from change log must succeed once lock is released");
        assert!(!page.commits.is_empty());

        // (2b) `diff(0 -> 3)` change-log fallback under `changelog.inner` contention.
        {
            let (release_tx, bg) = hold_changelog_after(&s, "diff-after-head");
            let start = Instant::now();
            let err = match s.diff(
                &crate::history::At::Commit(0),
                &crate::history::At::Commit(3),
                &crate::store::DiffOptions {
                    deadline: Some(Instant::now() + Duration::from_millis(80)),
                    ..Default::default()
                },
            ) {
                Err(e) => e,
                Ok(_) => panic!("diff change-log fallback must time out under log contention"),
            };
            let elapsed = start.elapsed();
            assert!(
                matches!(err, Error::Timeout),
                "expected Timeout, got {err:?}"
            );
            assert!(
                elapsed < Duration::from_millis(400),
                "diff change-log fallback blocked past deadline: {elapsed:?}"
            );
            s.set_failpoint("diff-after-head", None);
            let _ = release_tx.send(());
            if let Some(h) = bg.lock().take() {
                h.join().unwrap();
            }
        }
        // Without contention, `diff(0 -> 3)` succeeds via the change log.
        let diff = s
            .diff(
                &crate::history::At::Commit(0),
                &crate::history::At::Commit(3),
                &crate::store::DiffOptions::default(),
            )
            .expect("diff from change log must succeed once lock is released");
        assert_eq!(diff.added, 3);

        // (2c) Direct contention checks for `commits_until` and `scan_with_control`
        // (independent of `flush_until`) under `no_wait` and tight deadlines.
        {
            let log = s.change_log().expect("change log enabled").clone();
            let (locked_tx, locked_rx) = mpsc::channel::<()>();
            let (release_tx, release_rx) = mpsc::channel::<()>();
            let log_bg = Arc::clone(&log);
            let holder = std::thread::spawn(move || {
                let _g = log_bg.hold_inner_for_test();
                let _ = locked_tx.send(());
                let _ = release_rx.recv_timeout(Duration::from_secs(5));
            });
            locked_rx
                .recv_timeout(Duration::from_secs(5))
                .expect("helper must acquire changelog inner lock");

            let wo_timeout = crate::guard::WriteOptions {
                deadline: Some(Instant::now() + Duration::from_millis(80)),
                ..Default::default()
            };
            let start = Instant::now();
            let err = log
                .commits_until(1, 3, &wo_timeout, &mut || Ok(()), &mut |_| Ok(true))
                .unwrap_err();
            assert!(matches!(err, Error::Timeout), "commits_until: {err:?}");
            assert!(start.elapsed() < Duration::from_millis(400));

            let wo_timeout2 = crate::guard::WriteOptions {
                deadline: Some(Instant::now() + Duration::from_millis(80)),
                ..Default::default()
            };
            let start = Instant::now();
            let err = log
                .scan_with_control(
                    1,
                    3,
                    &super::changelog::LogFilter::default(),
                    false,
                    true,
                    false,
                    Some(&wo_timeout2),
                    None,
                    &mut || Ok(()),
                    None,
                    &mut |_, _, _| Ok(true),
                )
                .unwrap_err();
            assert!(matches!(err, Error::Timeout), "scan_with_control: {err:?}");
            assert!(start.elapsed() < Duration::from_millis(400));

            let _ = release_tx.send(());
            holder.join().unwrap();
        }
    }
}

/// Regression test for r5 P3.1: `BranchSet::merges_of_until` must use `Control::read_lock`
/// on `self.merges` so `no_wait` and tight deadlines never block behind a merge-record writer.
#[test]
fn r5_p31_merges_of_until_respects_no_wait_and_deadline_under_merges_lock() {
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    let dir = tempfile::tempdir().unwrap();
    let s = Arc::new(Store::open(dir.path(), StoreOptions::default()).unwrap());
    apply(&s, "+<urn:s0> <urn:p> <urn:o0> .");
    s.create_branch("work", &BranchOptions::default()).unwrap();
    let work = s.branch("work").unwrap();
    apply(&work, "+<urn:s1> <urn:p> <urn:o1> .");

    let set = s.branching.set().expect("branch set");
    let (locked_tx, locked_rx) = mpsc::channel::<()>();
    let (release_tx, release_rx) = mpsc::channel::<()>();
    let set_bg = Arc::clone(&set);
    let holder = std::thread::spawn(move || {
        let _g = set_bg.hold_merges_write_for_test();
        let _ = locked_tx.send(());
        let _ = release_rx.recv_timeout(Duration::from_secs(5));
    });
    locked_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("helper must acquire merges write lock");

    let start = Instant::now();
    let err = s
        .branch_info_until(
            "work",
            &crate::guard::WriteOptions {
                no_wait: true,
                ..Default::default()
            },
        )
        .unwrap_err();
    assert!(
        matches!(err, Error::WriterBusy),
        "expected WriterBusy under no_wait, got {err:?}"
    );
    assert!(
        start.elapsed() < Duration::from_millis(200),
        "no_wait branch_info_until blocked: {:?}",
        start.elapsed()
    );

    let start = Instant::now();
    let err = s
        .branch_info_until(
            "work",
            &crate::guard::WriteOptions {
                deadline: Some(Instant::now() + Duration::from_millis(80)),
                ..Default::default()
            },
        )
        .unwrap_err();
    assert!(
        matches!(err, Error::Timeout),
        "expected Timeout under deadline, got {err:?}"
    );
    assert!(
        start.elapsed() < Duration::from_millis(400),
        "deadline branch_info_until blocked past deadline: {:?}",
        start.elapsed()
    );

    let _ = release_tx.send(());
    holder.join().unwrap();

    let info = s
        .branch_info_until("work", &crate::guard::WriteOptions::default())
        .expect("branch_info_until must succeed after merges write lock is released");
    assert_eq!(info.ahead, 1);
}

#[test]
fn format6_relink_raises_the_existing_branch_reader_floor() {
    if !*crate::format6::WRITE_DEFAULT_GSPO {
        assert!(
            std::process::Command::new(std::env::current_exe().unwrap())
                .arg("format6_relink_raises_the_existing_branch_reader_floor")
                .env("SPARKLES_FORMAT6_DEFAULT_GSPO", "1")
                .status()
                .unwrap()
                .success()
        );
    }
    let (dir, main) = setup();
    // Link to the initial inline generation so the relink must raise the reader.
    main.create_branch("dev", &Default::default()).unwrap();
    let dev = main.branch("dev").unwrap();
    apply(&dev, "+<urn:dev> <urn:p> <urn:d> .");
    let expected = dump(&dev);
    assert!(
        commit::read_dataset_versions(dev.root().unwrap())
            .unwrap()
            .unwrap()
            .minimum_reader
            < 15
    );
    let o = CompactOptions {
        format6: true,
        partial: Some(PartialMode::Always),
        ..Default::default()
    };
    main.compact_with(&o).unwrap();
    apply(&main, "+<urn:extra> <urn:p> <urn:e> .");
    assert_eq!(main.compact_with(&o).unwrap().mode, "partial");
    main.relink_branch("dev", &Default::default()).unwrap();
    let reader = commit::read_dataset_versions(dev.root().unwrap())
        .unwrap()
        .unwrap()
        .minimum_reader;
    if *crate::format6::WRITE_DEFAULT_GSPO {
        assert!(dev.snapshot().generation.meta.virtual_gspo());
        assert_eq!(reader, 19);
    } else {
        assert!(reader >= crate::builder::binary::READER);
    }
    assert_eq!(dump(&dev), expected);
    assert_eq!(dev.compact_with(&o).unwrap().mode, "partial");
    drop(dev);
    let path = main.root().unwrap().to_path_buf();
    drop(main);
    let reopened = Store::open(&path, Default::default()).unwrap();
    assert_eq!(dump(&reopened.branch("dev").unwrap()), expected);
    drop(reopened);
    drop(dir);
}
