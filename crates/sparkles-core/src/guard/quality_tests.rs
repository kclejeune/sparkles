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
            after: rs.into(),
            ..Default::default()
        }),
        t,
    )
}

fn diff(before: Vec<QualityResult>, after: Vec<QualityResult>, total: u64) -> Staged {
    Staged::Delta(
        Box::new(QualityDelta {
            before: before.into(),
            after: after.into(),
            ..Default::default()
        }),
        totals(total),
    )
}

fn at(q: &QualityLog, commit: u64) -> Option<Vec<(String, Option<u64>)>> {
    let r = q
        .reader()
        .unwrap()
        .results_at(commit, &|_| Ok(()))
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
            &|_| Ok(()),
        )
        .unwrap()
}

fn open(dir: &Path, head: u64) -> QualityLog {
    QualityLog::open(GuardLanguage::Shacl, Some(dir), head, "cfg")
}

fn establish(q: &QualityLog, commit: u64, config: &str, rs: Vec<QualityResult>, t: Totals) {
    q.establish(commit, config, rs.into(), t);
}

/// The focus nodes at a commit with the last commit observed without each.
fn after(q: &QualityLog, commit: u64) -> Vec<(String, Option<u64>)> {
    let results = q
        .reader()
        .unwrap()
        .results_at(commit, &|_| Ok(()))
        .unwrap()
        .unwrap()
        .results
        .unwrap();
    let mut v: Vec<_> = results
        .into_iter()
        .map(|(_, t)| (t.focus.to_string(), t.after))
        .collect();
    v.sort();
    v
}

fn f(name: &str, since: Option<u64>) -> (String, Option<u64>) {
    (format!("<{name}>"), since)
}

#[test]
fn entries_replay_to_the_results_of_each_commit_across_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let q = open(dir.path(), 3);
    establish(&q, 3, "cfg", vec![r("a", "S")], totals(1));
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
    establish(&q, 1, "cfg", vec![r("a", "S"), r("b", "T")], totals(2));
    q.committed(
        2,
        Staged::Delta(
            Box::new(QualityDelta {
                roots: vec!["S".into()],
                after: vec![r("c", "S")].into(),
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
    establish(&q, 1, "cfg", vec![r("a", "S")], totals(1));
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
    establish(&q, 1, "cfg", vec![r("a", "S")], totals(1));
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
    // commit 2 can have introduced it too
    assert_eq!(after(&q, 3), [f("a", None), f("b", Some(1))]);
    assert_eq!(t.entries[2].after, Some(1));
    // a bypass that was never published leaves no gap
    q.bypassing(4);
    q.committed(4, Staged::Carry);
    assert!(q.knows(4));
}

#[test]
fn a_commit_without_a_line_is_an_unrecorded_gap() {
    let dir = tempfile::tempdir().unwrap();
    let q = open(dir.path(), 1);
    establish(&q, 1, "cfg", vec![], totals(0));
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
    establish(&q, 1, "cfg", vec![], totals(0));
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
    establish(&q, 3, "cfg", vec![], totals(0));
    q.committed(4, full(vec![]));
    q.unjudged(5);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
}

#[test]
fn another_configuration_starts_a_new_state() {
    let dir = tempfile::tempdir().unwrap();
    let q = open(dir.path(), 1);
    establish(&q, 1, "cfg", vec![], totals(0));
    q.committed(2, diff(vec![], vec![r("a", "S")], 1));
    drop(q);
    let q = QualityLog::open(GuardLanguage::Shacl, Some(dir.path()), 2, "other");
    assert!(!q.knows(2));
    establish(&q, 2, "other", vec![r("a", "S"), r("b", "T")], totals(2));
    let t = timeline(&q);
    assert!(t.entries[2].reconfigured && !t.entries[2].start);
    // the difference to the results of the configuration before it, at the same commit
    let e = &t.entries[2];
    assert_eq!((e.commit, e.base), (2, Some(2)));
    assert_eq!((e.introduced_count, e.resolved_count), (Some(1), Some(0)));
    assert_eq!(e.introduced[0].0, r("b", "T").key);
    // the old result keeps its commit, and the new shape's result has none
    assert_eq!(at(&q, 2), Some(vec![f("a", Some(2)), f("b", None)]));
}

#[test]
fn compaction_keeps_the_results_of_the_commits_it_keeps() {
    let q = QualityLog::open(GuardLanguage::Shacl, None, 0, "cfg");
    establish(&q, 1, "cfg", vec![r("a", "S")], totals(1));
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
    establish(&q, 1, "cfg", vec![r("a", "S")], totals(1));
    let head = COMPACT_LINES as u64 + 50;
    for c in 2..=head {
        q.committed(c, Staged::Carry);
    }
    assert!(q.inner.lock().sink.lines < 100);
    assert_eq!(at(&q, head), Some(vec![f("a", None)]));
    // the commits of the run have the same results
    assert_eq!(at(&q, head - 1000), at(&q, head));
    drop(q);
    assert!(open(dir.path(), head).knows(head));
}

#[test]
fn too_many_results_are_only_counted() {
    let q = QualityLog::open(GuardLanguage::Shacl, None, 0, "cfg");
    let many: Vec<_> = (0..=MAX_RESULTS).map(|i| r(&i.to_string(), "S")).collect();
    establish(&q, 1, "cfg", many, totals(MAX_RESULTS as u64 + 1));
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
    establish(
        &q,
        5,
        "cfg",
        vec![r("a", "S"), r("b", "S"), r("c", "S")],
        totals(3),
    );
    let old = QualityLog::open(GuardLanguage::Shacl, None, 0, "cfg");
    old.committed(2, full(vec![r("a", "S")]));
    old.committed(4, full(vec![r("a", "S"), r("b", "S")]));
    q.set_backfill(&old, 4, || true).unwrap();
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
    assert!(q.set_backfill(&other, 4, || true).is_err());
}

#[test]
fn a_fork_has_the_record_up_to_its_commit() {
    let q = QualityLog::open(GuardLanguage::Shacl, None, 0, "cfg");
    establish(&q, 1, "cfg", vec![r("a", "S")], totals(1));
    q.committed(2, diff(vec![], vec![r("b", "S")], 2));
    q.committed(3, diff(vec![], vec![r("c", "S")], 3));
    let b = q.fork(2);
    assert!(b.knows(2));
    b.committed(3, diff(vec![r("a", "S")], vec![], 1));
    assert_eq!(at(&b, 3), Some(vec![f("b", Some(2))]));
    assert_eq!(at(&q, 3).unwrap().len(), 3);
}

#[test]
fn a_fork_has_no_backfilled_commit_after_its_own() {
    let dir = tempfile::tempdir().unwrap();
    let q = open(dir.path(), 5);
    establish(&q, 5, "cfg", vec![r("a", "S"), r("b", "S")], totals(2));
    let old = QualityLog::open(GuardLanguage::Shacl, None, 0, "cfg");
    old.committed(2, full(vec![r("a", "S")]));
    old.committed(3, full(vec![r("a", "S")]));
    old.committed(4, full(vec![r("a", "S"), r("b", "S")]));
    q.set_backfill(&old, 4, || true).unwrap();
    let commits = |q: &QualityLog| {
        let t = timeline(q);
        t.entries.iter().map(|e| e.commit).collect::<Vec<_>>()
    };
    let fork = q.fork(3);
    assert_eq!(commits(&fork), [2, 3]);
    assert_eq!(at(&fork, 4), None);
    // the files a branch copies
    let branch = tempfile::tempdir().unwrap();
    for name in [SHACL_FILE, SHACL_BACKFILL_FILE] {
        let bytes = std::fs::read(dir.path().join(name)).unwrap();
        let bytes = forked(name, bytes, 3).unwrap();
        std::fs::write(branch.path().join(name), bytes).unwrap();
    }
    // the store of the branch moves on: the commits of its upstream stay out
    let b = open(branch.path(), 9);
    assert_eq!(commits(&b), [2, 3]);
    assert_eq!(at(&b, 4), None);
}

#[test]
fn a_backfill_past_the_head_is_cut_off_before_the_next_commit() {
    let dir = tempfile::tempdir().unwrap();
    let q = open(dir.path(), 5);
    establish(&q, 5, "cfg", vec![], totals(0));
    let old = QualityLog::open(GuardLanguage::Shacl, None, 0, "cfg");
    old.committed(2, full(vec![]));
    old.committed(4, full(vec![r("a", "S")]));
    q.set_backfill(&old, 4, || true).unwrap();
    drop(q);
    let q = open(dir.path(), 3);
    assert_eq!(timeline(&q).entries.len(), 1);
    q.committed(4, full(vec![r("b", "S")]));
    drop(q);
    let q = open(dir.path(), 4);
    assert_eq!(at(&q, 4), Some(vec![f("b", None)]));
    assert_eq!(timeline(&q).recorded_from, Some(4));
}

/// A record with enough lines that compaction can drop some.
fn long(dir: &Path) -> (QualityLog, u64) {
    let q = open(dir, 1);
    establish(&q, 1, "cfg", vec![r("a", "S")], totals(1));
    let head = KEEP_COMMITS + 10;
    for c in (2..=head).step_by(2) {
        q.committed(c, diff(vec![], vec![r("b", "S")], 2));
        q.committed(c + 1, diff(vec![r("b", "S")], vec![], 1));
    }
    (q, head + 1)
}

#[test]
fn a_failed_compaction_leaves_the_record_as_it_was() {
    let dir = tempfile::tempdir().unwrap();
    let (q, head) = long(dir.path());
    let file = dir.path().join(SHACL_FILE);
    let before = std::fs::read(&file).unwrap();
    // the temporary file cannot be written
    let tmp = file.with_extension("tmp");
    std::fs::create_dir(&tmp).unwrap();
    {
        let mut i = q.inner.lock();
        let known = (i.sink.len, i.sink.lines);
        assert!(i.compact().is_err());
        assert_eq!((i.sink.len, i.sink.lines), known);
    }
    assert_eq!(std::fs::read(&file).unwrap(), before);
    // a write that starts a compaction is recorded although the compaction fails
    q.inner.lock().sink.compact_lines = 1;
    q.committed(head + 1, diff(vec![], vec![r("c", "S")], 2));
    assert!(q.knows(head + 1));
    let want = Some(vec![f("a", None), f("c", Some(head + 1))]);
    assert_eq!(at(&q, head + 1), want);
    std::fs::remove_dir(&tmp).unwrap();
    drop(q);
    let q = open(dir.path(), head + 1);
    assert_eq!(at(&q, head + 1), want);
    assert_eq!(at(&q, 2), Some(vec![f("a", None), f("b", Some(2))]));
}

#[cfg(unix)]
#[test]
fn a_compaction_whose_directory_cannot_be_synced_is_in_place() {
    let dir = tempfile::tempdir().unwrap();
    let (q, head) = long(dir.path());
    let fail = |p: Option<PathBuf>| crate::fsutil::FAIL_DIR_SYNC.with(|f| *f.borrow_mut() = p);
    fail(Some(dir.path().to_path_buf()));
    let compacted = q.inner.lock().compact();
    fail(None);
    compacted.unwrap();
    let len = std::fs::metadata(dir.path().join(SHACL_FILE))
        .unwrap()
        .len();
    assert_eq!(q.inner.lock().sink.len, len);
    q.committed(head + 1, diff(vec![], vec![r("c", "S")], 2));
    drop(q);
    let q = open(dir.path(), head + 1);
    assert_eq!(
        at(&q, head + 1),
        Some(vec![f("a", None), f("c", Some(head + 1))])
    );
    assert_eq!(at(&q, 2), None);
}

#[test]
fn a_backfill_in_a_newer_format_is_neither_hidden_nor_replaced() {
    let dir = tempfile::tempdir().unwrap();
    let q = open(dir.path(), 5);
    establish(&q, 5, "cfg", vec![], totals(0));
    drop(q);
    let live = std::fs::read(dir.path().join(SHACL_FILE)).unwrap();
    let path = dir.path().join(SHACL_BACKFILL_FILE);
    let text = "{\"header\":{\"format\":2,\"language\":\"shacl\",\"x\":1}}\n{\"new\":1}\n";
    std::fs::write(&path, text).unwrap();
    let q = open(dir.path(), 5);
    assert!(q.broken().unwrap().contains("format 2"), "{:?}", q.broken());
    q.committed(6, full(vec![]));
    let old = QualityLog::open(GuardLanguage::Shacl, None, 0, "cfg");
    old.committed(2, full(vec![]));
    assert!(q.set_backfill(&old, 4, || true).is_err());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
    assert_eq!(std::fs::read(dir.path().join(SHACL_FILE)).unwrap(), live);
}

#[test]
fn the_headers_of_all_four_files_are_checked() {
    for name in FILES {
        let dir = tempfile::tempdir().unwrap();
        check_files(dir.path()).unwrap();
        let path = dir.path().join(name);
        std::fs::write(
            &path,
            "{\"header\":{\"format\":1,\"language\":\"shacl\"}}\n",
        )
        .unwrap();
        check_files(dir.path()).unwrap();
        std::fs::write(&path, "{\"header\":{\"format\":7,\"new\":true}}\n").unwrap();
        let e = check_files(dir.path()).unwrap_err();
        assert!(
            matches!(&e, Error::Unsupported(why) if why.contains(name)),
            "{e}"
        );
        assert!(forked(name, std::fs::read(&path).unwrap(), 9).is_err());
        std::fs::write(&path, "no record\n").unwrap();
        assert!(matches!(
            check_files(dir.path()),
            Err(Error::Corrupt(why)) if why.contains(name)
        ));
    }
}

/// `r` with JSON of about `n` bytes.
fn sized(name: &str, n: usize) -> QualityResult {
    QualityResult {
        json: format!("\"{}\"", "x".repeat(n)),
        ..r(name, "S")
    }
}

#[test]
fn a_result_that_does_not_fit_leaves_only_the_counts() {
    let half = MAX_RESULT_BYTES / 2 + 10;
    let followed = |q: &QualityLog, c: u64| {
        let r = q.head(c, |_| true).unwrap().unwrap();
        (
            r.results.is_some(),
            r.groups.iter().map(|g| g.1).sum::<u64>(),
        )
    };
    // one more result
    let q = QualityLog::open(GuardLanguage::Shacl, None, 0, "cfg");
    establish(&q, 1, "cfg", vec![sized("a", half)], totals(1));
    q.committed(2, diff(vec![], vec![sized("b", half)], 2));
    assert_eq!(followed(&q, 2), (false, 2));
    // longer details of a result that stays
    let q = QualityLog::open(GuardLanguage::Shacl, None, 0, "cfg");
    establish(&q, 1, "cfg", vec![sized("a", half), r("b", "S")], totals(2));
    q.committed(2, diff(vec![r("b", "S")], vec![sized("b", half)], 2));
    assert_eq!(followed(&q, 2), (false, 2));
    // a long focus node
    let q = QualityLog::open(GuardLanguage::Shacl, None, 0, "cfg");
    establish(&q, 1, "cfg", vec![sized("a", half)], totals(1));
    let mut long = r("b", "S");
    long.focus = "x".repeat(half);
    q.committed(2, diff(vec![], vec![long], 2));
    assert_eq!(followed(&q, 2), (false, 2));
    // one of two equal results goes: its details stay, and take their room
    let q = QualityLog::open(GuardLanguage::Shacl, None, 0, "cfg");
    establish(&q, 1, "cfg", vec![r("z", "S")], totals(1));
    q.committed(2, diff(vec![], vec![sized("a", half - 30)], 2));
    q.committed(
        3,
        diff(
            vec![r("a", "S")],
            vec![sized("a", half - 30), sized("a", half - 30)],
            3,
        ),
    );
    q.committed(
        4,
        diff(
            vec![r("a", "S"), r("a", "S")],
            vec![sized("a", half - 30), sized("b", half)],
            3,
        ),
    );
    assert_eq!(followed(&q, 4), (false, 3));
}

#[test]
fn equal_results_count_against_the_most_that_are_followed() {
    let q = QualityLog::open(GuardLanguage::Shacl, None, 0, "cfg");
    let many = vec![r("a", "S"); MAX_RESULTS];
    establish(&q, 1, "cfg", many, totals(MAX_RESULTS as u64));
    assert!(q.head(1, |_| true).unwrap().unwrap().results.is_some());
    q.committed(2, diff(vec![], vec![r("b", "S")], MAX_RESULTS as u64 + 1));
    let head = q.head(2, |_| true).unwrap().unwrap();
    assert!(head.results.is_none());
    assert_eq!(head.groups[0].1, MAX_RESULTS as u64 + 1);
}

#[test]
fn a_collector_makes_no_json_past_the_limit() {
    let mut made = 0;
    let mut c = Collector::default();
    for i in 0..MAX_RESULTS + 100 {
        c.push(r(&i.to_string(), "S"), || {
            made += 1;
            "{}".into()
        });
    }
    let Listed::Counts(groups) = c.finish() else {
        panic!("followed")
    };
    assert_eq!(groups[0].1, MAX_RESULTS as u64 + 100);
    assert_eq!(made, MAX_RESULTS + 1);
}

#[test]
fn the_groups_of_too_many_results_follow_each_write() {
    let q = QualityLog::open(GuardLanguage::Shacl, None, 0, "cfg");
    let n = MAX_RESULTS as u64;
    let many = (0..=MAX_RESULTS).map(|i| r(&i.to_string(), "S")).collect();
    establish(&q, 1, "cfg", many, totals(n + 1));
    q.committed(2, diff(vec![r("0", "S")], vec![r("x", "T")], n + 1));
    let groups = |c: u64| {
        let r = q.head(c, |_| true).unwrap().unwrap();
        r.groups
            .iter()
            .map(|(g, n)| (g.shape.clone(), *n))
            .collect::<Vec<_>>()
    };
    assert_eq!(groups(2), [("S".to_string(), n), ("T".to_string(), 1)]);
    // counts that do not add up are not shown
    q.committed(3, diff(vec![], vec![r("y", "T")], n + 9));
    assert!(groups(3).is_empty());
    assert_eq!(timeline(&q).entries[2].totals.unwrap().violation, n + 9);
}

#[test]
fn a_sampled_backfill_keeps_the_last_commit_without_a_result() {
    let q = QualityLog::open(GuardLanguage::Shacl, None, 0, "cfg");
    let state = vec![r("a", "S"), r("b", "S"), r("c", "S")];
    establish(&q, 10, "cfg", state, totals(3));
    let old = QualityLog::open(GuardLanguage::Shacl, None, 0, "cfg");
    old.committed(3, full(vec![r("a", "S")]));
    old.committed(6, full(vec![r("a", "S"), r("b", "S")]));
    old.committed(9, full(vec![r("a", "S"), r("b", "S")]));
    q.set_backfill(&old, 9, || true).unwrap();
    let want = vec![f("a", None), f("b", Some(6)), f("c", Some(10))];
    assert_eq!(at(&q, 10), Some(want));
    // commits 4 and 5 were not validated, and commit 9 was
    assert_eq!(after(&q, 10), [f("a", None), f("b", Some(3)), f("c", None)]);
    let t = timeline(&q);
    let seen: Vec<_> = t.entries.iter().map(|e| (e.commit, e.after)).collect();
    assert_eq!(seen, [(3, None), (6, Some(3)), (9, Some(6)), (10, None)]);
}

#[test]
fn the_uncertainty_of_a_commit_survives_a_restart_and_a_compaction() {
    let dir = tempfile::tempdir().unwrap();
    let q = open(dir.path(), 1);
    establish(&q, 1, "cfg", vec![], totals(0));
    q.unjudged(2);
    q.committed(3, full(vec![r("a", "S")]));
    let mut head = 3;
    while head < 3 + KEEP_COMMITS + 10 {
        head += 1;
        let staged = if head % 2 == 0 {
            diff(vec![], vec![r("b", "S")], 2)
        } else {
            diff(vec![r("b", "S")], vec![], 1)
        };
        q.committed(head, staged);
    }
    q.inner.lock().compact().unwrap();
    assert_eq!(at(&q, 3), None);
    drop(q);
    let q = open(dir.path(), head);
    let find = |v: Vec<(String, Option<u64>)>| v.into_iter().find(|r| r.0 == "<a>").unwrap().1;
    assert_eq!(find(at(&q, head).unwrap()), Some(3));
    assert_eq!(find(after(&q, head)), Some(1));
}

#[test]
fn a_backfill_of_a_superseded_configuration_is_refused() {
    let q = QualityLog::open(GuardLanguage::Shacl, None, 0, "cfg");
    establish(&q, 5, "cfg", vec![], totals(0));
    let old = QualityLog::open(GuardLanguage::Shacl, None, 0, "cfg");
    old.committed(4, full(vec![]));
    assert!(matches!(
        q.set_backfill(&old, 4, || false),
        Err(Error::Conflict(_))
    ));
    assert_eq!(timeline(&q).entries.len(), 1);
    q.retire();
    assert!(q.set_backfill(&old, 4, || true).is_err());
    q.committed(6, Staged::Carry);
    assert!(q.reader().is_err());
}

#[test]
fn the_first_commit_does_not_depend_on_the_range() {
    let q = QualityLog::open(GuardLanguage::Shacl, None, 0, "cfg");
    establish(&q, 5, "cfg", vec![], totals(0));
    let old = QualityLog::open(GuardLanguage::Shacl, None, 0, "cfg");
    old.committed(3, full(vec![]));
    old.committed(4, full(vec![]));
    q.set_backfill(&old, 4, || true).unwrap();
    for to in [0, 3, 4, 9] {
        let r = TimelineRange {
            from: 0,
            to,
            limit: 1,
            keys: false,
        };
        let t = q.reader().unwrap().timeline(&r, &|_| Ok(())).unwrap();
        assert_eq!((t.first, t.recorded_from), (Some(3), Some(5)), "{to}");
    }
}

#[test]
fn a_replay_reports_what_it_holds() {
    let q = QualityLog::open(GuardLanguage::Shacl, None, 0, "cfg");
    establish(&q, 1, "cfg", vec![sized("a", 10_000)], totals(1));
    q.committed(2, Staged::Carry);
    let small = |held: u64| {
        if held > 5_000 {
            Err(Error::Cancelled)
        } else {
            Ok(())
        }
    };
    let r = q.reader().unwrap().results_at(2, &small);
    assert!(matches!(r, Err(Error::Cancelled)));
}

#[test]
fn removing_files_keeps_those_of_one_language() {
    let dir = tempfile::tempdir().unwrap();
    for f in FILES {
        std::fs::write(dir.path().join(f), "x").unwrap();
    }
    settle(Some(dir.path()), None, &[GuardLanguage::Shex]).unwrap();
    let left = |f: &str| dir.path().join(f).exists();
    assert!(!left(SHACL_FILE) && !left(SHACL_BACKFILL_FILE));
    assert!(left(SHEX_FILE) && left(SHEX_BACKFILL_FILE));
    settle(Some(dir.path()), None, &[]).unwrap();
    assert!(!left(SHEX_FILE));
}

#[test]
fn a_result_with_other_details_keeps_its_commit() {
    let q = QualityLog::open(GuardLanguage::Shex, None, 0, "cfg");
    establish(&q, 1, "cfg", vec![], totals(0));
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
