use super::*;

fn r(name: &str, shape: &str) -> QualityResult {
    QualityResult {
        key: result_key(&[Some(name), Some(shape)]),
        group: Group {
            shape: shape.into(),
            component: "c".into(),
            path: None,
        },
        root: shape.into(),
        severity: Severity::Violation,
        focus: format!("<{name}>"),
        json: format!("{{\"n\":\"{name}\"}}"),
    }
}

fn totals(n: u64) -> Totals {
    Totals {
        conforms: n == 0,
        violation: n,
        warning: 0,
        info: 0,
        incremental: true,
    }
}

fn full(rs: Vec<QualityResult>) -> Staged {
    let t = totals(rs.len() as u64);
    Staged::Delta(
        Box::new(QualityDelta {
            full: true,
            after: rs,
            ..Default::default()
        }),
        t,
    )
}

fn diff(before: Vec<QualityResult>, after: Vec<QualityResult>, total: u64) -> Staged {
    Staged::Delta(
        Box::new(QualityDelta {
            before,
            after,
            ..Default::default()
        }),
        totals(total),
    )
}

fn at(q: &QualityLog, commit: u64) -> Option<Vec<(String, Option<u64>)>> {
    let r = q
        .reader()
        .unwrap()
        .results_at(commit, &|| Ok(()))
        .unwrap()?;
    let mut v: Vec<_> = r
        .results?
        .into_iter()
        .map(|(_, t)| (t.focus.to_string(), t.since))
        .collect();
    v.sort();
    Some(v)
}

fn timeline(q: &QualityLog) -> Timeline {
    q.reader()
        .unwrap()
        .timeline(
            &TimelineRange {
                from: 0,
                to: u64::MAX,
                limit: 100_000,
                keys: true,
            },
            &|| Ok(()),
        )
        .unwrap()
}

fn open(dir: &Path, head: u64) -> QualityLog {
    QualityLog::open(GuardLanguage::Shacl, Some(dir), head, "cfg")
}

fn f(name: &str, since: Option<u64>) -> (String, Option<u64>) {
    (format!("<{name}>"), since)
}

#[test]
fn entries_replay_to_the_results_of_each_commit_across_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let q = open(dir.path(), 3);
    q.establish(3, "cfg", vec![r("a", "S")], totals(1));
    q.committed(4, diff(vec![], vec![r("b", "S")], 2));
    q.committed(5, Staged::Carry);
    q.committed(
        6,
        diff(vec![r("a", "S"), r("b", "S")], vec![r("b", "S")], 1),
    );
    let check = |q: &QualityLog| {
        assert_eq!(at(q, 2), None);
        assert_eq!(at(q, 3), Some(vec![f("a", None)]));
        assert_eq!(at(q, 4), Some(vec![f("a", None), f("b", Some(4))]));
        assert_eq!(at(q, 5), at(q, 4));
        assert_eq!(at(q, 6), Some(vec![f("b", Some(4))]));
        let t = timeline(q);
        assert_eq!(
            t.entries.iter().map(|e| e.commit).collect::<Vec<_>>(),
            [3, 4, 6]
        );
        assert!(t.entries[0].start);
        assert_eq!(t.entries[1].introduced_count, Some(1));
        assert_eq!(t.entries[2].resolved_count, Some(1));
        assert_eq!(t.entries[2].resolved[0].0, r("a", "S").key);
        assert_eq!(t.first, Some(3));
        assert!(q.knows(6) && !q.knows(5));
    };
    check(&q);
    drop(q);
    check(&open(dir.path(), 6));
}

#[test]
fn validated_roots_resolve_every_recorded_result_of_the_shape() {
    let q = QualityLog::open(GuardLanguage::Shacl, None, 0, "cfg");
    q.establish(1, "cfg", vec![r("a", "S"), r("b", "T")], totals(2));
    q.committed(
        2,
        Staged::Delta(
            Box::new(QualityDelta {
                roots: vec!["S".into()],
                after: vec![r("c", "S")],
                ..Default::default()
            }),
            totals(2),
        ),
    );
    assert_eq!(at(&q, 2), Some(vec![f("b", None), f("c", Some(2))]));
}

#[test]
fn equal_results_are_counted() {
    let q = QualityLog::open(GuardLanguage::Shacl, None, 0, "cfg");
    q.establish(1, "cfg", vec![r("a", "S")], totals(1));
    q.committed(
        2,
        diff(vec![r("a", "S")], vec![r("a", "S"), r("a", "S")], 2),
    );
    let t = timeline(&q);
    assert_eq!(t.entries[1].introduced_count, Some(1));
    assert_eq!(t.entries[1].by_group[0].1, 2);
    q.committed(3, diff(vec![r("a", "S"), r("a", "S")], vec![], 0));
    assert_eq!(at(&q, 3), Some(vec![]));
    assert_eq!(timeline(&q).entries[2].resolved_count, Some(2));
}

#[test]
fn a_gap_is_marked_and_the_next_full_validation_compares_across_it() {
    let q = QualityLog::open(GuardLanguage::Shacl, None, 0, "cfg");
    q.establish(1, "cfg", vec![r("a", "S")], totals(1));
    q.bypassing(2);
    q.unjudged(2);
    assert!(!q.knows(2));
    assert_eq!(at(&q, 2), None);
    q.committed(3, full(vec![r("a", "S"), r("b", "S")]));
    let t = timeline(&q);
    assert_eq!(t.entries[1].gap, Some(GapReason::Bypassed));
    assert_eq!(t.entries[2].base, Some(1));
    assert_eq!(t.entries[2].introduced_count, Some(1));
    assert_eq!(at(&q, 3), Some(vec![f("a", None), f("b", Some(3))]));
    // a bypass that was never published leaves no gap
    q.bypassing(4);
    q.committed(4, Staged::Carry);
    assert!(q.knows(4));
}

#[test]
fn a_commit_without_a_line_is_an_unrecorded_gap() {
    let dir = tempfile::tempdir().unwrap();
    let q = open(dir.path(), 1);
    q.establish(1, "cfg", vec![], totals(0));
    q.committed(2, diff(vec![], vec![r("a", "S")], 1));
    drop(q);
    let q = open(dir.path(), 4);
    assert!(!q.knows(4));
    // a difference to a state the record does not have is not written
    q.committed(5, diff(vec![], vec![r("b", "S")], 2));
    assert_eq!(timeline(&q).entries.len(), 2);
    q.committed(6, full(vec![r("b", "S")]));
    let t = timeline(&q);
    assert!(t.entries[2].missed_before);
    assert_eq!(at(&q, 6), Some(vec![f("b", Some(6))]));
}

#[test]
fn a_torn_line_and_lines_past_the_head_are_cut_off() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(SHACL_FILE);
    let q = open(dir.path(), 1);
    q.establish(1, "cfg", vec![], totals(0));
    q.committed(2, diff(vec![], vec![r("a", "S")], 1));
    q.committed(3, diff(vec![], vec![r("b", "S")], 2));
    drop(q);
    let mut bytes = std::fs::read(&path).unwrap();
    bytes.extend(b"{\"entry\":{\"commit\":4,");
    std::fs::write(&path, &bytes).unwrap();
    assert!(open(dir.path(), 9).inner.lock().state.covered == Some(3));
    let q = open(dir.path(), 2);
    assert!(q.knows(2));
    q.committed(3, diff(vec![], vec![r("c", "S")], 2));
    drop(q);
    let q = open(dir.path(), 3);
    assert_eq!(at(&q, 3), Some(vec![f("a", Some(2)), f("c", Some(3))]));
}

#[test]
fn a_newer_format_is_refused_and_left_alone() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(SHACL_FILE);
    let text = "{\"header\":{\"format\":2,\"language\":\"shacl\",\"x\":1}}\n{\"new\":1}\n";
    std::fs::write(&path, text).unwrap();
    let q = open(dir.path(), 3);
    assert!(q.broken().unwrap().contains("format 2"), "{:?}", q.broken());
    assert!(q.reader().is_err());
    assert!(q.knows(3), "the guard is not asked for full validations");
    q.establish(3, "cfg", vec![], totals(0));
    q.committed(4, full(vec![]));
    q.unjudged(5);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
}

#[test]
fn another_configuration_starts_a_new_state() {
    let dir = tempfile::tempdir().unwrap();
    let q = open(dir.path(), 1);
    q.establish(1, "cfg", vec![], totals(0));
    q.committed(2, diff(vec![], vec![r("a", "S")], 1));
    drop(q);
    let q = QualityLog::open(GuardLanguage::Shacl, Some(dir.path()), 2, "other");
    assert!(!q.knows(2));
    q.establish(2, "other", vec![r("a", "S"), r("b", "T")], totals(2));
    let t = timeline(&q);
    assert!(t.entries[2].reconfigured);
    // the old result keeps its commit, and the new shape's result has none
    assert_eq!(at(&q, 2), Some(vec![f("a", Some(2)), f("b", None)]));
}

#[test]
fn compaction_keeps_the_results_of_the_commits_it_keeps() {
    let q = QualityLog::open(GuardLanguage::Shacl, None, 0, "cfg");
    q.establish(1, "cfg", vec![r("a", "S")], totals(1));
    let mut c = 1;
    while c < COMPACT_LINES as u64 + 10 {
        c += 1;
        q.committed(c, diff(vec![], vec![r("b", "S")], 2));
        c += 1;
        q.committed(c, diff(vec![r("b", "S")], vec![], 1));
    }
    let lines = q.inner.lock().sink.lines;
    assert!(lines < COMPACT_LINES, "{lines}");
    assert_eq!(at(&q, 5), None);
    assert_eq!(at(&q, c), Some(vec![f("a", None)]));
    let b = c - KEEP_COMMITS / 2;
    let b = b - b % 2;
    assert_eq!(at(&q, b), Some(vec![f("a", None), f("b", Some(b))]));
    assert!(q.knows(c));
}

#[test]
fn compaction_keeps_the_last_commit_of_a_run_without_changes() {
    let dir = tempfile::tempdir().unwrap();
    let q = open(dir.path(), 1);
    q.establish(1, "cfg", vec![r("a", "S")], totals(1));
    let head = COMPACT_LINES as u64 + 50;
    for c in 2..=head {
        q.committed(c, Staged::Carry);
    }
    assert!(q.inner.lock().sink.lines < 100);
    assert_eq!(at(&q, head), Some(vec![f("a", None)]));
    drop(q);
    assert!(open(dir.path(), head).knows(head));
}

#[test]
fn too_many_results_are_only_counted() {
    let q = QualityLog::open(GuardLanguage::Shacl, None, 0, "cfg");
    let many: Vec<_> = (0..=MAX_RESULTS).map(|i| r(&i.to_string(), "S")).collect();
    q.establish(1, "cfg", many, totals(MAX_RESULTS as u64 + 1));
    let t = timeline(&q);
    assert!(t.entries[0].truncated);
    assert_eq!(t.entries[0].by_group[0].1, MAX_RESULTS as u64 + 1);
    q.committed(2, diff(vec![], vec![r("x", "S")], 7));
    let t = timeline(&q);
    assert_eq!(t.entries[1].totals.unwrap().violation, 7);
    assert_eq!(t.entries[1].introduced_count, None);
    let head = q.head(2, |_| true).unwrap().unwrap();
    assert!(head.results.is_none());
    // a full validation that finds few enough follows them again
    q.committed(3, full(vec![r("x", "S")]));
    assert_eq!(at(&q, 3), Some(vec![f("x", None)]));
}

#[test]
fn a_backfill_names_the_commits_of_older_results() {
    let dir = tempfile::tempdir().unwrap();
    let q = open(dir.path(), 5);
    q.establish(
        5,
        "cfg",
        vec![r("a", "S"), r("b", "S"), r("c", "S")],
        totals(3),
    );
    let old = QualityLog::open(GuardLanguage::Shacl, None, 0, "cfg");
    old.committed(2, full(vec![r("a", "S")]));
    old.committed(4, full(vec![r("a", "S"), r("b", "S")]));
    q.set_backfill(&old, 4).unwrap();
    let check = |q: &QualityLog| {
        let want = vec![f("a", None), f("b", Some(4)), f("c", Some(5))];
        assert_eq!(at(q, 5), Some(want));
        assert_eq!(at(q, 4), Some(vec![f("a", None), f("b", Some(4))]));
        let t = timeline(q);
        assert_eq!(
            t.entries
                .iter()
                .map(|e| (e.commit, e.backfilled))
                .collect::<Vec<_>>(),
            [(2, true), (4, true), (5, false)]
        );
        assert_eq!((t.first, t.recorded_from), (Some(2), Some(5)));
    };
    check(&q);
    drop(q);
    let q = open(dir.path(), 5);
    check(&q);
    let other = QualityLog::open(GuardLanguage::Shacl, None, 0, "other");
    other.committed(2, full(vec![]));
    assert!(q.set_backfill(&other, 4).is_err());
}

#[test]
fn a_fork_has_the_record_up_to_its_commit() {
    let q = QualityLog::open(GuardLanguage::Shacl, None, 0, "cfg");
    q.establish(1, "cfg", vec![r("a", "S")], totals(1));
    q.committed(2, diff(vec![], vec![r("b", "S")], 2));
    q.committed(3, diff(vec![], vec![r("c", "S")], 3));
    let b = q.fork(2);
    assert!(b.knows(2));
    b.committed(3, diff(vec![r("a", "S")], vec![], 1));
    assert_eq!(at(&b, 3), Some(vec![f("b", Some(2))]));
    assert_eq!(at(&q, 3).unwrap().len(), 3);
}

#[test]
fn removing_files_keeps_those_of_one_language() {
    let dir = tempfile::tempdir().unwrap();
    for f in FILES {
        std::fs::write(dir.path().join(f), "x").unwrap();
    }
    remove_files(dir.path(), Some(GuardLanguage::Shex)).unwrap();
    let left = |f: &str| dir.path().join(f).exists();
    assert!(!left(SHACL_FILE) && !left(SHACL_BACKFILL_FILE));
    assert!(left(SHEX_FILE) && left(SHEX_BACKFILL_FILE));
    remove_files(dir.path(), None).unwrap();
    assert!(!left(SHEX_FILE));
}

#[test]
fn a_result_with_other_details_keeps_its_commit() {
    let q = QualityLog::open(GuardLanguage::Shex, None, 0, "cfg");
    q.establish(1, "cfg", vec![], totals(0));
    q.committed(2, diff(vec![], vec![r("a", "S")], 1));
    let mut other = r("a", "S");
    other.json = "{\"n\":2}".into();
    other.group.component = "d".into();
    q.committed(3, diff(vec![r("a", "S")], vec![other], 1));
    let head = q.head(3, |_| true).unwrap().unwrap();
    let (_, t) = &head.results.unwrap()[0];
    assert_eq!((t.since, t.json()), (Some(2), "{\"n\":2}"));
    assert_eq!(head.groups.len(), 1);
    assert_eq!(head.groups[0].0.component, "d");
    assert_eq!(timeline(&q).entries[2].introduced_count, Some(0));
}
