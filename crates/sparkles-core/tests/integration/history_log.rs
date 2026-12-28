//! The change log and history queries: every commit's recorded changes equal the
//! difference of the states before and after it, as a replay of the write-ahead log
//! materializes them, across compactions, bulk commits, restarts and crashes; lookups by
//! term; retention; access control; in-memory stores.

use oxrdf::{GraphName, NamedNode, Term};
use sparkles_core::Error;
use sparkles_core::annotations::nquads_line;
use sparkles_core::history::{At, HistoryOptions};
use sparkles_core::io::{RdfFormat, Source};
use sparkles_core::sparql::QueryOptions;
use sparkles_core::sparql::update::update;
use sparkles_core::store::{
    ChangeLogSettings, DiffOp, HistoryBound, HistoryQuery, ReplaceTarget, Store, StoreOptions,
    UnrecordedReason,
};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;

/// A small deterministic generator (xorshift64*).
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

/// One quad of a small universe: IRIs, inline integers, strings, language-tagged
/// strings, a few graphs.
fn quad(r: &mut Rng) -> String {
    let s = format!("<urn:s{}>", r.below(6));
    let p = format!("<urn:p{}>", r.below(3));
    let o = match r.below(4) {
        0 => format!("<urn:o{}>", r.below(4)),
        1 => format!("{}", r.below(5)),
        2 => format!("\"v{}\"", r.below(4)),
        _ => format!("\"w{}\"@en", r.below(3)),
    };
    match r.below(3) {
        0 => format!("{s} {p} {o} ."),
        g => format!("GRAPH <urn:g{g}> {{ {s} {p} {o} }}"),
    }
}

fn upd(s: &Store, u: &str) {
    update(s, u, &QueryOptions::default()).unwrap_or_else(|e| panic!("{u}: {e}"));
}

/// The quads of the live state, as canonical N-Quads lines.
fn live(s: &Store) -> BTreeSet<String> {
    lines(&s.snapshot())
}

fn lines(snap: &sparkles_core::store::Snapshot) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    snap.for_each_quad(|q| {
        out.insert(nquads_line(&snap.quad_to_terms(q).unwrap()));
        Ok(())
    })
    .unwrap();
    out
}

/// The net changes between two states: (removed, added).
fn delta(a: &BTreeSet<String>, b: &BTreeSet<String>) -> (BTreeSet<String>, BTreeSet<String>) {
    (
        a.difference(b).cloned().collect(),
        b.difference(a).cloned().collect(),
    )
}

/// The recorded changes of commit `seq`: (removed, added).
fn recorded(s: &Store, seq: u64) -> (BTreeSet<String>, BTreeSet<String>) {
    let r = s
        .history_changes(&HistoryQuery {
            from: Some(HistoryBound::Commit(seq)),
            to: Some(HistoryBound::Commit(seq)),
            ..Default::default()
        })
        .unwrap();
    assert!(r.unrecorded.is_empty(), "commit {seq}: {:?}", r.unrecorded);
    let (mut rem, mut add) = (BTreeSet::new(), BTreeSet::new());
    for c in &r.changes {
        assert_eq!(c.commit.seq, seq);
        let line = nquads_line(&c.quad);
        match c.op {
            DiffOp::Add => assert!(add.insert(line)),
            DiffOp::Remove => assert!(rem.insert(line)),
        }
    }
    (rem, add)
}

/// Run a random history with compactions, a bulk commit, transactions that change a
/// quad back, deletes of base quads and blank nodes; returns the state after every
/// commit.
fn churn(s: &Store, seed: u64, commits: usize) -> BTreeMap<u64, BTreeSet<String>> {
    let mut r = Rng(seed);
    let mut states = BTreeMap::new();
    states.insert(s.head_commit().seq, live(s));
    for i in 0..commits {
        match r.below(12) {
            0 if i > 5 => {
                s.compact().unwrap();
                continue;
            }
            1 => {
                // a quad inserted and deleted in one transaction cancels out
                let q = quad(&mut r);
                upd(
                    s,
                    &format!(
                        "INSERT DATA {{ {q} }} ; DELETE DATA {{ {q} }} ; INSERT DATA {{ <urn:t{i}> <urn:p0> {i} }}"
                    ),
                );
            }
            2 => upd(
                s,
                &format!("INSERT DATA {{ _:b <urn:p1> {i} . _:b <urn:p2> \"b{i}\" }}"),
            ),
            3 | 4 => {
                // delete what is there, base quads included
                let cur: Vec<String> = live(s).into_iter().collect();
                if cur.is_empty() {
                    continue;
                }
                let mut del = String::new();
                for _ in 0..1 + r.below(3) {
                    let l = &cur[r.below(cur.len() as u64) as usize];
                    let l = l.trim_end_matches(" .");
                    if l.contains("_:") {
                        continue;
                    }
                    // N-Quads line to a DELETE DATA quad
                    let parts: Vec<&str> = l.rsplitn(2, ' ').collect();
                    if parts[0].starts_with("<urn:g") && l.matches('<').count() >= 3 {
                        del.push_str(&format!("GRAPH {} {{ {} }} ", parts[0], parts[1]));
                    } else {
                        del.push_str(&format!("{l} . "));
                    }
                }
                if del.is_empty() {
                    continue;
                }
                upd(s, &format!("DELETE DATA {{ {del} }}"));
            }
            _ => {
                let mut ins = String::new();
                for _ in 0..1 + r.below(4) {
                    ins.push_str(&quad(&mut r));
                    ins.push(' ');
                }
                upd(s, &format!("INSERT DATA {{ {ins} }}"));
            }
        }
        let head = s.head_commit().seq;
        states.insert(head, live(s));
    }
    states
}

/// Every commit's recorded changes equal the difference of its states.
fn check_all(s: &Store, states: &BTreeMap<u64, BTreeSet<String>>, skip: &BTreeSet<u64>) {
    let seqs: Vec<u64> = states.keys().copied().collect();
    for w in seqs.windows(2) {
        let (a, b) = (w[0], w[1]);
        assert_eq!(b, a + 1, "commits are consecutive");
        if skip.contains(&b) {
            continue;
        }
        assert_eq!(
            recorded(s, b),
            delta(&states[&a], &states[&b]),
            "commit {b}"
        );
    }
}

fn opts() -> StoreOptions {
    StoreOptions {
        // small segments: sealing, sealed indexes and several files are exercised
        change_log_segment_bytes: 4096,
        ..Default::default()
    }
}

/// Whether a retained generation holds the state of a commit.
fn kept(s: &Store, seq: u64) -> bool {
    s.history()
        .reconstructable
        .iter()
        .any(|&(a, b)| (a..=b).contains(&seq))
}

#[test]
fn every_commit_equals_the_replayed_states() {
    for persistent in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let s = match persistent {
            true => Store::open(&dir.path().join("db"), opts()).unwrap(),
            false => Store::in_memory(opts()),
        };
        // a bulk load into the empty dataset is recorded in full
        let base: String = (0..40)
            .map(|i| format!("<urn:s{}> <urn:p{}> \"base{i}\" .\n", i % 6, i % 3))
            .collect();
        s.load(&[Source::from_bytes(
            base.into_bytes(),
            RdfFormat::NTriples,
            None,
        )])
        .unwrap();
        let states = churn(&s, 7, 300);
        check_all(&s, &states, &BTreeSet::new());
        // the commits of the current generation, against a replay of its log
        if persistent {
            for seq in states.keys().copied().filter(|&q| q > 0) {
                let Ok((a, _)) = s.snapshot_at(&At::Commit(seq - 1), &HistoryOptions::default())
                else {
                    continue;
                };
                let (b, _) = s
                    .snapshot_at(&At::Commit(seq), &HistoryOptions::default())
                    .unwrap();
                assert_eq!(recorded(&s, seq), delta(&lines(&a), &lines(&b)), "{seq}");
            }
            // and after a restart, from the files alone
            let root = dir.path().join("db");
            drop(s);
            let s = Store::open(&root, opts()).unwrap();
            check_all(&s, &states, &BTreeSet::new());
            let st = s.change_log_status().unwrap();
            assert!(st.segments > 1, "{st:?}");
        }
    }
}

#[test]
fn lookups_by_term_find_every_matching_change() {
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(&dir.path().join("db"), opts()).unwrap();
    let states = churn(&s, 11, 250);
    // brute force: every change of every commit
    let mut all: Vec<(u64, DiffOp, String)> = Vec::new();
    let seqs: Vec<u64> = states.keys().copied().collect();
    for w in seqs.windows(2) {
        let (rem, add) = delta(&states[&w[0]], &states[&w[1]]);
        all.extend(rem.into_iter().map(|l| (w[1], DiffOp::Remove, l)));
        all.extend(add.into_iter().map(|l| (w[1], DiffOp::Add, l)));
    }
    let iri = |s: &str| NamedNode::new(s).unwrap();
    for subj in ["urn:s0", "urn:s3", "urn:s5", "urn:nothing"] {
        for pred in [None, Some("urn:p1")] {
            let q = HistoryQuery {
                subjects: vec![Term::NamedNode(iri(subj))],
                predicates: pred.map(iri).into_iter().collect(),
                ..Default::default()
            };
            let r = s.history_changes(&q).unwrap();
            let got: BTreeSet<(u64, DiffOp, String)> = r
                .changes
                .iter()
                .map(|c| (c.commit.seq, c.op, nquads_line(&c.quad)))
                .collect();
            let want: BTreeSet<(u64, DiffOp, String)> = all
                .iter()
                .filter(|(_, _, l)| l.starts_with(&format!("<{subj}> ")))
                .filter(|(_, _, l)| pred.is_none_or(|p| l.contains(&format!(" <{p}> "))))
                .cloned()
                .collect();
            assert_eq!(got, want, "{subj} {pred:?}");
            // in commit order
            assert!(
                r.changes
                    .windows(2)
                    .all(|w| w[0].commit.seq <= w[1].commit.seq)
            );
        }
    }
    // an object (an inline integer), a graph, removals only, a range, newest first
    let q = HistoryQuery {
        objects: vec![Term::Literal(oxrdf::Literal::from(3i64))],
        graphs: vec![GraphName::NamedNode(iri("urn:g1"))],
        op: Some(DiffOp::Remove),
        from: Some(HistoryBound::Commit(50)),
        to: Some(HistoryBound::Commit(200)),
        descending: true,
        ..Default::default()
    };
    let r = s.history_changes(&q).unwrap();
    let want: Vec<(u64, String)> = all
        .iter()
        .filter(|(c, op, l)| {
            (50..=200).contains(c)
                && *op == DiffOp::Remove
                && l.ends_with(" <urn:g1> .")
                && l.contains(" \"3\"^^<http://www.w3.org/2001/XMLSchema#integer> ")
        })
        .map(|(c, _, l)| (*c, l.clone()))
        .collect();
    let mut got: Vec<(u64, String)> = r
        .changes
        .iter()
        .map(|c| (c.commit.seq, nquads_line(&c.quad)))
        .collect();
    assert!(got.windows(2).all(|w| w[0].0 >= w[1].0), "newest first");
    got.sort();
    assert_eq!(got, want);
    // the last commit that changed a subject: newest first, limit 1
    let q = HistoryQuery {
        subjects: vec![Term::NamedNode(iri("urn:s2"))],
        descending: true,
        limit: 1,
        ..Default::default()
    };
    let r = s.history_changes(&q).unwrap();
    let last = all
        .iter()
        .filter(|(_, _, l)| l.starts_with("<urn:s2> "))
        .map(|c| c.0)
        .max();
    assert_eq!(r.changes.first().map(|c| c.commit.seq), last);
    assert_eq!(
        r.truncated,
        all.iter()
            .filter(|(_, _, l)| l.starts_with("<urn:s2> "))
            .count()
            > 1
    );
}

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap() {
        let e = e.unwrap();
        let t = to.join(e.file_name());
        if e.file_type().unwrap().is_dir() {
            copy_dir(&e.path(), &t);
        } else if e.file_name() != "sparkles.lock" {
            std::fs::copy(e.path(), &t).unwrap();
        }
    }
}

/// The open segment of a log directory.
fn open_segment(root: &Path) -> std::path::PathBuf {
    let mut v: Vec<_> = std::fs::read_dir(root.join("changes"))
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|e| e == "log"))
        .collect();
    v.sort();
    v.pop().unwrap()
}

#[test]
fn a_crash_loses_no_recorded_change() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("db");
    let s = Store::open(&root, opts()).unwrap();
    // Disable scheduling before the first write. A worker already scheduled by
    // churn could otherwise drain later commits while the files are being copied.
    let log = s.change_log().unwrap().clone();
    log.set_background(false);
    let mut states = churn(&s, 3, 60);
    s.flush_change_log().unwrap();
    for i in 0..40 {
        upd(
            &s,
            &format!("INSERT DATA {{ <urn:s{}> <urn:i{i}> {i} . }}", i % 6),
        );
        states.insert(s.head_commit().seq, live(&s));
    }
    assert!(log.status().pending > 0);
    // a crash: the files as they are now
    let crash = dir.path().join("crash");
    copy_dir(&root, &crash);
    {
        let c = Store::open(&crash, opts()).unwrap();
        check_all(&c, &states, &BTreeSet::new());
    }
    // a torn tail: the last record cut in half, and garbage after it
    let crash2 = dir.path().join("crash2");
    copy_dir(&root, &crash2);
    let seg = open_segment(&crash2);
    // the records end where the zeros written ahead of them begin
    let bytes = std::fs::read(&seg).unwrap();
    let end = bytes.iter().rposition(|&b| b != 0).unwrap() + 1;
    let f = std::fs::OpenOptions::new().write(true).open(&seg).unwrap();
    f.set_len(end as u64 - 7).unwrap();
    drop(f);
    {
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new().append(true).open(&seg).unwrap();
        f.write_all(&[0x55; 40]).unwrap();
    }
    {
        let c = Store::open(&crash2, opts()).unwrap();
        check_all(&c, &states, &BTreeSet::new());
    }
    // a sealed segment whose index was never written is indexed again
    let crash3 = dir.path().join("crash3");
    copy_dir(&root, &crash3);
    let idx: Vec<_> = std::fs::read_dir(crash3.join("changes"))
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|e| e == "idx"))
        .collect();
    assert!(!idx.is_empty());
    std::fs::remove_file(&idx[0]).unwrap();
    {
        let c = Store::open(&crash3, opts()).unwrap();
        check_all(&c, &states, &BTreeSet::new());
        assert!(idx[0].exists());
    }
    // the original keeps working, and closing it writes the queue
    log.set_background(true);
    drop(s);
    let s = Store::open(&root, opts()).unwrap();
    check_all(&s, &states, &BTreeSet::new());
}

fn check_bulk_crash(count: u64, expect_summary: bool) {
    use sparkles_core::commit::CommitKind;
    use sparkles_core::guard::WriteOptions;

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("db");
    let options = StoreOptions {
        bulk_threshold: 1,
        change_log_bulk_max_quads: 50,
        ..opts()
    };
    let s = Store::open(&root, options.clone()).unwrap();
    let log = s.change_log().unwrap();
    log.set_background(false);
    // Establish the last durable record before publishing the new generation.
    upd(&s, "INSERT DATA { <urn:seed> <urn:p> 0 }");
    s.flush_change_log().unwrap();
    // Recovery needs both states to distinguish a small delta from a summary.
    s.create_snapshot("before", &At::Head, None).unwrap();
    let before = live(&s);
    let data: String = (0..count)
        .map(|i| format!("<urn:s{i}> <urn:p> {i} .\n"))
        .collect();
    let receipt = s
        .load_with(
            &[Source::from_bytes(
                data.into_bytes(),
                RdfFormat::Turtle,
                None,
            )],
            CommitKind::Load,
            &WriteOptions {
                author: Some("user:ann".into()),
                message: Some("bulk import".into()),
                ..Default::default()
            },
        )
        .unwrap();
    assert!(receipt.committed && receipt.commit.bulk);
    let seq = receipt.commit.seq;
    let status = log.status();
    assert_eq!((status.last, status.pending), (Some(seq - 1), 1));
    let crash = dir.path().join("crash");
    copy_dir(&root, &crash);

    // The queued entry still has its author in the original store.
    let original = s.commit_record(seq).unwrap();
    assert_eq!(original.author.as_deref(), Some("user:ann"));
    let recovered = Store::open(&crash, options).unwrap();
    let after = live(&recovered);
    assert_eq!(after, live(&s));
    let commit = recovered.commit_record(seq).unwrap();
    assert!(commit.bulk);
    assert_eq!((commit.inserted, commit.deleted), (count, 0));
    assert_eq!(commit.message.as_deref(), Some("bulk import"));
    assert_eq!(commit.author, None);
    if expect_summary {
        let history = recovered
            .history_changes(&HistoryQuery {
                from: Some(HistoryBound::Commit(seq)),
                ..Default::default()
            })
            .unwrap();
        assert!(history.changes.is_empty());
        let [gap] = history.unrecorded.as_slice() else {
            panic!("expected one bulk summary");
        };
        assert_eq!(
            (gap.from, gap.to, gap.reason),
            (seq, seq, UnrecordedReason::Bulk)
        );
    } else {
        assert_eq!(recorded(&recovered, seq), delta(&before, &after));
    }
}

#[test]
fn a_crash_after_bulk_publication_recovers_detail() {
    check_bulk_crash(20, false);
}

#[test]
fn a_crash_after_bulk_publication_recovers_a_bulk_summary() {
    check_bulk_crash(60, true);
}

#[test]
fn a_crash_after_the_first_bulk_load_leaves_a_history_gap() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("db");
    let options = StoreOptions {
        bulk_threshold: 0,
        ..opts()
    };
    let s = Store::open(&root, options.clone()).unwrap();
    let log = s.change_log().unwrap();
    log.set_background(false);
    let source = Source::from_bytes(
        b"<urn:s> <urn:p> <urn:o> .\n".to_vec(),
        RdfFormat::NTriples,
        None,
    );
    assert_eq!(s.load(&[source]).unwrap(), 1);
    let head = s.head_commit();
    assert!(head.bulk);
    assert_eq!(head.seq, 1);
    // The first record is still queued. No earlier record anchors recovery.
    let status = log.status();
    assert_eq!((status.last, status.pending), (None, 1));
    let crash = dir.path().join("crash");
    copy_dir(&root, &crash);

    let recovered = Store::open(&crash, options).unwrap();
    assert_eq!(recovered.head_commit().seq, 1);
    assert_eq!(live(&recovered), live(&s));
    assert!(recovered.commit_record(1).is_none());
    let history = recovered.history_changes(&HistoryQuery::default()).unwrap();
    assert!(history.changes.is_empty());
    let [gap] = history.unrecorded.as_slice() else {
        panic!("expected one history gap");
    };
    assert_eq!(
        (gap.from, gap.to, gap.reason),
        (1, 1, UnrecordedReason::Gap)
    );
}

#[test]
fn history_reaches_back_past_compactions_and_collected_generations() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("db");
    let s = Store::open(&root, opts()).unwrap();
    upd(&s, "INSERT DATA { <urn:a> <urn:name> \"Ann\" }");
    upd(
        &s,
        "DELETE DATA { <urn:a> <urn:name> \"Ann\" } ; INSERT DATA { <urn:a> <urn:name> \"Anna\" }",
    );
    s.compact().unwrap();
    upd(&s, "INSERT DATA { <urn:b> <urn:name> \"Bo\" }");
    s.compact().unwrap();
    upd(
        &s,
        "DELETE DATA { <urn:a> <urn:name> \"Anna\" } ; INSERT DATA { <urn:a> <urn:name> \"Annie\" }",
    );
    // no generation holds commit 1, but its changes are recorded
    assert!(!kept(&s, 1));
    let r = s
        .history_changes(&HistoryQuery {
            subjects: vec![Term::NamedNode(NamedNode::new("urn:a").unwrap())],
            ..Default::default()
        })
        .unwrap();
    let got: Vec<(u64, DiffOp, String)> = r
        .changes
        .iter()
        .map(|c| match &c.quad.object {
            Term::Literal(l) => (c.commit.seq, c.op, l.value().to_string()),
            t => panic!("{t}"),
        })
        .collect();
    assert_eq!(
        got,
        vec![
            (1, DiffOp::Add, "Ann".into()),
            (2, DiffOp::Remove, "Ann".into()),
            (2, DiffOp::Add, "Anna".into()),
            (4, DiffOp::Remove, "Anna".into()),
            (4, DiffOp::Add, "Annie".into()),
        ]
    );
    // a diff across the collected generations reads the change log
    let d = s
        .diff(&At::Commit(1), &At::Head, &Default::default())
        .unwrap();
    assert_eq!((d.added, d.removed), (2, 1));
}

#[test]
fn bulk_commits_are_recorded_or_summarized() {
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(
        &dir.path().join("db"),
        StoreOptions {
            bulk_threshold: 1,
            change_log_bulk_max_quads: 50,
            ..opts()
        },
    )
    .unwrap();
    let nt = |n: usize, off: usize| {
        let s: String = (off..off + n)
            .map(|i| format!("<urn:s{i}> <urn:p> {i} .\n"))
            .collect();
        Source::from_bytes(s.into_bytes(), RdfFormat::Turtle, None)
    };
    s.load(&[nt(20, 0)]).unwrap(); // commit 1: bulk into an empty dataset
    // commit 2: bulk (about 80 bytes a quad), both states hold 80 > 50 quads
    s.load(&[nt(60, 20)]).unwrap();
    upd(&s, "INSERT DATA { <urn:x> <urn:p> 1 }"); // commit 3
    let r = s.history_changes(&HistoryQuery::default()).unwrap();
    assert_eq!(r.changes.iter().filter(|c| c.commit.seq == 1).count(), 20);
    assert_eq!(r.changes.iter().filter(|c| c.commit.seq == 2).count(), 0);
    assert_eq!(r.changes.iter().filter(|c| c.commit.seq == 3).count(), 1);
    assert_eq!(r.unrecorded.len(), 1);
    assert_eq!(
        (
            r.unrecorded[0].from,
            r.unrecorded[0].to,
            r.unrecorded[0].reason
        ),
        (2, 2, UnrecordedReason::Bulk)
    );
    let commit2 = r.changes.iter().find(|c| c.commit.seq == 1).unwrap();
    assert!(commit2.commit.bulk);
}

#[test]
fn small_bulk_commits_into_large_datasets_are_recorded() {
    use sparkles_core::store::ReplaceTarget;
    // the limit applies to what a bulk commit changes, not to the size of the states
    for persistent in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let o = StoreOptions {
            bulk_threshold: 10,
            change_log_bulk_max_quads: 100,
            // the test damages a `flat` permutation file
            build: crate::flat_options().build,
            ..opts()
        };
        let s = if persistent {
            Store::open(&dir.path().join("db"), o).unwrap()
        } else {
            Store::in_memory(o)
        };
        let ttl = |n: usize, off: usize, g: Option<&str>| {
            let body: String = (off..off + n)
                .map(|i| match g {
                    Some(g) => format!("<urn:s{i}> <urn:p> \"{i}\" <{g}> .\n"),
                    None => format!("<urn:s{i}> <urn:p> \"{i}\" .\n"),
                })
                .collect();
            Source::from_bytes(
                body.into_bytes(),
                if g.is_some() {
                    RdfFormat::NQuads
                } else {
                    RdfFormat::NTriples
                },
                None,
            )
        };
        s.load(&[ttl(300, 0, None)]).unwrap(); // commit 1: 300 quads
        let before = live(&s);
        // commit 2: 40 new quads and 3 that the dataset holds already, in a bulk build
        s.load(&[ttl(43, 297, None)]).unwrap();
        let after = live(&s);
        assert_eq!(after.len(), 340);
        assert_eq!(
            recorded(&s, 2),
            delta(&before, &after),
            "persistent {persistent}"
        );
        s.compact().unwrap();
        // the commit's states are collected or not, its changes stay in the log
        let r = s.history_changes(&HistoryQuery::default()).unwrap();
        assert!(
            r.unrecorded.iter().all(|u| u.from > 2 || u.to < 2),
            "{:?}",
            r.unrecorded
        );
        // commit 3: a graph of 25 quads, then its replacement by 20 others
        s.load(&[ttl(25, 1000, Some("urn:g"))]).unwrap();
        let before = live(&s);
        s.replace(
            ReplaceTarget::Named(NamedNode::new("urn:g").unwrap()),
            &[ttl(20, 2000, Some("urn:g"))],
        )
        .unwrap();
        let after = live(&s);
        let (rem, add) = recorded(&s, 4);
        assert_eq!((rem.len(), add.len()), (25, 20));
        assert_eq!((rem, add), delta(&before, &after));
        // blank nodes, inline numbers, language tags and triple terms keep their keys
        let before = live(&s);
        let mixed: String = (0..20)
            .map(|i| {
                format!(
                    "_:b{i} <urn:p> {i}, {i}.5, \"t{i}\"@en, <<( <urn:s{i}> <urn:p> _:b{i} )>> .\n"
                )
            })
            .collect();
        s.load(&[Source::from_bytes(
            mixed.into_bytes(),
            RdfFormat::Turtle,
            None,
        )])
        .unwrap();
        let after = live(&s);
        let (rem, add) = recorded(&s, 5);
        assert_eq!((rem.len(), add.len()), (0, 80));
        assert_eq!((rem, add), delta(&before, &after));
        // a bulk load of more than the limit is still a summary
        s.load(&[ttl(120, 5000, None)]).unwrap();
        let r = s.history_changes(&HistoryQuery::default()).unwrap();
        // and so is the first load, which put 300 quads into an empty dataset
        let gaps: Vec<(u64, UnrecordedReason)> =
            r.unrecorded.iter().map(|u| (u.from, u.reason)).collect();
        assert_eq!(
            gaps,
            [(1, UnrecordedReason::Bulk), (6, UnrecordedReason::Bulk)]
        );
    }
}

#[cfg(unix)]
#[test]
fn a_lookup_error_makes_a_bulk_commit_a_summary() {
    use sparkles_core::store::ReplaceTarget;
    use std::os::unix::fs::FileExt;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("db");
    let s = Store::open(
        &root,
        StoreOptions {
            bulk_threshold: 1,
            change_log_bulk_max_quads: 100,
            // the damaged file below is one of a flat index
            build: crate::flat_options().build,
            ..opts()
        },
    )
    .unwrap();
    let nq = |lines: Vec<String>| {
        Source::from_bytes(lines.join("\n").into_bytes(), RdfFormat::NQuads, None)
    };
    // commit 1: 20,000 default-graph quads and 10 quads of a named graph
    let mut first: Vec<String> = (0..20_000)
        .map(|i| format!("<urn:s{i:06}> <urn:p> <urn:o> ."))
        .collect();
    first.extend((0..10).map(|i| format!("<urn:a{i}> <urn:p> <urn:o> <urn:g> .")));
    s.load(&[nq(first)]).unwrap();
    // the first block of the SPO index becomes unreadable
    let current = std::fs::read_to_string(root.join("CURRENT")).unwrap();
    let spo = root.join(current.trim()).join("spo.dat");
    let f = std::fs::OpenOptions::new().write(true).open(&spo).unwrap();
    f.write_all_at(&[255; 4], 0).unwrap();
    f.sync_all().unwrap();
    // commit 2: the graph is replaced by 10 others
    let new: Vec<String> = (0..10)
        .map(|i| format!("<urn:z{i}> <urn:p> <urn:o> <urn:g> ."))
        .collect();
    s.replace(
        ReplaceTarget::Named(NamedNode::new("urn:g").unwrap()),
        &[nq(new)],
    )
    .expect("the build reads GSPO, so a corrupt SPO block must not fail the replace");
    let r = s.history_changes(&HistoryQuery::default()).unwrap();
    let in2 = r.changes.iter().filter(|c| c.commit.seq == 2);
    let (adds, removes) = in2.fold((0, 0), |(a, d), c| match c.op {
        DiffOp::Add => (a + 1, d),
        _ => (a, d + 1),
    });
    // The lookups that decide which quads changed read the damaged SPO block, so the
    // commit is recorded as a summary. If a later change makes those lookups read
    // another permutation, this fails and the test needs a new way to break them.
    assert_eq!((adds, removes), (0, 0), "{:?}", r.unrecorded);
    assert!(
        r.unrecorded
            .iter()
            .any(|u| u.from <= 2 && 2 <= u.to && u.reason == UnrecordedReason::Bulk),
        "{:?}",
        r.unrecorded
    );
}

#[test]
fn retention_drops_whole_segments_from_the_oldest() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("db");
    let s = Store::open(&root, opts()).unwrap();
    for i in 0..400 {
        upd(
            &s,
            &format!(
                "INSERT DATA {{ <urn:s{i}> <urn:p> \"a fairly long literal to fill segments {i}\" }}"
            ),
        );
    }
    let all = s.history_changes(&HistoryQuery::default()).unwrap();
    assert_eq!(all.changes.len(), 400);
    let before = s.change_log_status().unwrap();
    assert!(before.segments > 5, "{before:?}");
    // keep the last 100 commits: segments wholly older go, the one holding 300 stays
    s.set_change_log_settings(ChangeLogSettings {
        keep_commits: Some(100),
        ..Default::default()
    })
    .unwrap();
    let st = s.change_log_status().unwrap();
    assert!(st.first.unwrap() > 1 && st.first.unwrap() <= 301, "{st:?}");
    let r = s.history_changes(&HistoryQuery::default()).unwrap();
    assert_eq!(r.unrecorded[0].reason, UnrecordedReason::BeforeLog);
    assert_eq!(
        (r.unrecorded[0].from, r.unrecorded[0].to),
        (1, st.first.unwrap() - 1)
    );
    assert_eq!(r.changes.len() as u64, 400 - (st.first.unwrap() - 1));
    // a size limit
    s.set_change_log_settings(ChangeLogSettings {
        max_bytes: Some(3 * 4096),
        ..Default::default()
    })
    .unwrap();
    let st = s.change_log_status().unwrap();
    assert!(st.segments <= 4 && st.bytes <= 4 * 4096 + 4096, "{st:?}");
    // the settings survive a restart, and the files on disk match
    drop(s);
    let s = Store::open(&root, opts()).unwrap();
    assert_eq!(
        s.change_log_status().unwrap().first,
        Some(st.first.unwrap())
    );
    let files = std::fs::read_dir(root.join("changes")).unwrap().count();
    assert_eq!(
        files,
        2 * st.segments - 1,
        "a .log per segment and an .idx per sealed one"
    );
    // off removes the log; on again starts at the next commit
    s.set_change_log_settings(ChangeLogSettings {
        enabled: Some(false),
        ..Default::default()
    })
    .unwrap();
    assert!(!root.join("changes").exists());
    assert!(matches!(
        s.history_changes(&HistoryQuery::default()),
        Err(Error::HistoryUnsupported(_))
    ));
    s.set_change_log_settings(ChangeLogSettings::default())
        .unwrap();
    upd(&s, "INSERT DATA { <urn:after> <urn:p> 1 }");
    let r = s.history_changes(&HistoryQuery::default()).unwrap();
    assert_eq!(r.changes.len(), 1);
    assert_eq!(r.unrecorded[0].reason, UnrecordedReason::Gap);
    assert_eq!((r.unrecorded[0].from, r.unrecorded[0].to), (1, 400));
}

#[test]
fn retention_by_age_drops_old_segments_at_the_tick() {
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(&dir.path().join("db"), opts()).unwrap();
    // commit times never go back: start after the root commit's
    let now = Arc::new(std::sync::atomic::AtomicI64::new(
        s.head_commit().timestamp_ms,
    ));
    let clock = now.clone();
    s.set_clock(Arc::new(move || {
        clock.load(std::sync::atomic::Ordering::SeqCst)
    }));
    for i in 0..300 {
        now.fetch_add(1000, std::sync::atomic::Ordering::SeqCst);
        upd(
            &s,
            &format!(
                "INSERT DATA {{ <urn:s{i}> <urn:p> \"a fairly long literal to fill segments {i}\" }}"
            ),
        );
    }
    s.set_change_log_settings(ChangeLogSettings {
        keep_age_ms: Some(50_000),
        ..Default::default()
    })
    .unwrap();
    // nothing goes before the tick, which knows the time
    assert_eq!(s.change_log_status().unwrap().first, Some(1));
    s.history_tick().unwrap();
    let first = s.change_log_status().unwrap().first.unwrap();
    // commit 250 was made 50 s before the last: every commit after it stays
    assert!(first > 1 && first <= 251, "{first}");
}

#[test]
fn history_respects_graph_views_and_triple_protections() {
    use sparkles_core::access::{
        Caller, GraphAccess, GraphRule, Graphs, Limits, Protection, Rule, TripleRules,
    };
    let s = Store::in_memory(StoreOptions::default());
    upd(
        &s,
        "INSERT DATA { <urn:a> <urn:name> \"A\" . <urn:a> <urn:salary> 10 . GRAPH <urn:secret> { <urn:a> <urn:name> \"S\" } }",
    );
    upd(
        &s,
        "DELETE DATA { <urn:a> <urn:salary> 10 } ; INSERT DATA { <urn:a> <urn:salary> 11 }",
    );
    let default_only = Graphs::Only(GraphRule::new(["default"], &[]));
    let run = |a: GraphAccess| {
        s.history_changes(&HistoryQuery {
            access: Some(Arc::new(a)),
            ..Default::default()
        })
    };
    // a graph view: the secret graph's change is hidden
    let r = run(GraphAccess::graphs(default_only.clone(), Graphs::none())).unwrap();
    assert_eq!(r.changes.len(), 4);
    assert!(
        r.changes
            .iter()
            .all(|c| c.quad.graph_name.is_default_graph())
    );
    // a protection of a predicate: the salary's history is hidden too
    let protect = |classes: Option<Vec<String>>| TripleRules {
        rules: vec![Rule {
            protection: Arc::new(Protection {
                name: "pay".into(),
                predicates: Some(vec!["urn:salary".into()]),
                classes,
                subclasses: false,
                graphs: None,
                pattern: None,
                prefixes: Default::default(),
                hide_inferences: false,
            }),
            read: Graphs::none(),
            write: Graphs::none(),
        }],
        caller: Caller::default(),
        limits: Limits::default(),
    };
    let r = run(GraphAccess::with_triples(
        Graphs::All,
        Graphs::All,
        protect(None),
    ))
    .unwrap();
    let names: Vec<String> = r
        .changes
        .iter()
        .map(|c| c.quad.predicate.to_string())
        .collect();
    assert_eq!(names, vec!["<urn:name>", "<urn:name>"]);
    // a protection that depends on the data is refused
    let e = run(GraphAccess::with_triples(
        Graphs::All,
        Graphs::All,
        protect(Some(vec!["urn:Person".into()])),
    ))
    .unwrap_err();
    assert!(matches!(e, Error::NotPermitted(_)), "{e}");
}

#[test]
fn authors_and_messages_are_recorded() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("db");
    let s = Store::open(&root, opts()).unwrap();
    let mut o = QueryOptions::default();
    o.write.author = Some("user:ann".into());
    o.write.message = Some("first".into());
    update(&s, "INSERT DATA { <urn:a> <urn:p> 1 }", &o).unwrap();
    upd(&s, "INSERT DATA { <urn:a> <urn:p> 2 }");
    let check = |s: &Store| {
        let r = s.history_changes(&HistoryQuery::default()).unwrap();
        let c1 = &r.changes[0].commit;
        assert_eq!(c1.author.as_deref(), Some("user:ann"));
        assert_eq!(c1.message.as_deref(), Some("first"));
        assert_eq!(r.changes[1].commit.author, None);
    };
    check(&s);
    drop(s);
    check(&Store::open(&root, opts()).unwrap());
}

#[test]
fn time_bounds_select_commits_by_their_timestamps() {
    let s = Store::in_memory(StoreOptions::default());
    // commit times never go back: count from the root commit's
    let t0 = s.head_commit().timestamp_ms;
    let now = Arc::new(std::sync::atomic::AtomicI64::new(t0));
    let clock = now.clone();
    s.set_clock(Arc::new(move || {
        clock.load(std::sync::atomic::Ordering::SeqCst)
    }));
    for i in 1..=5 {
        now.store(t0 + i * 1000, std::sync::atomic::Ordering::SeqCst);
        upd(&s, &format!("INSERT DATA {{ <urn:s> <urn:p> {i} }}"));
    }
    let r = s
        .history_changes(&HistoryQuery {
            from: Some(HistoryBound::Time(t0 + 1500)),
            to: Some(HistoryBound::At(At::Time(t0 + 4000))),
            ..Default::default()
        })
        .unwrap();
    let seqs: Vec<u64> = r.changes.iter().map(|c| c.commit.seq).collect();
    assert_eq!(seqs, vec![2, 3, 4]);
    assert_eq!((r.from, r.to), (2, 4));
}

/// The solutions of a SELECT as strings, one row per line, cells separated by spaces
/// (`-` for unbound).
fn select(snap: Arc<sparkles_core::store::Snapshot>, q: &str, o: &QueryOptions) -> Vec<String> {
    let r = sparkles_core::sparql::query(snap, q, o).unwrap_or_else(|e| panic!("{q}: {e}"));
    r.rows()
        .unwrap()
        .into_iter()
        .map(|row| {
            row.values()
                .iter()
                .map(|t| match t {
                    None => "-".to_string(),
                    Some(Term::Literal(l)) => l.value().to_string(),
                    Some(t) => t.to_string(),
                })
                .collect::<Vec<_>>()
                .join(" ")
        })
        .collect()
}

const HIST: &str = "PREFIX hist: <urn:x-sparkles:history#> PREFIX : <urn:>";

#[cfg(feature = "failpoints")]
mod native_history_controls {
    use super::*;
    use sparkles_core::store::{HistoryCheckOutcome, set_history_check_observer};
    use sparkles_core::task::Cancellation;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    const WAIT: Duration = Duration::from_secs(10);

    #[derive(Clone, Copy)]
    enum Trigger {
        Composition,
        Primary,
        Deadline,
    }

    struct ResetObserver;
    impl Drop for ResetObserver {
        fn drop(&mut self) {
            set_history_check_observer(None);
        }
    }

    fn recorded_store() -> Arc<Store> {
        let s = Arc::new(Store::in_memory(StoreOptions::default()));
        s.snapshot()
            .change_log
            .as_ref()
            .unwrap()
            .set_background(false);
        for n in 0..640 {
            upd(&s, &format!("INSERT DATA {{ <urn:s{n}> <urn:p> {n} }}"));
        }
        s.flush_change_log().unwrap();
        assert_eq!(s.head_commit().seq, 640, "distinct recorded commits");
        s
    }

    fn during_scan(trigger: Trigger, native: bool) {
        let s = recorded_store();
        let primary = Arc::new(AtomicBool::new(false));
        let secondary = Arc::new(AtomicBool::new(false));
        let opts = QueryOptions {
            cancel: Some(primary.clone()),
            cancellation: Some(Cancellation::from_flags([secondary.clone()])),
            deadline: matches!(trigger, Trigger::Deadline)
                .then(|| Instant::now() + Duration::from_secs(1)),
            no_cache: true,
            ..Default::default()
        };
        let (paused_tx, paused_rx) = mpsc::sync_channel(1);
        let (release_tx, release_rx) = mpsc::sync_channel(1);
        let release_rx = Mutex::new(release_rx);
        let outcomes = Arc::new(Mutex::new(Vec::new()));
        let observed = outcomes.clone();
        let worker = std::thread::spawn(move || {
            let _reset = ResetObserver;
            set_history_check_observer(Some(Arc::new(move |n, outcome, deadline| {
                observed.lock().unwrap().push((n, outcome));
                if n == 256 && outcome == HistoryCheckOutcome::Before {
                    let _ = paused_tx.send(deadline);
                    let _ = release_rx.lock().unwrap().recv_timeout(WAIT);
                }
            })));
            if native {
                s.history_changes(&HistoryQuery {
                    from: Some(HistoryBound::At(At::Commit(1))),
                    cancel: opts.cancel,
                    cancellation: opts.cancellation,
                    deadline: opts.deadline,
                    ..Default::default()
                })
                .map(|result| result.changes.len())
            } else {
                sparkles_core::sparql::query(
                    s.snapshot(),
                    &format!("{HIST} SELECT ?s ?c WHERE {{ SERVICE hist:changes {{ << ?s :p ?o >> hist:commit ?c }} }}"),
                    &opts,
                )
                .map(|result| result.len())
            }
        });
        let reached = paused_rx.recv_timeout(WAIT);
        if let Ok(deadline) = reached {
            match trigger {
                Trigger::Composition => secondary.store(true, Ordering::Relaxed),
                Trigger::Primary => primary.store(true, Ordering::Relaxed),
                Trigger::Deadline => {
                    if let Some(at) = deadline {
                        // Expire the actual worker's bound, while touching no log/store state.
                        while Instant::now() <= at {
                            std::thread::yield_now();
                        }
                    }
                }
            }
        }
        let _ = release_tx.send(());
        let result = worker.join().expect("history worker panicked");
        let native_deadline = reached.expect("native scan callback256 must be reached");
        let expected = match trigger {
            Trigger::Deadline => {
                assert!(native_deadline.is_some());
                assert!(matches!(result, Err(Error::Timeout)), "{result:?}");
                HistoryCheckOutcome::Timeout
            }
            _ => {
                assert!(matches!(result, Err(Error::Cancelled)), "{result:?}");
                HistoryCheckOutcome::Cancelled
            }
        };
        let actual = outcomes.lock().unwrap().clone();
        eprintln!("actual native history outcomes: {actual:?}; worker released and joined");
        assert_eq!(
            actual,
            vec![(256, HistoryCheckOutcome::Before), (256, expected)],
            "the acknowledged native scan check must reject, rather than finish the scan and fail a later Ctx check"
        );
        assert_eq!(
            primary.load(Ordering::Relaxed),
            matches!(trigger, Trigger::Primary)
        );
        assert_eq!(
            secondary.load(Ordering::Relaxed),
            matches!(trigger, Trigger::Composition)
        );
    }

    #[test]
    fn composed_cancel_reaches_native_history_scan() {
        during_scan(Trigger::Composition, false);
    }

    #[test]
    fn primary_cancel_reaches_native_history_scan() {
        during_scan(Trigger::Primary, false);
    }

    #[test]
    fn absolute_deadline_reaches_native_history_scan() {
        during_scan(Trigger::Deadline, false);
    }

    #[test]
    fn direct_composed_cancel_survives_bound_resolution() {
        during_scan(Trigger::Composition, true);
    }
}

#[test]
fn native_and_service_history_preserve_default_bounds_limits_and_visibility() {
    use sparkles_core::access::{GraphAccess, GraphRule, Graphs};

    let s = Store::in_memory(StoreOptions::default());
    for data in [
        "<urn:a> <urn:p> 1",
        "GRAPH <urn:secret> { <urn:a> <urn:p> 2 }",
        "<urn:b> <urn:p> 3",
        "<urn:c> <urn:p> 4",
    ] {
        upd(&s, &format!("INSERT DATA {{ {data} }}"));
    }
    s.flush_change_log().unwrap();
    let default = HistoryQuery::default();
    let commits = |q: HistoryQuery| {
        let r = s.history_changes(&q).unwrap();
        assert!(r.unrecorded.is_empty());
        (
            r.changes.iter().map(|c| c.commit.seq).collect::<Vec<_>>(),
            r.truncated,
        )
    };
    assert_eq!(commits(default), (vec![1, 2, 3, 4], false));
    let service = |params: &str, opts: &QueryOptions| {
        select(
            s.snapshot(),
            &format!(
                "{HIST} SELECT ?c ?v ?g WHERE {{ SERVICE hist:changes {{ << ?s :p ?v >> hist:commit ?c ; hist:graph ?g {params} }} }}"
            ),
            opts,
        )
    };
    let opts = QueryOptions::default();
    assert_eq!(
        service("", &opts),
        ["1 1 -", "2 2 <urn:secret>", "3 3 -", "4 4 -"]
    );
    assert_eq!(
        commits(HistoryQuery {
            from: Some(HistoryBound::Commit(2)),
            to: Some(HistoryBound::Commit(4)),
            descending: true,
            limit: 2,
            ..Default::default()
        }),
        (vec![4, 3], true)
    );
    assert_eq!(
        service(
            "; hist:from 2 ; hist:to 4 ; hist:order hist:descending ; hist:limit 2",
            &opts
        ),
        ["4 4 -", "3 3 -"]
    );
    assert_eq!(
        commits(HistoryQuery {
            limit: 4,
            ..Default::default()
        }),
        (vec![1, 2, 3, 4], false)
    );
    assert_eq!(
        commits(HistoryQuery {
            from: Some(HistoryBound::Commit(5)),
            to: Some(HistoryBound::Commit(9)),
            ..Default::default()
        }),
        (vec![], false)
    );
    assert!(service("; hist:from 5 ; hist:to 9", &opts).is_empty());
    assert!(
        commits(HistoryQuery {
            predicates: vec![NamedNode::new("urn:absent").unwrap()],
            ..Default::default()
        })
        .0
        .is_empty()
    );
    let access = Arc::new(GraphAccess::graphs(
        Graphs::Only(GraphRule::new(["default"], &[])),
        Graphs::none(),
    ));
    assert_eq!(
        commits(HistoryQuery {
            access: Some(access.clone()),
            ..Default::default()
        }),
        (vec![1, 3, 4], false)
    );
    assert_eq!(
        service(
            "",
            &QueryOptions {
                graphs: Some(access),
                ..Default::default()
            }
        ),
        ["1 1 -", "3 3 -", "4 4 -"]
    );
}

#[test]
fn sparql_history_queries() {
    for persistent in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let s = match persistent {
            true => Store::open(&dir.path().join("db"), opts()).unwrap(),
            false => Store::in_memory(opts()),
        };
        let mut o = QueryOptions::default();
        o.write.author = Some("user:ann".into());
        o.write.message = Some("hello".into());
        update(
            &s,
            "INSERT DATA { <urn:a> <urn:name> \"Ann\" . <urn:b> <urn:name> \"Bo\" }",
            &o,
        )
        .unwrap(); // 1
        upd(
            &s,
            "DELETE DATA { <urn:a> <urn:name> \"Ann\" } ; INSERT DATA { <urn:a> <urn:name> \"Anna\" }",
        ); // 2
        if persistent {
            s.compact().unwrap();
        }
        upd(&s, "INSERT DATA { GRAPH <urn:g> { <urn:a> <urn:age> 30 } }"); // 3
        upd(
            &s,
            "DELETE DATA { GRAPH <urn:g> { <urn:a> <urn:age> 30 } } ; INSERT DATA { GRAPH <urn:g> { <urn:a> <urn:age> 31 } }",
        ); // 4
        let q = QueryOptions::default();
        let snap = s.snapshot();
        // the values of a predicate over time, with the commit metadata
        let rows = select(
            snap.clone(),
            &format!(
                "{HIST} SELECT ?c ?op ?v ?who ?msg ?kind WHERE {{ SERVICE hist:changes {{ << :a :name ?v >> hist:op ?op ; hist:commit ?c ; hist:author ?who ; hist:message ?msg ; hist:kind ?kind }} }} ORDER BY ?c ?op"
            ),
            &q,
        );
        assert_eq!(
            rows,
            vec![
                "1 add Ann user:ann hello update",
                "2 add Anna - - update",
                "2 remove Ann - - update",
            ],
            "{persistent}"
        );
        // the same with hist:subject and hist:predicate, and a graph
        let rows = select(
            snap.clone(),
            &format!(
                "{HIST} SELECT ?c ?op ?v ?g WHERE {{ SERVICE hist:changes {{ [] hist:subject :a ; hist:predicate :age ; hist:object ?v ; hist:graph ?g ; hist:op ?op ; hist:commit ?c }} }} ORDER BY ?c ?op"
            ),
            &q,
        );
        assert_eq!(
            rows,
            vec![
                "3 add 30 <urn:g>",
                "4 add 31 <urn:g>",
                "4 remove 30 <urn:g>"
            ]
        );
        // the default graph only, removals only
        let rows = select(
            snap.clone(),
            &format!(
                "{HIST} SELECT ?s ?v WHERE {{ SERVICE hist:changes {{ << ?s ?p ?v >> hist:op \"remove\" ; hist:graph hist:defaultGraph }} }}"
            ),
            &q,
        );
        assert_eq!(rows, vec!["<urn:a> Ann"]);
        // which commit last changed each subject: aggregate over the changes
        let rows = select(
            snap.clone(),
            &format!(
                "{HIST} SELECT ?s (MAX(?c) AS ?last) WHERE {{ SERVICE hist:changes {{ << ?s ?p ?o >> hist:commit ?c }} }} GROUP BY ?s ORDER BY ?s"
            ),
            &q,
        );
        assert_eq!(rows, vec!["<urn:a> 4", "<urn:b> 1"]);
        // newest first with a limit, a commit range, a join with the current state
        let rows = select(
            snap.clone(),
            &format!(
                "{HIST} SELECT ?c WHERE {{ SERVICE hist:changes {{ << :a ?p ?o >> hist:commit ?c ; hist:order hist:descending ; hist:limit 1 }} }}"
            ),
            &q,
        );
        assert_eq!(rows, vec!["4"]);
        let rows = select(
            snap.clone(),
            &format!(
                "{HIST} SELECT ?v ?c WHERE {{ ?x :name \"Anna\" . SERVICE hist:changes {{ << ?x :name ?v >> hist:op \"add\" ; hist:commit ?c ; hist:from 2 ; hist:to 3 }} }}"
            ),
            &q,
        );
        assert_eq!(rows, vec!["Anna 2"]);
        // time bounds: every commit is at or before then
        let rows = select(
            snap.clone(),
            &format!(
                "{HIST} SELECT (COUNT(*) AS ?n) WHERE {{ SERVICE hist:changes {{ << ?s ?p ?o >> hist:to \"2999-01-01T00:00:00Z\"^^<http://www.w3.org/2001/XMLSchema#dateTime> }} }}"
            ),
            &q,
        );
        assert_eq!(rows, vec!["7"]);
        // the time output is an xsd:dateTime
        let rows = select(
            snap.clone(),
            &format!(
                "{HIST} SELECT ?ok WHERE {{ SERVICE hist:changes {{ << :b ?p ?o >> hist:time ?t }} BIND(datatype(?t) = <http://www.w3.org/2001/XMLSchema#dateTime> AS ?ok) }}"
            ),
            &q,
        );
        assert_eq!(rows, vec!["true"]);
        // a query of a past state sees the history up to it
        if persistent {
            let (past, _) = s
                .snapshot_at(&At::Commit(3), &HistoryOptions::default())
                .unwrap();
            let rows = select(
                past,
                &format!(
                    "{HIST} SELECT (MAX(?c) AS ?m) WHERE {{ SERVICE hist:changes {{ << ?s ?p ?o >> hist:commit ?c }} }}"
                ),
                &q,
            );
            assert_eq!(rows, vec!["3"]);
        }
        // a graph view hides the graph's history
        use sparkles_core::access::{GraphAccess, GraphRule, Graphs};
        let v = QueryOptions {
            graphs: Some(Arc::new(GraphAccess::graphs(
                Graphs::Only(GraphRule::new(["default"], &[])),
                Graphs::none(),
            ))),
            ..Default::default()
        };
        let rows = select(
            snap.clone(),
            &format!(
                "{HIST} SELECT (COUNT(*) AS ?n) WHERE {{ SERVICE hist:changes {{ << ?s ?p ?o >> hist:op ?op }} }}"
            ),
            &v,
        );
        assert_eq!(rows, vec!["4"]);
        // errors
        for bad in [
            "SERVICE hist:changes { << ?s ?p ?o >> hist:nope ?x }",
            "SERVICE hist:changes { << ?s ?p ?o >> hist:commit 3 }",
            "SERVICE hist:changes { << ?s ?p ?o >> hist:op \"maybe\" }",
            "SERVICE hist:changes { << ?s ?p ?o >> hist:from \"snapshot:v1\" }",
            "SERVICE hist:changes { << ?s ?p ?o >> hist:op ?a . << ?s ?p ?o >> hist:op ?b }",
        ] {
            let e = sparkles_core::sparql::query(
                snap.clone(),
                &format!("{HIST} SELECT * WHERE {{ {bad} }}"),
                &q,
            );
            assert!(e.is_err(), "{bad}");
        }
    }
}

#[test]
fn sparql_history_queries_take_bindings_from_their_group() {
    let s = Store::in_memory(opts());
    upd(
        &s,
        "INSERT DATA { <urn:a> <urn:name> \"Ann\" . <urn:b> <urn:name> \"Bo\" . <urn:c> <urn:name> \"Cy\" }",
    ); // 1
    upd(
        &s,
        "DELETE DATA { <urn:a> <urn:name> \"Ann\" } ; INSERT DATA { <urn:a> <urn:name> \"Anna\" }",
    ); // 2
    upd(&s, "INSERT DATA { <urn:a> a <urn:P> . <urn:b> a <urn:P> }"); // 3
    upd(
        &s,
        "INSERT DATA { GRAPH <urn:g> { <urn:b> <urn:name> \"Bob\" } }",
    ); // 4
    let q = QueryOptions::default();
    let snap = s.snapshot();
    let run = |body: &str| select(snap.clone(), &format!("{HIST} {body}"), &q);
    // the subjects come from the group: one lookup per subject
    assert_eq!(
        run(
            "SELECT ?s ?v ?c WHERE { ?s a :P . SERVICE hist:changes { << ?s :name ?v >> hist:op \"add\" ; hist:commit ?c } } ORDER BY ?s ?c ?v"
        ),
        vec![
            "<urn:a> Ann 1",
            "<urn:a> Anna 2",
            "<urn:b> Bo 1",
            "<urn:b> Bob 4"
        ]
    );
    // a predicate, an object and a graph from VALUES
    assert_eq!(
        run(
            "SELECT ?s ?c WHERE { VALUES (?p ?v) { (:name \"Bo\") (:name \"Anna\") } SERVICE hist:changes { << ?s ?p ?v >> hist:commit ?c } } ORDER BY ?s"
        ),
        vec!["<urn:a> 2", "<urn:b> 1"]
    );
    assert_eq!(
        run(
            "SELECT ?v WHERE { VALUES ?g { :g } SERVICE hist:changes { << ?s :name ?v >> hist:graph ?g } }"
        ),
        vec!["Bob"]
    );
    // the commit range from the group, per solution
    assert_eq!(
        run(
            "SELECT ?f ?v WHERE { VALUES ?f { 2 3 } SERVICE hist:changes { << :a :name ?v >> hist:op \"add\" ; hist:from ?f } } ORDER BY ?f"
        ),
        vec!["2 Anna"]
    );
    assert_eq!(
        run(
            "SELECT ?t (COUNT(*) AS ?n) WHERE { VALUES ?t { 1 4 } SERVICE hist:changes { << ?s ?p ?o >> hist:to ?t } } GROUP BY ?t ORDER BY ?t"
        ),
        vec!["1 3", "4 8"]
    );
    // the limit applies to each lookup
    assert_eq!(
        run(
            "SELECT ?s ?c WHERE { VALUES ?s { :a :b } SERVICE hist:changes { << ?s :name ?v >> hist:commit ?c ; hist:order hist:descending ; hist:limit 1 } } ORDER BY ?s"
        ),
        vec!["<urn:a> 2", "<urn:b> 4"]
    );
    // a variable the group may leave unbound is bound by the lookup
    assert_eq!(
        run(
            "SELECT ?s ?v WHERE { VALUES ?s { :c UNDEF } SERVICE hist:changes { << ?s :name ?v >> hist:op \"remove\" } } ORDER BY ?s"
        ),
        vec!["<urn:a> Ann"]
    );
    // a value that cannot match, and a variable the change disagrees with
    assert!(
        run("SELECT ?s WHERE { VALUES ?p { \"name\" } SERVICE hist:changes { << ?s ?p ?o >> } }")
            .is_empty()
    );
    assert_eq!(
        run(
            "SELECT ?c WHERE { VALUES (?s ?c) { (:a 2) } SERVICE hist:changes { << ?s :name ?v >> hist:commit ?c } }"
        ),
        vec!["2", "2"]
    );
    // a range variable the group does not bind is an error
    for bad in [
        "SELECT * WHERE { SERVICE hist:changes { << ?s ?p ?o >> hist:from ?f } }",
        "SELECT * WHERE { ?s a :P . SERVICE hist:changes { << ?s ?p ?o >> hist:to ?t } }",
        "SELECT * WHERE { VALUES ?f { \"soon\" } SERVICE hist:changes { << ?s ?p ?o >> hist:from ?f } }",
    ] {
        let e = sparkles_core::sparql::query(snap.clone(), &format!("{HIST} {bad}"), &q);
        assert!(e.is_err(), "{bad}");
    }
}

#[test]
fn diffs_read_the_change_log_where_states_are_gone() {
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(
        &dir.path().join("db"),
        StoreOptions {
            bulk_threshold: 20,
            ..opts()
        },
    )
    .unwrap();
    let mut states = churn(&s, 5, 120);
    // a bulk commit in the middle, then more
    let body: String = (0..40)
        .map(|i| format!("<urn:bulk{i}> <urn:p0> {i} .\n"))
        .collect();
    s.load(&[Source::from_bytes(
        body.into_bytes(),
        RdfFormat::Turtle,
        None,
    )])
    .unwrap();
    states.insert(s.head_commit().seq, live(&s));
    let more = churn(&s, 6, 60);
    states.extend(more);
    let head = s.head_commit().seq;
    let mut r = Rng(17);
    let mut via_log = 0;
    for _ in 0..60 {
        let a = r.below(head + 1);
        let b = r.below(head + 1);
        let d = s
            .diff(&At::Commit(a), &At::Commit(b), &Default::default())
            .unwrap_or_else(|e| panic!("{a}..{b}: {e}"));
        let (mut rem, mut add) = (BTreeSet::new(), BTreeSet::new());
        for (op, q) in d.iter() {
            match op {
                DiffOp::Add => add.insert(nquads_line(&q)),
                DiffOp::Remove => rem.insert(nquads_line(&q)),
            };
        }
        assert_eq!((rem, add), delta(&states[&a], &states[&b]), "{a}..{b}");
        if !kept(&s, a.min(b)) && a != b {
            via_log += 1;
            assert_eq!(d.method, sparkles_core::store::DiffMethod::Log, "{a}..{b}");
        }
    }
    assert!(via_log > 0, "some diffs start at a collected state");
}

#[test]
fn the_change_feed_reads_the_change_log_where_generations_are_gone() {
    use sparkles_core::access::{GraphAccess, GraphRule, Graphs};
    use sparkles_core::store::ChangesOptions;
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(
        &dir.path().join("db"),
        StoreOptions {
            bulk_threshold: 20,
            change_log_bulk_max_quads: 30,
            ..opts()
        },
    )
    .unwrap();
    let mut states = churn(&s, 11, 120);
    // a bulk commit too large to record, then more commits and compactions
    let body: String = (0..40)
        .map(|i| format!("<urn:bulk{i}> <urn:p0> {i} .\n"))
        .collect();
    s.load(&[Source::from_bytes(
        body.into_bytes(),
        RdfFormat::Turtle,
        None,
    )])
    .unwrap();
    let bulk = s.head_commit().seq;
    states.insert(bulk, live(&s));
    states.extend(churn(&s, 12, 60));
    s.compact().unwrap();
    upd(&s, "INSERT DATA { <urn:last> <urn:p0> 1 }");
    states.insert(s.head_commit().seq, live(&s));
    let head = s.head_commit().seq;
    assert!(!kept(&s, 1), "the first commits' generations are collected");
    // follow the feed from the start in pages of several sizes
    for size in [1, 7, 100] {
        let o = ChangesOptions {
            max_commits: size,
            ..Default::default()
        };
        let mut after = 0;
        while after < head {
            let p = s
                .changes(after, &o)
                .unwrap_or_else(|e| panic!("after {after}: {e}"));
            assert!(!p.commits.is_empty(), "after {after}");
            for c in &p.commits {
                let seq = c.commit.seq;
                assert_eq!(seq, after + 1, "commits are consecutive");
                after = seq;
                if !c.complete() {
                    // a bulk commit the log has only the counts of, its states gone
                    assert_eq!(seq, bulk);
                    continue;
                }
                let (mut rem, mut add) = (BTreeSet::new(), BTreeSet::new());
                for (op, q) in c.iter() {
                    match op {
                        DiffOp::Add => add.insert(nquads_line(&q)),
                        DiffOp::Remove => rem.insert(nquads_line(&q)),
                    };
                }
                assert_eq!(
                    (rem, add),
                    delta(&states[&(seq - 1)], &states[&seq]),
                    "commit {seq}"
                );
            }
        }
    }
    // a graph view lists the changes of its graphs only, and every commit
    let o = ChangesOptions {
        max_commits: 1000,
        graphs: Some(Arc::new(GraphAccess::graphs(
            Graphs::Only(GraphRule::new(["default"], &[])),
            Graphs::none(),
        ))),
        ..Default::default()
    };
    let p = s.changes(0, &o).unwrap();
    assert!(p.commits.len() > 1);
    assert_eq!(p.commits[0].commit.seq, 1);
    for c in &p.commits {
        assert!(c.iter().all(|(_, q)| q.graph_name.is_default_graph()));
    }
    // without the change log the commits are gone
    s.set_change_log_settings(ChangeLogSettings {
        enabled: Some(false),
        ..Default::default()
    })
    .unwrap();
    let e = s.changes(0, &ChangesOptions::default()).err().unwrap();
    assert!(matches!(e, Error::HistoryGone(_)), "{e}");
}

/// The commits of a graph's feed read page by page, each as (complete, removed, added),
/// and the cursor after each page.
type GraphFeed = BTreeMap<u64, Option<(BTreeSet<String>, BTreeSet<String>)>>;

fn graph_feed(
    s: &Store,
    graph: &oxrdf::GraphName,
    o: &sparkles_core::store::ChangesOptions,
) -> (GraphFeed, Vec<u64>) {
    let head = s.head_commit().seq;
    let (mut out, mut cursors, mut after) = (GraphFeed::new(), Vec::new(), 0);
    while after < head {
        let p = s
            .graph_changes(after, graph, o)
            .unwrap_or_else(|e| panic!("{graph} after {after}: {e}"));
        assert!(p.next() > after, "{graph}: the cursor stays at {after}");
        assert!(p.commits.len() <= o.max_commits);
        let mut last = after;
        for c in &p.commits {
            assert!(c.commit.seq > last && c.commit.seq <= p.next());
            last = c.commit.seq;
            if !c.complete() {
                out.insert(last, None);
                continue;
            }
            let (mut rem, mut add) = (BTreeSet::new(), BTreeSet::new());
            for (op, q) in c.iter() {
                assert_eq!(&q.graph_name, graph);
                match op {
                    DiffOp::Add => add.insert(nquads_line(&q)),
                    DiffOp::Remove => rem.insert(nquads_line(&q)),
                };
            }
            assert_eq!(
                (c.removed, c.added),
                (rem.len() as u64, add.len() as u64),
                "commit {last}"
            );
            assert!(!c.counts_whole_commit());
            out.insert(last, Some((rem, add)));
        }
        after = p.next();
        cursors.push(after);
    }
    assert!(s.graph_changes(head, graph, o).unwrap().commits.is_empty());
    (out, cursors)
}

/// The changes of every commit in one graph, from the full feed.
fn filtered_feed(s: &Store, graph: &oxrdf::GraphName) -> GraphFeed {
    let (mut out, mut after) = (GraphFeed::new(), 0);
    let head = s.head_commit().seq;
    while after < head {
        let p = s.changes(after, &Default::default()).unwrap();
        for c in &p.commits {
            let (mut rem, mut add) = (BTreeSet::new(), BTreeSet::new());
            for (op, q) in c.iter().filter(|(_, q)| &q.graph_name == graph) {
                match op {
                    DiffOp::Add => add.insert(nquads_line(&q)),
                    DiffOp::Remove => rem.insert(nquads_line(&q)),
                };
            }
            if !c.complete() {
                out.insert(c.commit.seq, None);
            } else if !(rem.is_empty() && add.is_empty()) {
                out.insert(c.commit.seq, Some((rem, add)));
            }
        }
        after = p.next();
    }
    out
}

#[test]
fn a_graph_feed_is_the_full_feed_filtered() {
    use sparkles_core::store::ChangesOptions;
    let named = |g: &str| oxrdf::GraphName::from(oxrdf::NamedNode::new_unchecked(g));
    for change_log in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let s = Store::open(
            &dir.path().join("db"),
            StoreOptions {
                change_log,
                // the bulk commit is a summary where there is a log
                bulk_threshold: 10,
                history_max_generations: 1000,
                change_log_bulk_max_quads: 30,
                ..opts()
            },
        )
        .unwrap();
        if !change_log {
            // the generations have to hold every commit
            s.set_retention(sparkles_core::history::Retention {
                keep_commits: Some(10_000),
                ..Default::default()
            })
            .unwrap();
        }
        churn(&s, 21, 90);
        let body: String = (0..40)
            .map(|i| format!("<urn:bulk{i}> <urn:p0> {i} .\n"))
            .collect();
        s.load(&[Source::from_bytes(
            body.into_bytes(),
            RdfFormat::Turtle,
            None,
        )])
        .unwrap();
        let bulk = s.head_commit().seq;
        churn(&s, 22, 40);
        s.compact().unwrap();
        // the last commits are read from the live generation
        upd(
            &s,
            "INSERT DATA { GRAPH <urn:g1> { <urn:last> <urn:p0> 1 } }",
        );
        upd(&s, "INSERT DATA { <urn:last> <urn:p0> 1 }");
        let mut touched = 0;
        for graph in [
            oxrdf::GraphName::DefaultGraph,
            named("urn:g1"),
            named("urn:g2"),
            named("urn:absent"),
        ] {
            let want = filtered_feed(&s, &graph);
            for max_commits in [1, 7, 1000] {
                let o = ChangesOptions {
                    max_commits,
                    ..Default::default()
                };
                let (got, _) = graph_feed(&s, &graph, &o);
                assert_eq!(got, want, "{graph} log {change_log} pages of {max_commits}");
            }
            if change_log {
                // its counts are all the log has, so it is listed for every graph
                assert_eq!(want.get(&bulk), Some(&None), "{graph}");
            }
            touched += want.values().flatten().count();
        }
        assert!(touched > 40, "{touched}");
    }
}

#[test]
fn a_graph_feed_counts_its_own_graph_against_the_limits() {
    use sparkles_core::store::ChangesOptions;
    let s = Store::in_memory(opts());
    let g = oxrdf::GraphName::from(oxrdf::NamedNode::new_unchecked("urn:g"));
    // commit 1 changes one quad of the graph and many of another
    upd(
        &s,
        "INSERT DATA { GRAPH <urn:g> { <urn:a> <urn:p> 1 } GRAPH <urn:h> { \
         <urn:a> <urn:p> 1, 2, 3, 4, 5, 6 } }",
    );
    upd(&s, "INSERT DATA { GRAPH <urn:h> { <urn:b> <urn:p> 1 } }");
    upd(
        &s,
        "INSERT DATA { GRAPH <urn:g> { <urn:c> <urn:p> 1, 2, 3 } }",
    );
    let o = ChangesOptions {
        max_quads: 2,
        ..Default::default()
    };
    let p = s.graph_changes(0, &g, &o).unwrap();
    let seen: Vec<_> = p
        .commits
        .iter()
        .map(|c| (c.commit.seq, c.complete(), c.added, c.counts_whole_commit()))
        .collect();
    // a commit past the limit keeps the counts of the graph
    assert_eq!(seen, [(1, true, 1, false), (3, false, 3, false)]);
    assert_eq!(p.next(), 3);
    // a page cut before a commit goes on with it
    let mut p = s.graph_changes(0, &g, &Default::default()).unwrap();
    p.truncate(1);
    assert_eq!((p.commits.len(), p.next()), (1, 2));
    assert!(matches!(
        s.graph_changes(9, &g, &o),
        Err(sparkles_core::Error::NotFound(_))
    ));
}

/// A graph that the caller may not read answers as one that does not exist, also where
/// the log has only the counts of a commit.
#[test]
fn a_graph_feed_hides_that_a_graph_exists() {
    use sparkles_core::access::{GraphAccess, GraphRule, Graphs};
    use sparkles_core::store::ChangesOptions;
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(
        &dir.path().join("db"),
        StoreOptions {
            bulk_threshold: 10,
            change_log_bulk_max_quads: 30,
            ..opts()
        },
    )
    .unwrap();
    churn(&s, 31, 60);
    let body: String = (0..40)
        .map(|i| format!("<urn:bulk{i}> <urn:p0> \"{i}\" <urn:g2> .\n"))
        .collect();
    s.load(&[Source::from_bytes(
        body.into_bytes(),
        RdfFormat::NQuads,
        None,
    )])
    .unwrap();
    churn(&s, 32, 30);
    s.compact().unwrap();
    upd(&s, "INSERT DATA { <urn:last> <urn:p0> 1 }");
    let named = |g: &str| oxrdf::GraphName::from(oxrdf::NamedNode::new_unchecked(g));
    let view = Arc::new(GraphAccess::graphs(
        Graphs::Only(GraphRule::new(["urn:g1"], &[])),
        Graphs::none(),
    ));
    for max_commits in [1, 5, 1000] {
        let o = ChangesOptions {
            max_commits,
            graphs: Some(view.clone()),
            ..Default::default()
        };
        let hidden = graph_feed(&s, &named("urn:g2"), &o);
        assert_eq!(hidden, graph_feed(&s, &named("urn:absent"), &o));
        assert!(hidden.0.values().all(Option::is_none), "{hidden:?}");
        // the readable graph is whole
        let all = ChangesOptions {
            max_commits,
            ..Default::default()
        };
        assert_eq!(
            graph_feed(&s, &named("urn:g1"), &o),
            graph_feed(&s, &named("urn:g1"), &all)
        );
        assert_ne!(
            graph_feed(&s, &named("urn:g2"), &all),
            graph_feed(&s, &named("urn:absent"), &all)
        );
    }
}

#[test]
fn a_log_ahead_of_the_data_starts_again() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("db");
    let old = dir.path().join("old");
    let s = Store::open(&root, opts()).unwrap();
    for i in 0..5 {
        upd(&s, &format!("INSERT DATA {{ <urn:s{i}> <urn:p> {i} }}"));
    }
    s.flush_change_log().unwrap();
    copy_dir(&root, &old);
    for i in 5..10 {
        upd(&s, &format!("INSERT DATA {{ <urn:s{i}> <urn:p> {i} }}"));
    }
    s.flush_change_log().unwrap();
    // the newer log next to the older data, as a hand-made copy would leave it
    std::fs::remove_dir_all(old.join("changes")).unwrap();
    copy_dir(&root.join("changes"), &old.join("changes"));
    let o = Store::open(&old, opts()).unwrap();
    assert_eq!(o.head_commit().seq, 5);
    let r = o.history_changes(&HistoryQuery::default()).unwrap();
    let seqs: Vec<u64> = r.changes.iter().map(|c| c.commit.seq).collect();
    assert_eq!(seqs, vec![1, 2, 3, 4, 5]);
    // and new commits are recorded
    upd(&o, "INSERT DATA { <urn:new> <urn:p> 1 }");
    let r = o.history_changes(&HistoryQuery::default()).unwrap();
    assert_eq!(
        r.changes.last().unwrap().quad.subject.to_string(),
        "<urn:new>"
    );
    assert_eq!(r.changes.last().unwrap().commit.seq, 6);
}

/// The lines of the state at `seq`.
fn state_at(s: &Store, seq: u64) -> sparkles_core::Result<BTreeSet<String>> {
    let (snap, r) = s.snapshot_at(&At::Commit(seq), &HistoryOptions::default())?;
    assert_eq!((r.commit.seq, snap.commit), (seq, seq));
    // what the state counts and scans agree
    let lines = lines(&snap);
    assert_eq!(snap.len(), lines.len() as u64, "commit {seq}");
    Ok(lines)
}

/// Whether `seq` lies in one of `ranges`.
fn within(ranges: &[(u64, u64)], seq: u64) -> bool {
    ranges.iter().any(|&(a, b)| a <= seq && seq <= b)
}

#[test]
fn expired_states_are_reconstructed_from_the_log() {
    for persistent in [true, false] {
        for seed in [3, 11, 42] {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path().join("db");
            let s = match persistent {
                true => Store::open(&root, opts()).unwrap(),
                false => Store::in_memory(opts()),
            };
            let states = churn(&s, seed, 200);
            if persistent {
                s.compact().unwrap();
            }
            let check = |s: &Store| {
                let kept = s.history().reconstructable;
                let from_log = s.reconstructable_from_log().unwrap();
                assert!(!from_log.is_empty());
                let mut rebuilt = 0;
                for (&seq, want) in &states {
                    assert_ne!(
                        within(&kept, seq),
                        within(&from_log, seq),
                        "commit {seq} is in one of {kept:?} and {from_log:?}"
                    );
                    assert_eq!(&state_at(s, seq).unwrap(), want, "commit {seq}");
                    rebuilt += u64::from(within(&from_log, seq));
                }
                assert!(rebuilt > 100, "{rebuilt}");
            };
            check(&s);
            if persistent {
                // from the files alone
                drop(s);
                check(&Store::open(&root, opts()).unwrap());
            }
        }
    }
}

#[test]
fn a_reconstructed_state_answers_queries_through_a_view() {
    use sparkles_core::access::{GraphAccess, GraphRule, Graphs};
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(&dir.path().join("db"), opts()).unwrap();
    upd(
        &s,
        "INSERT DATA { <urn:a> <urn:name> \"Ann\" . GRAPH <urn:secret> { <urn:a> <urn:pay> \"ten\" } \
         <urn:r> <http://www.w3.org/1999/02/22-rdf-syntax-ns#reifies> <<( <urn:a> <urn:name> \"Ann\" )>> }",
    );
    // the terms leave the store, and a compaction leaves their entries behind
    upd(&s, "DROP ALL");
    upd(&s, "INSERT DATA { <urn:z> <urn:name> \"Zed\" }");
    s.compact().unwrap();
    assert_eq!(s.reconstructable_from_log().unwrap(), [(0, 2)]);
    let (snap, _) = s
        .snapshot_at(&At::Commit(1), &HistoryOptions::default())
        .unwrap();
    let all = "SELECT ?s ?o WHERE { { ?s <urn:name>|<urn:pay> ?o } UNION { GRAPH ?g { ?s <urn:name>|<urn:pay> ?o } } }";
    assert_eq!(select(snap.clone(), all, &QueryOptions::default()).len(), 2);
    let reified = "SELECT ?r WHERE { ?r <http://www.w3.org/1999/02/22-rdf-syntax-ns#reifies> <<( <urn:a> <urn:name> ?n )>> }";
    assert_eq!(
        select(snap.clone(), reified, &QueryOptions::default()).len(),
        1
    );
    // the caller's view applies to the reconstructed state as to any other
    let view = GraphAccess::graphs(
        Graphs::Only(GraphRule::new(["default"], &[])),
        Graphs::none(),
    );
    let o = QueryOptions {
        graphs: Some(Arc::new(view)),
        ..Default::default()
    };
    let got = select(snap, all, &o);
    assert_eq!(got.len(), 1, "{got:?}");
    assert!(!got[0].contains("ten"), "{got:?}");
    // nothing reached the live state
    assert_eq!(live(&s).len(), 1);
}

#[test]
fn a_hole_in_the_log_ends_reconstruction() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("db");
    let s = Store::open(&root, opts()).unwrap();
    let set = |on: bool| {
        s.set_change_log_settings(ChangeLogSettings {
            enabled: Some(on),
            ..Default::default()
        })
        .unwrap();
    };
    for i in 1..=3 {
        upd(&s, &format!("INSERT DATA {{ <urn:s{i}> <urn:p> {i} }}"));
    }
    set(false);
    upd(&s, "INSERT DATA { <urn:s4> <urn:p> 4 }");
    set(true);
    for i in 5..=7 {
        upd(&s, &format!("INSERT DATA {{ <urn:s{i}> <urn:p> {i} }}"));
    }
    s.compact().unwrap();
    assert_eq!(s.history().reconstructable, [(7, 7)]);
    assert_eq!(s.reconstructable_from_log().unwrap(), [(4, 6)]);
    assert_eq!(state_at(&s, 4).unwrap().len(), 4);
    let Err(Error::HistoryGone(g)) = state_at(&s, 3) else {
        panic!("commit 4 is not recorded")
    };
    assert!(
        g.message
            .contains("the change log does not record commit 4 "),
        "{}",
        g.message
    );
    assert_eq!(g.reconstructable, [(7, 7)]);
    // a pin holds a generation, which no expired commit has
    assert!(matches!(
        s.create_snapshot("late", &At::Commit(5), None),
        Err(Error::HistoryGone(_))
    ));
    // without the log nothing is rebuilt, cached or not
    state_at(&s, 5).unwrap();
    set(false);
    assert!(s.reconstructable_from_log().unwrap().is_empty());
    assert!(matches!(state_at(&s, 5), Err(Error::HistoryGone(_))));
}

#[test]
fn a_bulk_commit_the_log_summarizes_ends_reconstruction() {
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(
        &dir.path().join("db"),
        StoreOptions {
            bulk_threshold: 1,
            change_log_bulk_max_quads: 50,
            ..opts()
        },
    )
    .unwrap();
    let nt = |n: usize, off: usize| {
        let s: String = (off..off + n)
            .map(|i| format!("<urn:s{i}> <urn:p> {i} .\n"))
            .collect();
        Source::from_bytes(s.into_bytes(), RdfFormat::Turtle, None)
    };
    s.load(&[nt(20, 0)]).unwrap();
    s.load(&[nt(60, 20)]).unwrap();
    upd(&s, "INSERT DATA { <urn:x> <urn:p> 1 }");
    s.compact().unwrap();
    assert_eq!(s.reconstructable_from_log().unwrap(), [(2, 2)]);
    assert_eq!(state_at(&s, 2).unwrap().len(), 80);
    let Err(Error::HistoryGone(g)) = state_at(&s, 1) else {
        panic!("commit 2 is a summary")
    };
    assert!(
        g.message.contains("commit 2 (a bulk commit"),
        "{}",
        g.message
    );
}

#[test]
fn reconstruction_stays_within_its_budget_and_controls() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("db");
    let s = Store::open(&root, opts()).unwrap();
    for i in 0..50 {
        let quads: String = (0..20)
            .map(|j| format!("<urn:s{i}> <urn:p{j}> \"value {i} {j}\" . "))
            .collect();
        upd(&s, &format!("INSERT DATA {{ {quads} }}"));
    }
    upd(&s, "DROP ALL");
    s.compact().unwrap();
    // the state is kept in the history cache
    let before = s.history();
    state_at(&s, 50).unwrap();
    let built = s.history();
    assert_eq!(built.materializations, before.materializations + 1);
    assert_eq!(built.cache_entries, 1);
    assert!(built.cache_bytes > 0);
    state_at(&s, 50).unwrap();
    let again = s.history();
    assert_eq!(again.materializations, built.materializations);
    assert!(again.hits > built.hits);
    // a request's own memory limit holds
    let e = s
        .snapshot_at_limited(&At::Commit(49), &HistoryOptions::default(), 64 << 10)
        .map(|_| ())
        .unwrap_err();
    assert!(matches!(e, Error::BudgetExceeded(_)), "{e}");
    let (snap, _, bytes) = s
        .snapshot_at_limited_bytes(&At::Commit(49), &HistoryOptions::default(), 64 << 20)
        .unwrap();
    assert_eq!(snap.len(), 980);
    assert!(bytes > 0);
    // so do a cancellation and a deadline
    let cancelled = HistoryOptions {
        cancel: Some(Arc::new(std::sync::atomic::AtomicBool::new(true))),
        ..Default::default()
    };
    assert!(matches!(
        s.snapshot_at(&At::Commit(48), &cancelled),
        Err(Error::Cancelled)
    ));
    let late = HistoryOptions {
        deadline: Some(std::time::Instant::now()),
        ..Default::default()
    };
    assert!(matches!(
        s.snapshot_at(&At::Commit(48), &late),
        Err(Error::Timeout)
    ));
    // and the size of the history cache
    drop(s);
    let s = Store::open(
        &root,
        StoreOptions {
            history_cache_bytes: 16 << 10,
            ..opts()
        },
    )
    .unwrap();
    let e = state_at(&s, 50).unwrap_err();
    assert!(matches!(e, Error::BudgetExceeded(_)), "{e}");
}

type Period = (String, Option<u64>, Option<u64>, bool, bool);

fn periods(s: &Store, q: &HistoryQuery) -> Vec<Period> {
    let r = s.history_periods(q).unwrap();
    let mut v: Vec<Period> = r
        .periods
        .iter()
        .map(|p| {
            (
                nquads_line(&p.quad),
                p.from,
                p.to,
                p.from_unknown,
                p.to_unknown,
            )
        })
        .collect();
    v.sort();
    v
}

/// The periods of every quad, from the states themselves.
fn periods_of(states: &BTreeMap<u64, BTreeSet<String>>, head: u64) -> Vec<Period> {
    let mut open: BTreeMap<&String, u64> = BTreeMap::new();
    let mut out = Vec::new();
    for (&seq, state) in states {
        open.retain(|q, from| {
            let holds = state.contains(*q);
            if !holds {
                out.push(((*q).clone(), Some(*from), Some(seq - 1), false, false));
            }
            holds
        });
        for q in state {
            open.entry(q).or_insert(seq);
        }
    }
    assert_eq!(states.last_key_value().unwrap().0, &head);
    out.extend(
        open.into_iter()
            .map(|(q, from)| (q.clone(), Some(from), None, false, false)),
    );
    out.sort();
    out
}

#[test]
fn periods_agree_with_the_states_they_cover() {
    for (persistent, seed) in [(true, 5), (true, 23), (false, 8)] {
        let dir = tempfile::tempdir().unwrap();
        let s = match persistent {
            true => Store::open(&dir.path().join("db"), opts()).unwrap(),
            false => Store::in_memory(opts()),
        };
        let states = churn(&s, seed, 200);
        let head = s.head_commit().seq;
        let all = periods_of(&states, head);
        assert!(all.iter().any(|p| p.2.is_some()) && all.iter().any(|p| p.2.is_none()));
        assert_eq!(periods(&s, &HistoryQuery::default()), all);
        // a window keeps the periods that overlap it, whole
        let (from, to) = (head / 3, head / 2);
        let q = HistoryQuery {
            from: Some(HistoryBound::Commit(from)),
            to: Some(HistoryBound::Commit(to)),
            ..Default::default()
        };
        let want: Vec<Period> = all
            .iter()
            .filter(|p| p.1.unwrap() <= to && p.2.is_none_or(|e| e >= from))
            .cloned()
            .collect();
        assert_eq!(periods(&s, &q), want);
        // each constant narrows the answer to its quads
        let quads = s.history_periods(&HistoryQuery::default()).unwrap().periods;
        for p in quads.iter().step_by(quads.len() / 12 + 1) {
            let one = HistoryQuery {
                subjects: vec![p.quad.subject.clone().into()],
                predicates: vec![p.quad.predicate.clone()],
                objects: vec![p.quad.object.clone()],
                graphs: vec![p.quad.graph_name.clone()],
                ..Default::default()
            };
            let line = nquads_line(&p.quad);
            let want: Vec<Period> = all.iter().filter(|a| a.0 == line).cloned().collect();
            assert_eq!(periods(&s, &one), want);
            for (n, part) in [
                HistoryQuery {
                    subjects: one.subjects.clone(),
                    ..Default::default()
                },
                HistoryQuery {
                    predicates: one.predicates.clone(),
                    objects: one.objects.clone(),
                    ..Default::default()
                },
                HistoryQuery {
                    objects: one.objects.clone(),
                    ..Default::default()
                },
                HistoryQuery {
                    graphs: one.graphs.clone(),
                    ..Default::default()
                },
                HistoryQuery {
                    subjects: one.subjects.clone(),
                    objects: one.objects.clone(),
                    ..Default::default()
                },
            ]
            .into_iter()
            .enumerate()
            {
                let want = quads
                    .iter()
                    .filter(|a| {
                        let s: Term = a.quad.subject.clone().into();
                        (part.subjects.is_empty() || part.subjects.contains(&s))
                            && (part.predicates.is_empty()
                                || part.predicates.contains(&a.quad.predicate))
                            && (part.objects.is_empty() || part.objects.contains(&a.quad.object))
                            && (part.graphs.is_empty() || part.graphs.contains(&a.quad.graph_name))
                    })
                    .count();
                assert_eq!(periods(&s, &part).len(), want, "pattern {n}");
            }
        }
    }
}

#[test]
fn periods_have_unknown_bounds_at_unrecorded_commits() {
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(
        &dir.path().join("db"),
        StoreOptions {
            bulk_threshold: 10,
            change_log_bulk_max_quads: 30,
            ..opts()
        },
    )
    .unwrap();
    let set = |on: bool| {
        s.set_change_log_settings(ChangeLogSettings {
            enabled: Some(on),
            ..Default::default()
        })
        .unwrap();
    };
    set(false);
    upd(&s, "INSERT DATA { <urn:old> <urn:p> 1 }");
    set(true);
    upd(
        &s,
        "INSERT DATA { <urn:kept> <urn:p> 1 . <urn:cut> <urn:p> 1 }",
    );
    // a bulk commit too large to record, which removes `cut` among others
    let body: String = (0..40)
        .map(|i| format!("<urn:filler> <urn:p> {i} .\n"))
        .chain(["old", "kept"].map(|n| format!("<urn:{n}> <urn:p> 1 .\n")))
        .collect();
    s.replace(
        ReplaceTarget::Default,
        &[Source::from_bytes(
            body.into_bytes(),
            RdfFormat::Turtle,
            None,
        )],
    )
    .unwrap();
    upd(&s, "INSERT DATA { <urn:new> <urn:p> 1 }");
    let line =
        |n: &str| format!("<urn:{n}> <urn:p> \"1\"^^<http://www.w3.org/2001/XMLSchema#integer> .");
    let got: Vec<Period> = periods(&s, &HistoryQuery::default())
        .into_iter()
        .filter(|p| !p.0.contains("urn:filler"))
        .map(|mut p| {
            p.0 = p.0.trim_end().to_string();
            p
        })
        .collect();
    assert_eq!(
        got,
        vec![
            (line("cut"), Some(2), None, false, true),
            (line("kept"), None, None, true, false),
            (line("kept"), Some(2), None, false, true),
            (line("new"), Some(4), None, false, false),
            (line("old"), None, None, true, false),
        ]
    );
    let r = s.history_periods(&HistoryQuery::default()).unwrap();
    assert_eq!(
        r.unrecorded
            .iter()
            .map(|u| (u.from, u.to))
            .collect::<Vec<_>>(),
        [(1, 1), (3, 3)]
    );
    // the limit says that it cut the list
    let r = s
        .history_periods(&HistoryQuery {
            limit: 2,
            ..Default::default()
        })
        .unwrap();
    assert!(r.truncated && r.periods.len() == 2);
    // a change's operation and order have no meaning for a period
    for q in [
        HistoryQuery {
            op: Some(DiffOp::Add),
            ..Default::default()
        },
        HistoryQuery {
            descending: true,
            ..Default::default()
        },
    ] {
        assert!(matches!(s.history_periods(&q), Err(Error::Invalid(_))));
    }
    set(false);
    assert!(matches!(
        s.history_periods(&HistoryQuery::default()),
        Err(Error::HistoryUnsupported(_))
    ));
}

#[test]
fn periods_keep_to_the_callers_view_and_budget() {
    use sparkles_core::access::{GraphAccess, GraphRule, Graphs};
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("db");
    let s = Store::open(&root, opts()).unwrap();
    upd(
        &s,
        "INSERT DATA { GRAPH <urn:open> { <urn:a> <urn:p> 1 } GRAPH <urn:secret> { <urn:a> <urn:p> 2 } }",
    );
    upd(
        &s,
        "DELETE DATA { GRAPH <urn:secret> { <urn:a> <urn:p> 2 } }",
    );
    upd(
        &s,
        "INSERT DATA { GRAPH <urn:secret> { <urn:a> <urn:p> 3 } }",
    );
    let q = HistoryQuery {
        access: Some(Arc::new(GraphAccess::graphs(
            Graphs::Only(GraphRule::new(["urn:open"], &[])),
            Graphs::none(),
        ))),
        ..Default::default()
    };
    let got = periods(&s, &q);
    assert_eq!(got.len(), 1, "{got:?}");
    assert!(got[0].0.contains("urn:open"));
    // naming the hidden graph tells nothing apart from an absent one
    for g in ["urn:secret", "urn:absent"] {
        let named = HistoryQuery {
            graphs: vec![NamedNode::new(g).unwrap().into()],
            ..q.clone()
        };
        let r = s.history_periods(&named).unwrap();
        assert!(r.periods.is_empty() && !r.truncated && r.unrecorded.is_empty());
    }
    for i in 0..40 {
        upd(
            &s,
            &format!("INSERT DATA {{ <urn:s{i}> <urn:p> \"a value {i}\" }}"),
        );
    }
    drop(s);
    let s = Store::open(
        &root,
        StoreOptions {
            history_cache_bytes: 4 << 10,
            ..opts()
        },
    )
    .unwrap();
    assert!(matches!(
        s.history_periods(&HistoryQuery::default()),
        Err(Error::BudgetExceeded(_))
    ));
}

#[test]
fn sparql_reads_periods() {
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(&dir.path().join("db"), opts()).unwrap();
    for u in [
        "INSERT DATA { <urn:a> <urn:name> \"Ann\" . <urn:b> <urn:name> \"Bo\" }",
        "DELETE DATA { <urn:a> <urn:name> \"Ann\" } ; INSERT DATA { <urn:a> <urn:name> \"Anna\" }",
        "INSERT DATA { GRAPH <urn:g> { <urn:a> <urn:name> \"Ann\" } }",
    ] {
        upd(&s, u);
    }
    const P: &str = "PREFIX hist: <urn:x-sparkles:history#> ";
    let run = |snap: Arc<sparkles_core::store::Snapshot>, q: &str| {
        let mut v = select(snap, &format!("{P}{q}"), &QueryOptions::default());
        v.sort();
        v
    };
    let live = || s.snapshot();
    let names = "SELECT ?n ?f ?t ?fu ?tu ?g { SERVICE hist:periods { << <urn:a> <urn:name> ?n >> \
                 hist:from ?f ; hist:to ?t ; hist:fromUnknown ?fu ; hist:toUnknown ?tu ; hist:graph ?g } }";
    let got = run(live(), names);
    assert_eq!(got.len(), 3, "{got:#?}");
    // read at an earlier commit, the period was still open
    let (past, _) = s
        .snapshot_at(&At::Commit(1), &HistoryOptions::default())
        .unwrap();
    let then = "SELECT ?n { SERVICE hist:periods { << <urn:a> <urn:name> ?n >> hist:from ?f ; hist:to ?t } \
                FILTER(!BOUND(?t)) }";
    let got = run(past, then);
    assert_eq!(got.len(), 1, "{got:?}");
    assert!(
        got[0].contains("Ann") && !got[0].contains("Anna"),
        "{got:?}"
    );
    // joined with the group: once per binding, and without a match for a graph of its own
    let joined = "SELECT ?x ?n ?f { VALUES ?x { <urn:b> <urn:none> } \
                  SERVICE hist:periods { << ?x <urn:name> ?n >> hist:from ?f } }";
    assert_eq!(run(live(), joined).len(), 1);
    let filtered = "SELECT ?s { SERVICE hist:periods { [] hist:subject ?s ; hist:predicate <urn:name> ; \
                    hist:graph <urn:g> ; hist:from ?f } FILTER(?f = 3) }";
    assert_eq!(run(live(), filtered).len(), 1);
    let limited = "SELECT ?s { SERVICE hist:periods { << ?s ?p ?o >> hist:limit 2 } }";
    assert_eq!(run(live(), limited).len(), 2);
    let defaults =
        "SELECT ?s { SERVICE hist:periods { << ?s ?p ?o >> hist:graph hist:defaultGraph } }";
    assert_eq!(run(live(), defaults).len(), 3);
    for (block, why) in [
        ("<< ?s ?p ?o >> hist:op ?x", "hist:op describes one change"),
        ("<< ?s ?p ?o >> hist:order hist:descending", "hist:order"),
        ("<< ?s ?p ?o >> hist:from 3", "must be a variable"),
        ("<< ?s ?p ?o >> hist:nope ?x", "unknown property"),
    ] {
        let e = sparkles_core::sparql::query(
            live(),
            &format!("{P}SELECT * {{ SERVICE hist:periods {{ {block} }} }}"),
            &QueryOptions::default(),
        )
        .map(|_| ())
        .unwrap_err()
        .to_string();
        assert!(e.contains("hist:periods: ") && e.contains(why), "{e}");
    }
}

/// The directory benchmarks write to: `SPARKLES_BENCH_DIR`, or a temporary directory
/// (which may be in memory, where syncs cost nothing).
fn bench_dir() -> tempfile::TempDir {
    match std::env::var("SPARKLES_BENCH_DIR") {
        Ok(d) => {
            std::fs::create_dir_all(&d).unwrap();
            tempfile::tempdir_in(d).unwrap()
        }
        Err(_) => tempfile::tempdir().unwrap(),
    }
}

fn percentile(v: &mut [f64], p: f64) -> f64 {
    v.sort_by(|a, b| a.partial_cmp(b).unwrap());
    v[((v.len() - 1) as f64 * p).round() as usize]
}

/// Single-triple commit latency with the change log on and off, interleaved, plus the
/// log's disk use, its write throughput and its recovery at open. Run with
/// `cargo test --release -p sparkles-core --test history_log commit_latency -- --ignored
/// --nocapture`, with `SPARKLES_BENCH_DIR` on a real disk.
#[test]
#[ignore]
fn commit_latency_with_and_without_the_change_log() {
    let commits: usize = std::env::var("COMMITS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(2000);
    let rounds = 6;
    let dir = bench_dir();
    let base = || -> Source {
        // a base of 10,000 quads, so commits intern into a real vocabulary
        let b: String = (0..10_000)
            .map(|i| {
                format!(
                    "<http://example.org/s{i}> <http://example.org/p{}> \"value {i}\" .\n",
                    i % 20
                )
            })
            .collect();
        Source::from_bytes(b.into_bytes(), RdfFormat::NTriples, None)
    };
    let edit = |i: usize, tag: &str| {
        format!(
            "INSERT DATA {{ <http://example.org/s{}> <http://example.org/updated> \"edit {i} of {tag}\" }}",
            i % 10_000
        )
    };
    // latency alone, the two settings interleaved so that drift on a shared machine hits
    // both alike
    let mut lat: BTreeMap<bool, Vec<f64>> = BTreeMap::new();
    for round in 0..rounds {
        let order = if round % 2 == 0 {
            [true, false]
        } else {
            [false, true]
        };
        for on in order {
            let root = dir.path().join(format!("r{round}-{on}"));
            let s = Store::open(
                &root,
                StoreOptions {
                    change_log: on,
                    ..Default::default()
                },
            )
            .unwrap();
            s.load(&[base()]).unwrap();
            s.flush_change_log().unwrap();
            let mut v = Vec::with_capacity(commits);
            for i in 0..commits {
                let u = edit(i, &format!("round {round}"));
                let t = std::time::Instant::now();
                update(&s, &u, &QueryOptions::default()).unwrap();
                v.push(t.elapsed().as_secs_f64() * 1e3);
            }
            let mean = v.iter().sum::<f64>() / v.len() as f64;
            let max = v.iter().cloned().fold(0.0, f64::max);
            println!(
                "round {round}, change log {}: mean {mean:.3} ms, p50 {:.3} ms, max {max:.1} ms",
                if on { "on " } else { "off" },
                percentile(&mut v.clone(), 0.5)
            );
            lat.entry(on).or_default().extend(v);
            drop(s);
            let _ = std::fs::remove_dir_all(&root);
        }
    }
    for (on, v) in &mut lat {
        let mean = v.iter().sum::<f64>() / v.len() as f64;
        println!(
            "change log {}: {} commits, mean {mean:.3} ms, p50 {:.3} ms, p90 {:.3} ms, p99 {:.3} ms",
            if *on { "on " } else { "off" },
            v.len(),
            percentile(v, 0.5),
            percentile(v, 0.9),
            percentile(v, 0.99),
        );
    }
    // disk per commit, write throughput and recovery, on a store of its own
    let root = dir.path().join("extras");
    let s = Store::open(&root, StoreOptions::default()).unwrap();
    s.load(&[base()]).unwrap();
    s.flush_change_log().unwrap();
    let bytes0 = s.change_log_status().unwrap().bytes;
    let wal0 = s.wal_bytes();
    for i in 0..commits {
        update(&s, &edit(i, "size"), &QueryOptions::default()).unwrap();
    }
    s.flush_change_log().unwrap();
    let (bytes, wal) = (
        s.change_log_status().unwrap().bytes - bytes0,
        s.wal_bytes() - wal0,
    );
    println!(
        "{commits} single-triple commits: change log +{bytes} bytes ({:.0} per commit), write-ahead log +{wal} bytes ({:.0} per commit)",
        bytes as f64 / commits as f64,
        wal as f64 / commits as f64
    );
    // write throughput: queue the commits, then write them in one go
    s.change_log().unwrap().set_background(false);
    for i in 0..commits {
        update(&s, &edit(i, "queue"), &QueryOptions::default()).unwrap();
    }
    let t = std::time::Instant::now();
    s.flush_change_log().unwrap();
    let w = t.elapsed().as_secs_f64() * 1e3;
    // recovery: queued commits lost in a crash come back from the WAL
    for i in 0..commits {
        update(&s, &edit(i, "crash"), &QueryOptions::default()).unwrap();
    }
    let crash = dir.path().join("crash");
    copy_dir(&root, &crash);
    let t = std::time::Instant::now();
    let c = Store::open(&crash, StoreOptions::default()).unwrap();
    let open_ms = t.elapsed().as_secs_f64() * 1e3;
    assert_eq!(
        c.change_log_status().unwrap().last,
        Some(c.head_commit().seq)
    );
    drop(c);
    let t = std::time::Instant::now();
    drop(Store::open(&crash, StoreOptions::default()).unwrap());
    let reopen_ms = t.elapsed().as_secs_f64() * 1e3;
    println!(
        "wrote {commits} queued commits in {w:.1} ms ({:.1} µs each); an open that recovered {commits} commits took {open_ms:.0} ms, the next open {reopen_ms:.0} ms",
        w * 1e3 / commits as f64
    );
    s.change_log().unwrap().set_background(true);
    // queries: one subject through the index, and every change
    let q = HistoryQuery {
        subjects: vec![Term::NamedNode(
            NamedNode::new("http://example.org/s42").unwrap(),
        )],
        ..Default::default()
    };
    s.history_changes(&q).unwrap();
    let t = std::time::Instant::now();
    let one = s.history_changes(&q).unwrap();
    let one_ms = t.elapsed().as_secs_f64() * 1e3;
    let t = std::time::Instant::now();
    let all = s.history_changes(&HistoryQuery::default()).unwrap();
    let all_ms = t.elapsed().as_secs_f64() * 1e3;
    println!(
        "history of one subject: {} changes in {one_ms:.2} ms; every change ({} over {} commits) in {all_ms:.1} ms",
        one.changes.len(),
        all.changes.len(),
        s.head_commit().seq
    );
    // what a sync of its own per commit would cost: append a record and fdatasync
    let f = dir.path().join("sync-probe");
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&f)
        .unwrap();
    let mut v = Vec::new();
    for _ in 0..500 {
        use std::io::Write;
        let t = std::time::Instant::now();
        file.write_all(&[7u8; 160]).unwrap();
        file.sync_data().unwrap();
        v.push(t.elapsed().as_secs_f64() * 1e3);
    }
    println!(
        "a 160-byte append with fdatasync: p50 {:.3} ms, p90 {:.3} ms",
        percentile(&mut v, 0.5),
        percentile(&mut v, 0.9)
    );
}

fn budget_exceeded<T>(r: sparkles_core::Result<T>) -> bool {
    matches!(r, Err(Error::BudgetExceeded(_)))
}

#[test]
fn periods_charge_what_they_hold_before_it_grows() {
    use sparkles_core::access::{GraphAccess, GraphRule, Graphs};
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("db");
    let reopen = |bytes: u64| {
        Store::open(
            &root,
            StoreOptions {
                history_cache_bytes: bytes,
                // one segment, whose index a scan has to hold
                change_log_segment_bytes: 64 << 20,
                ..Default::default()
            },
        )
        .unwrap()
    };
    let s = reopen(64 << 20);
    for i in 0..4 {
        let body: String = (0..2000)
            .map(|j| {
                format!("GRAPH <urn:secret{j}> {{ <urn:s{i}x{j}> <urn:p> \"value {i} {j}\" }} ")
            })
            .collect();
        upd(&s, &format!("INSERT DATA {{ {body} }}"));
    }
    s.compact().unwrap();
    let all = s.history_periods(&HistoryQuery::default()).unwrap();
    assert_eq!(all.periods.len(), 8000);
    drop(all);
    // none of the changes are visible, but each hidden graph is remembered
    let hidden = HistoryQuery {
        access: Some(Arc::new(GraphAccess::graphs(
            Graphs::Only(GraphRule::new(["urn:open"], &[])),
            Graphs::none(),
        ))),
        ..Default::default()
    };
    assert!(s.history_periods(&hidden).unwrap().periods.is_empty());
    // a query that lists nothing in its range holds the changes all the same
    let nothing = HistoryQuery {
        predicates: vec![NamedNode::new("urn:p").unwrap()],
        limit: 1,
        ..Default::default()
    };
    // through SPARQL the query's own budget holds as well as the history cache's size
    let sparql = |s: &Store, bytes: u64| {
        sparkles_core::sparql::query(
            s.snapshot(),
            &format!(
                "{HIST} SELECT ?s {{ SERVICE hist:periods {{ << ?s ?p ?o >> hist:limit 1 }} }}"
            ),
            &QueryOptions {
                max_memory_bytes: Some(bytes),
                no_cache: true,
                ..Default::default()
            },
        )
        .map(|r| r.len())
    };
    assert_eq!(sparql(&s, 64 << 20).unwrap(), 1);
    assert!(budget_exceeded(sparql(&s, 1 << 20)));
    drop(s);
    let s = reopen(1 << 20);
    assert!(budget_exceeded(s.history_periods(&HistoryQuery::default())));
    assert!(budget_exceeded(s.history_periods(&nothing)));
    assert!(budget_exceeded(sparql(&s, 64 << 20)));
    drop(s);
    let s = reopen(256 << 10);
    assert!(budget_exceeded(s.history_periods(&hidden)));
}

#[test]
fn periods_charge_a_large_filter_that_matches_nothing() {
    for persistent in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let small = StoreOptions {
            history_cache_bytes: 1 << 20,
            ..opts()
        };
        let s = match persistent {
            true => Store::open(&dir.path().join("db"), small).unwrap(),
            false => Store::in_memory(small),
        };
        upd(&s, "INSERT DATA { <urn:a> <urn:p> 1 }");
        let iri = |i: usize| NamedNode::new(format!("urn:absent{i}")).unwrap();
        let of = |role: &str, n: usize| {
            let mut q = HistoryQuery::default();
            match role {
                "subject" => q.subjects = (0..n).map(|i| iri(i).into()).collect(),
                "predicate" => q.predicates = (0..n).map(iri).collect(),
                "object" => q.objects = (0..n).map(|i| iri(i).into()).collect(),
                _ => q.graphs = (0..n).map(|i| iri(i).into()).collect(),
            }
            s.history_periods(&q)
        };
        for role in ["subject", "predicate", "object", "graph"] {
            assert!(of(role, 100).unwrap().periods.is_empty(), "{role}");
            assert!(budget_exceeded(of(role, 40_000)), "{role}");
        }
    }
}

#[test]
fn a_selector_is_resolved_under_its_controls() {
    use sparkles_core::guard::WriteOptions;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};
    let s = Store::in_memory(opts());
    upd(&s, "INSERT DATA { <urn:a> <urn:p> 1 }");
    s.create_snapshot("pin", &At::Head, None).unwrap();
    let selectors = [
        At::Head,
        At::Time(s.head_commit().timestamp_ms),
        At::Snapshot("pin".into()),
    ];
    let run = |at: &At, o: WriteOptions| {
        std::thread::scope(|t| t.spawn(|| s.resolve_until(at, &o)).join().unwrap())
            .map(|r| r.commit.seq)
    };
    let writer = s.write();
    for at in &selectors {
        let late = run(
            at,
            WriteOptions {
                deadline: Some(Instant::now() + Duration::from_millis(50)),
                ..Default::default()
            },
        );
        assert!(matches!(late, Err(Error::Timeout)), "{at}: {late:?}");
        let cancel = Arc::new(AtomicBool::new(false));
        let cancelled = std::thread::scope(|t| {
            t.spawn(|| {
                std::thread::sleep(Duration::from_millis(50));
                cancel.store(true, Ordering::Relaxed);
            });
            run(
                at,
                WriteOptions {
                    cancel: Some(cancel.clone()),
                    ..Default::default()
                },
            )
        });
        assert!(
            matches!(cancelled, Err(Error::Cancelled)),
            "{at}: {cancelled:?}"
        );
    }
    drop(writer);
    for at in &selectors {
        assert_eq!(run(at, WriteOptions::default()).unwrap(), 1, "{at}");
    }
}

#[test]
fn a_history_query_waits_for_a_writer_under_its_controls() {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};
    let s = Store::in_memory(opts());
    upd(&s, "INSERT DATA { <urn:a> <urn:p> 1 }");
    let writer = s.write();
    let run = |periods: bool, q: HistoryQuery| {
        std::thread::scope(|t| {
            t.spawn(|| match periods {
                true => s.history_periods(&q).map(|r| r.periods.len()),
                false => s.history_changes(&q).map(|r| r.changes.len()),
            })
            .join()
            .unwrap()
        })
    };
    for periods in [false, true] {
        let late = run(
            periods,
            HistoryQuery {
                deadline: Some(Instant::now() + Duration::from_millis(100)),
                ..Default::default()
            },
        );
        assert!(matches!(late, Err(Error::Timeout)), "{periods}: {late:?}");
        let cancel = Arc::new(AtomicBool::new(false));
        let cancelled = std::thread::scope(|t| {
            t.spawn(|| {
                std::thread::sleep(Duration::from_millis(100));
                cancel.store(true, Ordering::Relaxed);
            });
            run(
                periods,
                HistoryQuery {
                    cancel: Some(cancel.clone()),
                    ..Default::default()
                },
            )
        });
        assert!(
            matches!(cancelled, Err(Error::Cancelled)),
            "{periods}: {cancelled:?}"
        );
    }
    drop(writer);
    for periods in [false, true] {
        assert_eq!(run(periods, HistoryQuery::default()).unwrap(), 1);
    }
}

/// A commit whose changes pass the page's limit keeps the exact counts of the graph that
/// was asked for, also where the change log has only a summary of it.
#[test]
fn a_graph_feed_counts_a_large_bulk_commit_exactly() {
    use sparkles_core::store::ChangesOptions;
    for change_log in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let s = Store::open(
            &dir.path().join("db"),
            StoreOptions {
                change_log,
                bulk_threshold: 1,
                change_log_bulk_max_quads: 10,
                history_max_generations: 1000,
                ..opts()
            },
        )
        .unwrap();
        s.set_retention(sparkles_core::history::Retention {
            keep_commits: Some(10_000),
            ..Default::default()
        })
        .unwrap();
        upd(&s, "INSERT DATA { <urn:x> <urn:p> 0 }");
        let body: String = (0..500)
            .map(|i| {
                let g = if i % 5 == 0 { "g" } else { "h" };
                format!("<urn:s{i}> <urn:p> \"{i}\" <urn:{g}> .\n")
            })
            .collect();
        s.load(&[Source::from_bytes(
            body.into_bytes(),
            RdfFormat::NQuads,
            None,
        )])
        .unwrap();
        let graph = |g: &str| GraphName::from(NamedNode::new(g).unwrap());
        let feed = |s: &Store, g: &str, max_quads| {
            let o = ChangesOptions {
                max_quads,
                ..Default::default()
            };
            let p = s.graph_changes(1, &graph(g), &o).unwrap();
            p.commits
                .iter()
                .map(|c| {
                    (
                        c.commit.seq,
                        c.added,
                        c.removed,
                        c.complete(),
                        c.iter().count(),
                    )
                })
                .collect::<Vec<_>>()
        };
        for (g, n) in [("urn:g", 100), ("urn:h", 400)] {
            assert_eq!(feed(&s, g, 99), [(2, n, 0, false, 0)], "log {change_log}");
        }
        // the limit counts the changes of the graph, not those of the commit
        assert_eq!(feed(&s, "urn:g", 100), [(2, 100, 0, true, 100)]);
        assert!(feed(&s, "urn:absent", 99).is_empty());
        // a comparison that the caller stops is stopped, not reported as a summary
        let stop = ChangesOptions {
            cancel: Some(Arc::new(std::sync::atomic::AtomicBool::new(true))),
            ..Default::default()
        };
        assert!(matches!(
            s.graph_changes(1, &graph("urn:g"), &stop),
            Err(Error::Cancelled)
        ));
    }
}

/// A term larger than what is left of the budget is refused before the state holds it.
#[test]
fn reconstruction_charges_large_terms_before_it_holds_them() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("db");
    let s = Store::open(&root, opts()).unwrap();
    let long = "x".repeat(3 << 20);
    upd(&s, &format!("INSERT DATA {{ <urn:a> <urn:p> \"{long}\" }}"));
    upd(&s, "DELETE { ?s ?p ?o } WHERE { ?s ?p ?o }");
    upd(&s, "INSERT DATA { <urn:b> <urn:p> 1 }");
    s.compact().unwrap();
    let at = At::Commit(1);
    let options = HistoryOptions::default();
    assert!(budget_exceeded(s.snapshot_at_limited(
        &at,
        &options,
        4 << 20
    )));
    let (snap, _, bytes) = s
        .snapshot_at_limited_bytes(&at, &options, 64 << 20)
        .unwrap();
    assert_eq!(snap.len(), 1);
    assert!(bytes >= 3 << 20, "{bytes}");
    drop((snap, s));
    // an ordinary read has the size of the history cache as its limit
    let small = |bytes| StoreOptions {
        history_cache_bytes: bytes,
        ..opts()
    };
    let s = Store::open(&root, small(4 << 20)).unwrap();
    assert!(budget_exceeded(state_at(&s, 1)));
    assert_eq!(state_at(&s, 2).unwrap().len(), 0);
    drop(s);
    let s = Store::open(&root, small(64 << 20)).unwrap();
    assert_eq!(state_at(&s, 1).unwrap().len(), 1);
}

/// The unopened store of a branch reads its expired commits from its own change log.
#[test]
fn a_cold_branch_reconstructs_its_expired_commits() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path(), opts()).unwrap();
    upd(&store, "INSERT DATA { <urn:main> <urn:p> 0 }");
    let id = store.create_branch("cold", &Default::default()).unwrap().id;
    let branch = store.branch("cold").unwrap();
    let mut states = BTreeMap::new();
    for i in 0..30 {
        upd(
            &branch,
            &format!("INSERT DATA {{ <urn:s{i}> <urn:p> \"value {i}\" }}"),
        );
        if i % 3 == 2 {
            upd(
                &branch,
                &format!(
                    "DELETE DATA {{ <urn:s{}> <urn:p> \"value {}\" }}",
                    i - 1,
                    i - 1
                ),
            );
        }
        states.insert(branch.head_commit().seq, live(&branch));
    }
    branch.compact().unwrap();
    let expired: Vec<u64> = states
        .keys()
        .copied()
        .filter(|&n| !kept(&branch, n))
        .collect();
    assert!(expired.len() > 20, "{expired:?}");
    drop(branch);
    drop(store);

    let store = Store::open(dir.path(), opts()).unwrap();
    let options = HistoryOptions::default();
    for seq in &expired {
        let (snap, r, origin) = store
            .snapshot_of_branch_limited(id, &At::Commit(*seq), &options, 64 << 20)
            .unwrap_or_else(|e| panic!("commit {seq}: {e}"));
        assert_eq!((r.commit.seq, snap.commit, origin), (*seq, *seq, id));
        assert_eq!(&lines(&snap), &states[seq], "commit {seq}");
    }
    assert!(
        store
            .try_resident_branch(id, &Default::default())
            .unwrap()
            .is_none(),
        "the branch stays unopened"
    );
    let first = At::Commit(expired[0]);
    assert!(budget_exceeded(store.snapshot_of_branch_limited(
        id,
        &first,
        &options,
        64 << 10
    )));
    let cancelled = HistoryOptions {
        cancel: Some(Arc::new(std::sync::atomic::AtomicBool::new(true))),
        ..Default::default()
    };
    assert!(matches!(
        store.snapshot_of_branch_limited(id, &first, &cancelled, 64 << 20),
        Err(Error::Cancelled)
    ));
}
