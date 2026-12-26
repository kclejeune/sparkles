use super::*;
use std::cell::Cell;

thread_local! {
    static PAGED_FILTER_EVALUATIONS: Cell<Option<usize>> = const { Cell::new(None) };
}

pub(super) fn observe_paged_filter() {
    PAGED_FILTER_EVALUATIONS.with(|count| {
        if let Some(n) = count.get() {
            count.set(Some(n + 1));
        }
    });
}

struct CountPagedFilters;

impl CountPagedFilters {
    fn new() -> Self {
        PAGED_FILTER_EVALUATIONS.with(|count| assert!(count.replace(Some(0)).is_none()));
        Self
    }

    fn get(&self) -> usize {
        PAGED_FILTER_EVALUATIONS.with(|count| count.get().unwrap())
    }
}

impl Drop for CountPagedFilters {
    fn drop(&mut self) {
        PAGED_FILTER_EVALUATIONS.with(|count| count.set(None));
    }
}

fn history_source(body: &str) -> Source {
    Source::from_bytes(
        body.as_bytes().to_vec(),
        crate::io::RdfFormat::NTriples,
        None,
    )
}

fn assert_bulk_summary(store: &Store, seq: u64, inserted: u64, deleted: u64) {
    store.flush_change_log().unwrap();
    let history = store.history_changes(&HistoryQuery::default()).unwrap();
    assert!(history.changes.iter().all(|c| c.commit.seq != seq));
    assert!(
        history
            .unrecorded
            .iter()
            .any(|u| u.from <= seq && seq <= u.to && u.reason == UnrecordedReason::Bulk)
    );
    let mut found = false;
    store
        .change_log()
        .unwrap()
        .commits(seq, seq, &mut || Ok(()), &mut |record| {
            let LogCommit::Summary(c) = record else {
                panic!("expected only a summary")
            };
            assert!(c.bulk);
            assert_eq!((c.seq, c.inserted, c.deleted), (seq, inserted, deleted));
            found = true;
            Ok(true)
        })
        .unwrap();
    assert!(found);
}

fn bulk_history_metadata_survives_flush_and_reopen_until_its_segment_expires(
    options: fn() -> StoreOptions,
) {
    let dir = tempfile::tempdir().unwrap();
    let opts = StoreOptions {
        bulk_threshold: 0,
        change_log_segment_bytes: 4096,
        ..options()
    };
    let store = Store::open(dir.path(), opts.clone()).unwrap();
    let write = |i, limit| {
        let source = history_source(&format!("<urn:s{i}> <urn:p> \"{}\" .\n", "a".repeat(8192)));
        let options = crate::guard::WriteOptions {
            author: Some("user:ann".into()),
            message: Some(format!("source {i}").into()),
            ..Default::default()
        };
        let receipt = with_change_bytes(limit, || {
            store.load_with(&[source], CommitKind::Load, &options)
        })
        .unwrap();
        assert!(receipt.commit.bulk);
        assert_eq!(receipt.commit.inserted, 1);
    };
    write(1, 1);
    write(2, 1 << 20);
    write(3, 1 << 20);
    let check = |store: &Store, first: u64| {
        let metas = store.commit_change_metas(&[3, 1, 2, 3, 4]).unwrap();
        assert_eq!(metas.len() as u64, 4 - first);
        let history = store.history_changes(&HistoryQuery::default()).unwrap();
        // Commit 1 is a summary. Every surviving detailed record must
        // agree with the metadata-only reader and contain exactly one row.
        let mut detailed = Vec::new();
        for row in history.changes {
            let c = row.commit;
            assert!(c.bulk);
            assert_eq!((c.inserted, c.deleted), (1, 0));
            assert_eq!(row.op, DiffOp::Add);
            assert_eq!(c.author.as_deref(), metas[&c.seq].0.as_deref());
            assert_eq!(c.message.as_deref(), metas[&c.seq].1.as_deref());
            detailed.push(c.seq);
        }
        detailed.sort_unstable();
        assert_eq!(detailed, (first.max(2)..=3).collect::<Vec<_>>());
        for seq in 1..=3 {
            if seq < first {
                assert!(!metas.contains_key(&seq));
            } else {
                assert_eq!(metas[&seq].0.as_deref(), Some("user:ann"));
                assert_eq!(
                    metas[&seq].1.as_deref(),
                    Some(format!("source {seq}").as_str())
                );
            }
        }
    };
    check(&store, 1);
    store.flush_change_log().unwrap();
    check(&store, 1);
    assert_bulk_summary(&store, 1, 1, 0);
    drop(store);
    let store = Store::open(dir.path(), opts.clone()).unwrap();
    check(&store, 1);
    let status = store
        .set_change_log_settings(ChangeLogSettings {
            keep_commits: Some(1),
            ..Default::default()
        })
        .unwrap();
    let first = status.first.unwrap();
    assert!(first > 1 && first <= 3, "{status:?}");
    check(&store, first);
    drop(store);
    check(&Store::open(dir.path(), opts).unwrap(), first);
}

crate::store::for_each_layout!(
    bulk_history_metadata_survives_flush_and_reopen_until_its_segment_expires
);

fn bulk_history_failed_final_write_and_generation_overflow_preserve_the_head(
    options: fn() -> StoreOptions,
) {
    // Obstruct the next run only once the replacement is reading its last
    // source. The earlier sources are either empty or already on disk.
    struct ObstructRun {
        root: std::path::PathBuf,
        data: &'static [u8],
    }
    impl std::io::Read for ObstructRun {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            if !self.root.as_os_str().is_empty() {
                let tmp = std::fs::read_dir(&self.root)?
                    .map(|entry| entry.unwrap().path().join("tmp"))
                    .find(|tmp| tmp.is_dir())
                    .expect("replacement scratch directory");
                let next = std::fs::read_dir(&tmp)?
                    .filter(|entry| {
                        entry
                            .as_ref()
                            .unwrap()
                            .path()
                            .extension()
                            .is_some_and(|x| x == "q")
                    })
                    .count();
                let path = tmp.join(format!("b{next}.q"));
                // The tiny final run fits in the writer's buffer. On Linux
                // opening succeeds and ENOSPC first surfaces during flush.
                #[cfg(target_os = "linux")]
                std::os::unix::fs::symlink("/dev/full", path)?;
                #[cfg(not(target_os = "linux"))]
                std::fs::create_dir(path)?;
                self.root.clear();
            }
            self.data.read(buf)
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let opts = StoreOptions {
        bulk_threshold: 0,
        ..options()
    };
    let store = Store::open(dir.path(), opts.clone()).unwrap();
    let source = history_source("<urn:s> <urn:p> <urn:o> .\n");
    store.load(&[source]).unwrap();
    let before = store.head_commit();
    for body in ["# comment\n", "<urn:partial> <urn:p> <urn:o> .\n"] {
        let first = history_source(&body.repeat(12));
        let last = Source::from_decoded_reader(
            ObstructRun {
                root: dir.path().to_owned(),
                data: b"<urn:last> <urn:p> <urn:o> .\n",
            },
            crate::io::RdfFormat::NTriples,
            None,
        );
        let err = store
            .replace(ReplaceTarget::All, &[first, last])
            .unwrap_err();
        assert!(matches!(err, Error::Io(_)), "{err}");
        #[cfg(target_os = "linux")]
        assert!(
            matches!(&err, Error::Io(io) if io.kind() == std::io::ErrorKind::StorageFull),
            "{err}"
        );
        assert_eq!(store.head_commit(), before);
        assert_eq!(store.snapshot().len(), 1);
    }
    store.compaction.reserved.store(u32::MAX, Ordering::Relaxed);
    let empty = history_source(&"# empty replacement\n".repeat(10));
    let err = store.replace(ReplaceTarget::All, &[empty]).unwrap_err();
    assert!(
        err.to_string().contains("generation number overflow"),
        "{err}"
    );
    store.compaction.reserved.store(0, Ordering::Relaxed);
    assert_eq!(store.head_commit(), before);
    store.flush_change_log().unwrap();
    drop(store);
    let reopened = Store::open(dir.path(), opts).unwrap();
    assert_eq!(reopened.head_commit(), before);
    assert_eq!(reopened.snapshot().len(), 1);
    assert_eq!(
        reopened
            .history_changes(&HistoryQuery::default())
            .unwrap()
            .changes
            .len(),
        1
    );
}

crate::store::for_each_layout!(
    bulk_history_failed_final_write_and_generation_overflow_preserve_the_head
);

#[test]
fn bulk_history_record_budget_charges_shared_terms_once_and_keeps_live_credit() {
    let key: Arc<[u8]> = vec![b'x'; 1024].into();
    let quad = std::array::from_fn(|_| key.clone());
    let rows = vec![(quad, true); 2];
    let budget = MemoryBudget::new(4096);
    assert!(admit_record_detail(&budget, &rows).is_some());
    let budget = MemoryBudget::new(4096);
    let _live = budget.reserve(1024).unwrap();
    assert!(admit_record_detail(&budget, &rows).is_none());
}

#[test]
fn bulk_limits_reuse_history_scratch_for_long_prefix_lookups() {
    let store = Store::in_memory(StoreOptions {
        bulk_threshold: 1,
        ..Default::default()
    });
    // Looking up each short literal in this block also decodes the shared prefix.
    let prefix = "a".repeat(512 << 10);
    let mut body = format!("<urn:s> <urn:p> \"{prefix}1\" .\n<urn:s> <urn:p> \"{prefix}2\" .\n");
    for i in 0..14 {
        body.push_str(&format!("<urn:s> <urn:p> \"z{i}\" .\n"));
    }
    let before = store.snapshot();
    let source = history_source(&body);
    assert_eq!(
        with_change_bytes(8 << 20, || store.load(&[source])).unwrap(),
        16
    );
    // Exercise the state comparison directly as well, since a live load can
    // also recover the same changes from its source tap.
    assert_eq!(
        state_change_keys(&before, &store.snapshot(), 16, 8 << 20)
            .unwrap()
            .len(),
        16
    );
    store.flush_change_log().unwrap();
    let history = store.history_changes(&HistoryQuery::default()).unwrap();
    assert!(history.unrecorded.is_empty());
    assert_eq!(history.changes.len(), 16);
}

#[test]
fn bulk_limits_stage_admits_all_concurrent_row_buffers() {
    let store = Store::in_memory(StoreOptions {
        bulk_threshold: 1,
        ..Default::default()
    });
    store
        .load(&[history_source("<urn:s> <urn:p> <urn:o> .\n")])
        .unwrap();
    let peak = 4096 * (2 * size_of::<[Id; 4]>() + 2 * size_of::<crate::index::Key>());
    for (allowance, staged) in [(peak - 1, false), (peak, true)] {
        let mut body = String::new();
        for i in 0..4096 {
            body.push_str(&format!("<urn:s{allowance}-{i}> <urn:p> <urn:o> .\n"));
        }
        staged_load::LAST_STAGED_FOR_TEST.with(|last| last.borrow_mut().take());
        staged_load::STAGE_BYTES_FOR_TEST.with(|limit| limit.set(Some(allowance)));
        let result = store.load_counted_with(
            &[history_source(&body)],
            CommitKind::Load,
            &Default::default(),
        );
        staged_load::STAGE_BYTES_FOR_TEST.with(|limit| limit.set(None));
        let (parsed, receipt) = result.unwrap();
        assert_eq!((parsed, receipt.commit.inserted), (4096, 4096));
        assert_eq!(
            staged_load::LAST_STAGED_FOR_TEST.with(|last| last.borrow_mut().take().is_some()),
            staged
        );
    }
    assert_eq!(store.snapshot().len(), 8193);
}

#[test]
fn bulk_limits_stage_rechecks_merge_space_after_a_concurrent_insert() {
    let store = Arc::new(Store::in_memory(StoreOptions {
        bulk_threshold: 1,
        ..Default::default()
    }));
    store
        .load_base(&[history_source("<urn:s> <urn:p> <urn:o> .\n")])
        .unwrap();
    let writer = store.clone();
    staged_load::BEFORE_RECONCILE_FOR_TEST.with(|f| {
        *f.borrow_mut() = Some(Box::new(move |attempt| {
            assert_eq!(
                attempt, 0,
                "the larger merge should use the bounded builder"
            );
            crate::sparql::update::update(
                &writer,
                "INSERT DATA { <urn:writer> <urn:p> <urn:o> }",
                &Default::default(),
            )
            .unwrap();
        }));
    });
    let mut body = String::new();
    for i in 0..4096 {
        body.push_str(&format!("<urn:s{i}> <urn:p> <urn:o> .\n"));
    }
    let peak = 4096 * (2 * size_of::<[Id; 4]>() + 2 * size_of::<crate::index::Key>());
    staged_load::STAGE_BYTES_FOR_TEST.with(|limit| limit.set(Some(peak)));
    let result = store.load(&[history_source(&body)]);
    staged_load::STAGE_BYTES_FOR_TEST.with(|limit| limit.set(None));
    staged_load::BEFORE_RECONCILE_FOR_TEST.with(|f| f.borrow_mut().take());
    assert_eq!(result.unwrap(), 4096);
    assert_eq!(store.snapshot().len(), 4098);
}

#[test]
fn bulk_history_byte_refusal_keeps_published_data_and_no_partial_detail() {
    for persistent in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let opts = StoreOptions {
            bulk_threshold: 1,
            change_log_bulk_max_quads: 100,
            ..crate::store::flat_options()
        };
        let db = dir.path().join("db");
        let store = if persistent {
            Store::open(&db, opts.clone()).unwrap()
        } else {
            Store::in_memory(opts.clone())
        };
        let literal = "x".repeat(16 << 10);
        let input =
            |i| format!("<urn:a{i}> <urn:p> <urn:o> .\n<urn:b{i}> <urn:p> \"{literal}{i}\" .\n");
        with_change_bytes(4096, || {
            // The initial state is distinct. The append goes through a one-shot
            // reader, so the builder tap and the state comparison both refuse.
            assert_eq!(store.load(&[history_source(&input(1))]).unwrap(), 2);
            assert_bulk_summary(&store, 1, 2, 0);
            let reader = Source::from_reader(
                std::io::Cursor::new(input(2).into_bytes()),
                crate::io::RdfFormat::NTriples,
                None,
            );
            assert_eq!(store.load(&[reader]).unwrap(), 2);
            assert_bulk_summary(&store, 2, 2, 0);
            // A re-readable append is eligible for staged publication.
            let _ = staged_load::LAST_STAGED_FOR_TEST.with(|last| last.borrow_mut().take());
            assert_eq!(store.load(&[history_source(&input(3))]).unwrap(), 2);
            assert!(
                staged_load::LAST_STAGED_FOR_TEST
                    .with(|last| last.borrow_mut().take())
                    .is_some()
            );
            assert_bulk_summary(&store, 3, 2, 0);
        });
        assert_eq!(store.snapshot().len(), 6);
        let mut out = Vec::new();
        assert_eq!(store.dump_nquads(&mut out).unwrap(), 6);
        let out = String::from_utf8(out).unwrap();
        for i in 1..=3 {
            assert!(out.contains(&format!("{literal}{i}")));
        }
        if persistent {
            drop(store);
            let reopened = Store::open(&db, opts).unwrap();
            assert_eq!(reopened.snapshot().len(), 6);
            assert_bulk_summary(&reopened, 2, 2, 0);
            assert!(
                reopened
                    .snapshot_at(&crate::history::At::Commit(1), &Default::default())
                    .is_err()
            );
            let page = reopened.changes(1, &ChangesOptions::default()).unwrap();
            let c = &page.commits[0];
            assert_eq!(c.commit.seq, 2);
            assert!(!c.complete());
            assert_eq!(c.iter().count(), 0);
        }
    }
}

#[test]
fn bulk_history_rebased_onto_an_empty_store_needs_distinct_state_evidence() {
    let store = Arc::new(Store::in_memory(StoreOptions {
        bulk_threshold: 1,
        ..Default::default()
    }));
    store
        .load_base(&[history_source("<urn:s> <urn:p> <urn:o> .\n")])
        .unwrap();
    let writer = store.clone();
    staged_load::BEFORE_RECONCILE_FOR_TEST.with(|f| {
        *f.borrow_mut() = Some(Box::new(move |attempt| {
            if attempt == 0 {
                crate::sparql::update::update(
                    &writer,
                    "DELETE DATA { <urn:s> <urn:p> <urn:o> }",
                    &Default::default(),
                )
                .unwrap();
                assert!(writer.snapshot().is_empty());
            }
        }));
    });
    let input = format!("<urn:new> <urn:p> \"{}\" .\n", "x".repeat(16 << 10));
    let result = with_change_bytes(4096, || store.load(&[history_source(&input)]));
    staged_load::BEFORE_RECONCILE_FOR_TEST.with(|f| f.borrow_mut().take());
    assert_eq!(result.unwrap(), 1);
    assert_eq!(store.snapshot().len(), 1);
    assert_bulk_summary(&store, 3, 1, 0);
}

#[test]
fn bulk_history_reuses_comparison_credit_for_a_complete_graph_change() {
    for persistent in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let opts = StoreOptions {
            bulk_threshold: 1,
            ..crate::store::flat_options()
        };
        let store = if persistent {
            let store = Store::open(dir.path(), opts).unwrap();
            store
                .set_retention(crate::history::Retention {
                    keep_commits: Some(8),
                    ..Default::default()
                })
                .unwrap();
            store
        } else {
            Store::in_memory(opts)
        };
        let seed = format!("<urn:seed> <urn:p> \"{}\" .\n", "x".repeat(16 << 10));
        store.load(&[history_source(&seed)]).unwrap();
        let before = store.snapshot();
        let graph = NamedNode::new("urn:target").unwrap();
        let mut source = history_source(&format!(
            "#{}\n<urn:new> <urn:p> <urn:o> .\n",
            "x".repeat(256)
        ));
        source.graph = Some(graph.clone());
        with_change_bytes(4096, || {
            assert_eq!(
                store
                    .replace(ReplaceTarget::Named(graph.clone()), &[source])
                    .unwrap(),
                1
            );
            assert!(store.head_commit().bulk);
            let after = store.snapshot();
            assert!(state_change_keys(&before, &after, 100, 4096).is_none());
            if persistent {
                // Recovery can only compare the retained states.
                assert!(store.bulk_change_keys(1, 2, 100).is_none());
            }
        });
        if persistent {
            assert_eq!(store.bulk_change_keys(1, 2, 100).unwrap().len(), 1);
        }
        store.flush_change_log().unwrap();
        let history = store.history_changes(&HistoryQuery::default()).unwrap();
        assert!(history.unrecorded.is_empty());
        let added: Vec<_> = history
            .changes
            .iter()
            .filter(|c| c.commit.seq == 2)
            .collect();
        assert_eq!(added.len(), 1);
        assert_eq!(added[0].quad.graph_name, GraphName::NamedNode(graph));
    }
}

fn check_duplicate_history(copies: usize, staged: bool) {
    const MAX: u64 = 200;
    const BYTES: usize = 8192;
    let expected = Quad::new(
        named("urn:second"),
        named("urn:p"),
        named("urn:o"),
        GraphName::DefaultGraph,
    );
    let check_log = |store: &Store| {
        store.flush_change_log().unwrap();
        let history = store.history_changes(&HistoryQuery::default()).unwrap();
        assert!(
            history.unrecorded.is_empty(),
            "{copies} copies: {history:?}"
        );
        assert_eq!(history.changes.len(), 2);
        let mut added = history.changes.iter().filter(|c| c.commit.seq == 2);
        let change = added.next().unwrap();
        assert_eq!(change.op, DiffOp::Add);
        assert_eq!(change.quad, expected);
        assert!(added.next().is_none());
    };
    for persistent in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let opts = StoreOptions {
            bulk_threshold: 1,
            change_log_bulk_max_quads: MAX,
            ..crate::store::flat_options()
        };
        let store = if persistent {
            Store::open(dir.path(), opts.clone()).unwrap()
        } else {
            Store::in_memory(opts.clone())
        };
        let seed = "<urn:first> <urn:p> <urn:o> .\n".repeat(100);
        assert_eq!(store.load(&[history_source(&seed)]).unwrap(), 1);
        let before = store.snapshot();
        let body = "<urn:second> <urn:p> <urn:o> .\n".repeat(copies);
        let input = if staged {
            history_source(&body)
        } else {
            Source::from_reader(
                std::io::Cursor::new(body.into_bytes()),
                crate::io::RdfFormat::NTriples,
                None,
            )
        };
        let _ = staged_load::LAST_STAGED_FOR_TEST.with(|last| last.borrow_mut().take());
        with_change_bytes(BYTES, || assert_eq!(store.load(&[input]).unwrap(), 1));
        assert_eq!(
            staged_load::LAST_STAGED_FOR_TEST
                .with(|last| last.borrow_mut().take())
                .is_some(),
            staged
        );
        assert!(store.head_commit().bulk);
        assert_eq!(store.head_commit().seq, 2);
        let after = store.snapshot();
        assert_eq!((before.len(), after.len()), (1, 2));
        let keys = state_change_keys(&before, &after, MAX, BYTES).unwrap();
        assert_eq!(keys.len(), 1);
        assert!(keys[0].1);
        assert_eq!(super::super::diff::key_quad(&keys[0].0).unwrap(), expected);
        drop((before, after));
        check_log(&store);
        if persistent {
            drop(store);
            check_log(&Store::open(dir.path(), opts).unwrap());
        }
    }
}

#[test]
fn bulk_history_distinct_states_survive_duplicate_source_capture() {
    // On 64-bit targets 29 copies leave only 233 bytes after a complete tap.
    check_duplicate_history(29, false);
}

#[test]
fn bulk_history_distinct_states_survive_duplicate_source_overflow() {
    // The very next row overflows the tap, as does a larger batch.
    for copies in [30, 100] {
        check_duplicate_history(copies, false);
    }
}

#[test]
fn bulk_history_distinct_states_survive_duplicate_staged_rows() {
    // The staged vector grows to 256 slots, consuming the entire 8 KiB.
    check_duplicate_history(129, true);
}

#[test]
fn change_log_quota_charges_records_even_when_they_fit_in_an_open_segment() {
    let root = tempfile::tempdir().unwrap();
    let id = uuid::Uuid::new_v4();
    let quota = Arc::new(super::super::quota::Quota::open(Some(root.path()), None).unwrap());
    quota.register_store(id);
    let gap = |n| Record::Gap {
        from: n,
        through: n,
    };
    let frame = encode(&gap(1)).len() as u64;
    let log = ChangeLog::open(
        root.path(),
        id,
        LogLimits {
            segment_bytes: SEG_HEADER as u64 + 3 * frame,
            default_max_bytes: 0,
            default_on: true,
            bulk_max_quads: 0,
            history_cache_bytes: 1 << 20,
        },
        quota.clone(),
    )
    .unwrap();

    let mut inner = log.inner.lock();
    log.append(&mut inner, gap(1)).unwrap();
    let first = quota.used();
    assert_eq!(first, SEG_HEADER as u64 + frame);
    assert!(inner.alloc > first);
    let walks = quota.measures();
    log.append(&mut inner, gap(2)).unwrap();
    assert_eq!(quota.used(), first + frame);
    assert_eq!(
        quota.measures(),
        walks,
        "the append updated the cached quota"
    );
    log.append(&mut inner, gap(3)).unwrap();
    assert!(inner.file.is_none());
    assert_eq!(quota.used(), super::super::dir_size(root.path()));
}

#[test]
fn a_newer_change_log_file_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let newer = crate::formats::settings_file(CHANGE_LOG_FILE)
        .unwrap()
        .writes
        + 1;
    std::fs::write(
        dir.path().join(CHANGE_LOG_FILE),
        format!(r#"{{"format": {newer}, "keepCommits": 5}}"#),
    )
    .unwrap();
    assert!(matches!(
        read_settings(dir.path()),
        Err(Error::Unsupported(_))
    ));
    std::fs::write(dir.path().join(CHANGE_LOG_FILE), r#"{"keepCommits": 5}"#).unwrap();
    assert_eq!(read_settings(dir.path()).unwrap().keep_commits, Some(5));
}

#[test]
fn unrecorded_in_reports_intersegment_gap_across_enclosed_overlapping_and_adjacent_ranges() {
    let log = ChangeLog::memory(
        uuid::Uuid::new_v4(),
        LogLimits {
            segment_bytes: 4096,
            default_max_bytes: 0,
            default_on: true,
            bulk_max_quads: 100,
            history_cache_bytes: 1 << 20,
        },
    );
    let mk_seg = |first: u64, last: u64| {
        let mut ix = SegIndex::default();
        for seq in first..=last {
            ix.recs.push(RecEntry {
                seq,
                offset: 0,
                ts: seq as i64 * 1000,
                hole: None,
            });
        }
        Segment {
            first,
            last,
            last_ts: last as i64 * 1000,
            bytes: 64,
            path: None,
            mem: Vec::new(),
            sealed: true,
            index: Some(Arc::new(ix)),
        }
    };
    {
        let mut inner = log.inner.lock();
        inner.segs.push(mk_seg(1, 2));
        inner.segs.push(mk_seg(5, 6));
        inner.last = Some(6);
    }

    // Fully enclosed inside the intersegment gap (3..=4)
    assert_eq!(
        log.unrecorded_in(3, 4).unwrap(),
        vec![Unrecorded {
            from: 3,
            to: 4,
            reason: UnrecordedReason::Gap,
        }]
    );
    // Overlapping left into the gap
    assert_eq!(
        log.unrecorded_in(2, 4).unwrap(),
        vec![Unrecorded {
            from: 3,
            to: 4,
            reason: UnrecordedReason::Gap,
        }]
    );
    // Overlapping right out of the gap
    assert_eq!(
        log.unrecorded_in(4, 5).unwrap(),
        vec![Unrecorded {
            from: 4,
            to: 4,
            reason: UnrecordedReason::Gap,
        }]
    );
    // Spanning both segments and the gap
    assert_eq!(
        log.unrecorded_in(1, 6).unwrap(),
        vec![Unrecorded {
            from: 3,
            to: 4,
            reason: UnrecordedReason::Gap,
        }]
    );
    // Adjacent ranges outside the gap report no holes
    assert!(log.unrecorded_in(1, 2).unwrap().is_empty());
    assert!(log.unrecorded_in(5, 6).unwrap().is_empty());
}

fn test_commit(seq: u64, author: Option<String>, message: Option<String>) -> Arc<ChangeCommit> {
    Arc::new(ChangeCommit {
        seq,
        timestamp_ms: 1_700_000_000_000,
        kind: CommitKind::Update,
        bulk: false,
        inserted: 1,
        deleted: 0,
        author: author.map(Arc::from),
        message: message.map(Arc::from),
    })
}

/// Checked footprint, CRC, decode and filtered-scan helpers poll within the 1,024-entry
/// and 64 KiB bounds and propagate typed stop errors instead of `Corrupt`.
#[test]
fn admitted_history_decode_checks_inside_large_records() {
    let g: Arc<[u8]> = Arc::from(&[][..]);
    let s: Arc<[u8]> = Arc::from(id::iri_key("urn:s"));
    let p: Arc<[u8]> = Arc::from(id::iri_key("urn:p"));

    // 1. Large single term (256 KiB): CRC and decode both poll in <= 64 KiB chunks.
    let big_term: Arc<[u8]> = Arc::from(id::term_key(&Term::Literal(
        oxrdf::Literal::new_simple_literal("t".repeat(256 << 10)),
    )));
    let big_frame = encode(&Record::Changes(
        test_commit(1, None, None),
        vec![(true, [g.clone(), s.clone(), p.clone(), big_term])],
    ));
    let mut crc_polls = 0usize;
    let (big_body, _) = frame_checked(&big_frame, 0, &mut || {
        crc_polls += 1;
        Ok(())
    })
    .unwrap()
    .unwrap();
    assert!(crc_polls >= 6, "expected >= 6 CRC polls, got {crc_polls}");
    let mut stop_at = 0usize;
    let err = frame_checked(&big_frame, 0, &mut || {
        stop_at += 1;
        if stop_at == 3 {
            Err(Error::Cancelled)
        } else {
            Ok(())
        }
    });
    assert!(matches!(err, Err(Error::Cancelled)));

    let mut decode_polls = 0usize;
    assert!(
        decode_admitted_checked(big_body, &mut || {
            decode_polls += 1;
            Ok(())
        })
        .unwrap()
        .is_some()
    );
    assert!(
        decode_polls >= 6,
        "expected >= 6 decode polls for 256 KiB term, got {decode_polls}"
    );
    for fail_on in [2usize, 4] {
        let mut n = 0usize;
        let res = decode_admitted_checked(big_body, &mut || {
            n += 1;
            if n == fail_on {
                Err(Error::Cancelled)
            } else {
                Ok(())
            }
        });
        assert!(matches!(res, Err(Error::Cancelled)), "fail_on={fail_on}");
    }

    // 2. Many terms (3,000 distinct terms): footprint and decode poll every <= 1,024 terms.
    let many_terms_changes: Vec<(bool, QuadKey)> = (0..3_000u32)
        .map(|i| {
            let o: Arc<[u8]> = Arc::from(id::iri_key(&format!("urn:o:{i}")));
            (true, [g.clone(), s.clone(), p.clone(), o])
        })
        .collect();
    let many_terms_frame = encode(&Record::Changes(
        test_commit(2, None, None),
        many_terms_changes,
    ));
    let many_terms_body = &many_terms_frame[8..];
    let mut fp_polls = 0usize;
    assert!(
        footprint_checked(many_terms_body, &mut || {
            fp_polls += 1;
            Ok(())
        })
        .unwrap()
        .is_some()
    );
    assert!(
        fp_polls >= 3_000 / CHECK_STRIDE + 2,
        "expected >= {} footprint polls, got {fp_polls}",
        3_000 / CHECK_STRIDE + 2
    );
    let mut n = 0usize;
    assert!(matches!(
        footprint_checked(many_terms_body, &mut || {
            n += 1;
            if n == 2 {
                Err(Error::Cancelled)
            } else {
                Ok(())
            }
        }),
        Err(Error::Cancelled)
    ));

    let mut dt_polls = 0usize;
    assert!(
        decode_admitted_checked(many_terms_body, &mut || {
            dt_polls += 1;
            Ok(())
        })
        .unwrap()
        .is_some()
    );
    assert!(
        dt_polls >= 2 * (3_000 / CHECK_STRIDE) + 2,
        "expected polls across both terms and changes, got {dt_polls}"
    );

    // 3. Many changes (3,000 changes over a 4-term table): change loop polls every <= 1,024.
    let o0: Arc<[u8]> = Arc::from(id::iri_key("urn:o:0"));
    let many_changes: Vec<(bool, QuadKey)> = (0..3_000usize)
        .map(|i| {
            (
                i.is_multiple_of(2),
                [g.clone(), s.clone(), p.clone(), o0.clone()],
            )
        })
        .collect();
    let many_changes_frame = encode(&Record::Changes(test_commit(3, None, None), many_changes));
    let many_changes_body = &many_changes_frame[8..];
    assert!(
        decode_admitted_checked(many_changes_body, &mut || Ok(()))
            .unwrap()
            .is_some()
    );
    // Four polls precede the change loop. Its second poll must occur after
    // decoding change 1,023 and before decoding change 1,024.
    let change_bytes = 5;
    let changes_start = many_changes_body.len() - 3_000 * change_bytes;
    for index in [1_023, 1_024] {
        let mut damaged = many_changes_body.to_vec();
        damaged[changes_start + index * change_bytes + 4] = 99;
        assert!(matches!(
            decode_admitted_checked(&damaged, &mut || Ok(())),
            Ok(None)
        ));
        let mut polls = 0;
        let result = decode_admitted_checked(&damaged, &mut || {
            polls += 1;
            if polls == 6 {
                Err(Error::Timeout)
            } else {
                Ok(())
            }
        });
        if index == 1_023 {
            assert!(
                matches!(result, Ok(None)),
                "damage must precede the stride poll"
            );
        } else {
            assert!(
                matches!(result, Err(Error::Timeout)),
                "the decode stride poll must precede damage"
            );
        }
    }

    // 4. Large author and message (256 KiB each): UTF-8 and copy walks poll every <= 64 KiB.
    let big_meta_frame = encode(&Record::Summary(test_commit(
        4,
        Some("a".repeat(256 << 10)),
        Some("m".repeat(256 << 10)),
    )));
    let big_meta_body = &big_meta_frame[8..];
    let mut meta_polls = 0usize;
    assert!(
        decode_admitted_checked(big_meta_body, &mut || {
            meta_polls += 1;
            Ok(())
        })
        .unwrap()
        .is_some()
    );
    // 2 fields * (UTF-8 4 chunks + copy 4 chunks) >= 16 polls
    assert!(
        meta_polls >= 16,
        "expected >= 16 metadata polls, got {meta_polls}"
    );
    let mut n = 0usize;
    assert!(matches!(
        decode_admitted_checked(big_meta_body, &mut || {
            n += 1;
            if n == 8 {
                Err(Error::Cancelled)
            } else {
                Ok(())
            }
        }),
        Err(Error::Cancelled)
    ));

    // 5. All changes rejected by a filter in paged scan still poll every <= 1,024 changes.
    let store = Store::in_memory(StoreOptions::default());
    store.change_log().unwrap().set_background(false);
    let mut mixed =
        String::from("<urn:s_match> <urn:p_other> 1 . <urn:s_other> <urn:p_match> 2 . ");
    for j in 0..3_500 {
        mixed.push_str(&format!("<urn:s_match> <urn:p_other> {j} . "));
    }
    crate::sparql::update::update(
        &store,
        &format!("INSERT DATA {{ {mixed} }}"),
        &Default::default(),
    )
    .unwrap();
    store.flush_change_log().unwrap();
    let log = store.change_log().unwrap().clone();
    // Both `<urn:s_match>` and `<urn:p_match>` appear in commit 1, so the segment index
    // selects commit 1, yet no quad has both subject `<urn:s_match>` and predicate `<urn:p_match>`.
    let reject_all = LogFilter {
        keys: [
            None,
            Some(vec![id::iri_key("urn:s_match")]),
            Some(vec![id::iri_key("urn:p_match")]),
            None,
        ],
    };
    let mut visited = 0usize;
    let evaluated = CountPagedFilters::new();
    let mut admit = |_: u64| Ok(());
    let mut full = |_: u64| false;
    log.scan(
        1,
        1,
        &reject_all,
        false,
        false,
        false,
        None,
        &mut || Ok(()),
        Some(&mut PageHooks {
            admit: &mut admit,
            full: &mut full,
        }),
        &mut |_, _, _| {
            visited += 1;
            Ok(true)
        },
    )
    .unwrap();
    assert_eq!(visited, 0, "filter must reject every change");
    // One of the initial changes is also in the generated range.
    assert_eq!(evaluated.get(), 3_501);
    drop(evaluated);

    let evaluated = CountPagedFilters::new();
    let mut released = false;
    let res = log.scan(
        1,
        1,
        &reject_all,
        false,
        false,
        false,
        None,
        &mut || {
            if evaluated.get() == 1_024 {
                Err(Error::Cancelled)
            } else {
                Ok(())
            }
        },
        Some(&mut PageHooks {
            admit: &mut |bytes| {
                released |= bytes == 0;
                Ok(())
            },
            full: &mut full,
        }),
        &mut |_, _, _| {
            visited += 1;
            Ok(true)
        },
    );
    assert!(
        matches!(res, Err(Error::Cancelled)),
        "the filter stride poll must stop the scan: {res:?}"
    );
    assert_eq!(evaluated.get(), 1_024);
    assert_eq!(visited, 0);
    assert!(
        !released,
        "the scan must stop before its record release admission"
    );
    drop(evaluated);

    // 6. Malformed trailing reference: Ok(None) without stop, Cancelled if stopped earlier.
    let mut bad_body = many_changes_body.to_vec();
    // The last byte is the object term index varint (0..3) of the 3,000th change; set to 99.
    *bad_body.last_mut().unwrap() = 99;
    assert!(
        decode_admitted_checked(&bad_body, &mut || Ok(()))
            .unwrap()
            .is_none(),
        "malformed trailing term reference must decode as None (corrupt)"
    );
    let mut n = 0usize;
    assert!(
        matches!(
            decode_admitted_checked(&bad_body, &mut || {
                n += 1;
                if n == 3 {
                    Err(Error::Cancelled)
                } else {
                    Ok(())
                }
            }),
            Err(Error::Cancelled)
        ),
        "cancellation before the malformed tail must report Cancelled, not Corrupt"
    );
}

/// Positional chunked reads bound each kernel read and advance between polls to 64 KiB,
/// poll before retrying an `Interrupted` read, and stop file-backed `ChangeLog::read_with` with
/// the typed stop error.
#[test]
fn admitted_history_reads_check_between_chunks() {
    use std::cell::Cell;

    // 1. Direct chunk-size, offset-stride and EINTR retry test via `read_exact_at_loop_with`.
    let src: Vec<u8> = (0..(256 << 10)).map(|i| (i % 251) as u8).collect();
    let mut dst = vec![0u8; src.len()];
    let mut calls = 0usize;
    let mut max_chunk = 0usize;
    let mut last_polled_offset = 0u64;
    let current_offset = Cell::new(0u64);
    let mut max_advance = 0u64;
    let mut interrupted_once = false;
    let polls = Cell::new(0usize);
    let mut polls_at_eintr = 0usize;
    let mut poll = || {
        polls.set(polls.get() + 1);
        let cur = current_offset.get();
        max_advance = max_advance.max(cur - last_polled_offset);
        last_polled_offset = cur;
        Ok(())
    };
    read_exact_at_loop_with(&mut dst, 0, &FnMutControl::new(&mut poll), |buf, at| {
        calls += 1;
        max_chunk = max_chunk.max(buf.len());
        if calls == 2 && !interrupted_once {
            interrupted_once = true;
            polls_at_eintr = polls.get();
            return Err(std::io::Error::from(std::io::ErrorKind::Interrupted));
        }
        let start = at as usize;
        buf.copy_from_slice(&src[start..start + buf.len()]);
        current_offset.set(at + buf.len() as u64);
        Ok(buf.len())
    })
    .unwrap();
    assert_eq!(dst, src);
    assert!(interrupted_once);
    assert!(max_chunk <= (64 << 10), "max_chunk={max_chunk}");
    assert!(max_advance <= (64 << 10), "max_advance={max_advance}");
    assert!(polls.get() > polls_at_eintr);

    // Cancel on the poll immediately after EINTR: must not retry another read.
    let mut dst2 = vec![0u8; src.len()];
    let mut calls2 = 0usize;
    let mut polls2 = 0usize;
    let eintr_hit = Cell::new(false);
    let mut saw_retry_after_cancel = false;
    let mut poll2 = || {
        polls2 += 1;
        if eintr_hit.get() {
            return Err(Error::Cancelled);
        }
        Ok(())
    };
    let res = read_exact_at_loop_with(&mut dst2, 0, &FnMutControl::new(&mut poll2), |buf, at| {
        calls2 += 1;
        if eintr_hit.get() {
            saw_retry_after_cancel = true;
        }
        if calls2 == 2 {
            eintr_hit.set(true);
            return Err(std::io::Error::from(std::io::ErrorKind::Interrupted));
        }
        let start = at as usize;
        buf.copy_from_slice(&src[start..start + buf.len()]);
        Ok(buf.len())
    });
    assert!(matches!(res, Err(Error::Cancelled)));
    assert!(eintr_hit.get());
    assert!(!saw_retry_after_cancel);
    assert_eq!(calls2, 2);
    assert_eq!(polls2, 3);

    // 2. File-backed `ChangeLog::read_with` over a > 256 KiB record.
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path(), StoreOptions::default()).unwrap();
    store.change_log().unwrap().set_background(false);
    crate::sparql::update::update(
        &store,
        &format!(
            "INSERT DATA {{ <urn:s> <urn:p> \"{}\" }}",
            "q".repeat(256 << 10)
        ),
        &Default::default(),
    )
    .unwrap();
    store.flush_change_log().unwrap();
    let log = store.change_log().unwrap().clone();
    let inner = log.inner.lock();
    let mut total_polls = 0usize;
    let mut total_admits = 0usize;
    let mut check_fn = || {
        total_polls += 1;
        Ok(())
    };
    let rec = log
        .read_with(
            &inner,
            0,
            SEG_HEADER as u64,
            &mut |_| {
                total_admits += 1;
                Ok(())
            },
            &FnMutControl::new(&mut check_fn),
        )
        .unwrap();
    assert!(matches!(rec, Record::Changes(_, ref c) if c.len() == 1));
    assert!(total_polls >= 12, "expected >= 12 polls, got {total_polls}");
    assert_eq!(total_admits, 3);

    // Cancelling mid-read returns Cancelled (never Corrupt) and stops before decoded admission.
    for (fail_poll, expected_timeout) in [(2usize, false), (5, false), (7, true)] {
        let mut n = 0usize;
        let mut admits = 0usize;
        let mut cancel_fn = || {
            n += 1;
            if n == fail_poll {
                Err(if expected_timeout {
                    Error::Timeout
                } else {
                    Error::Cancelled
                })
            } else {
                Ok(())
            }
        };
        let res = log.read_with(
            &inner,
            0,
            SEG_HEADER as u64,
            &mut |_| {
                admits += 1;
                Ok(())
            },
            &FnMutControl::new(&mut cancel_fn),
        );
        if expected_timeout {
            assert!(matches!(res, Err(Error::Timeout)), "fail_poll={fail_poll}");
        } else {
            assert!(
                matches!(res, Err(Error::Cancelled)),
                "fail_poll={fail_poll}"
            );
        }
        assert!(
            admits <= 1,
            "fail_poll={fail_poll}: expected at most frame admission before decode, got {admits}"
        );
    }
}

/// The flush and the scan of a history query wait for the log under its deadline, and a
/// commit that the flush did not reach stays queued.
#[test]
fn a_history_query_waits_for_the_log_under_its_deadline() {
    use crate::store::history_query::HistoryQuery;
    let store = Store::in_memory(StoreOptions::default());
    let log = store.change_log().unwrap().clone();
    log.set_background(false);
    crate::sparql::update::update(
        &store,
        "INSERT DATA { <urn:a> <urn:p> 1 }",
        &Default::default(),
    )
    .unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::scope(|t| {
        let held = log.inner.lock();
        t.spawn(|| {
            let late = store.history_changes(&HistoryQuery {
                deadline: Some(Instant::now() + Duration::from_millis(100)),
                ..Default::default()
            });
            let _ = tx.send(late);
        });
        let late = rx.recv_timeout(Duration::from_secs(20));
        drop(held);
        assert!(matches!(late, Ok(Err(Error::Timeout))), "{late:?}");
    });
    assert_eq!(log.status().pending, 1);
    let all = store.history_changes(&HistoryQuery::default()).unwrap();
    assert_eq!(all.changes.len(), 1);
}

#[test]
fn published_history_changes_check_cold_indexes_and_bound_records() {
    use crate::store::history_query::{HistoryBound, HistoryQuery};
    use std::rc::Rc;

    // 1. Cold sealed index (> 128 KiB): cancel, deadline, and budget refusal before full read.
    let dir = tempfile::tempdir().unwrap();
    let opts = StoreOptions {
        change_log_segment_bytes: 4096,
        ..Default::default()
    };
    let store = Store::open(dir.path(), opts.clone()).unwrap();
    store.change_log().unwrap().set_background(false);
    let mut triples = String::new();
    use std::fmt::Write as _;
    for i in 0..8_000 {
        writeln!(&mut triples, "<urn:idx{i}> <urn:p> {i} .").unwrap();
    }
    crate::sparql::update::update(
        &store,
        &format!("INSERT DATA {{ {triples} }}"),
        &Default::default(),
    )
    .unwrap();
    store.flush_change_log().unwrap();
    let big_payload = "r".repeat(256 << 10);
    crate::sparql::update::update(
        &store,
        &format!("INSERT DATA {{ <urn:target> <urn:p> \"{big_payload}\" . }}"),
        &Default::default(),
    )
    .unwrap();
    store.flush_change_log().unwrap();
    let head = store.head_commit().seq;
    let log = store.change_log().unwrap().clone();
    let first_idx_len = {
        let mut inner = log.inner.lock();
        assert!(inner.segs.len() >= 2);
        assert!(inner.segs[0].sealed);
        inner.cache.clear();
        inner.segs[0].idx_path().unwrap().metadata().unwrap().len()
    };
    assert!(first_idx_len > (128 << 10));

    for no_wait in [true, false] {
        // 1a. Mid-read cancellation during cold index load stops before chunk 2 and decode.
        log.inner.lock().cache.clear();
        let flag = Arc::new(AtomicBool::new(false));
        let stop = flag.clone();
        let progress = Rc::new(Cell::new((0usize, 0usize)));
        let witness = progress.clone();
        let observer = open_tests::Observe::new(move |event| {
            let (mut chunks, mut after) = witness.get();
            match event {
                open_tests::Event::IndexReadChunk => {
                    if chunks == 0 {
                        chunks = 1;
                        stop.store(true, Ordering::Relaxed);
                    } else {
                        after += 1;
                    }
                }
                open_tests::Event::IndexCrcChunk
                | open_tests::Event::IndexRecords
                | open_tests::Event::IndexRecord
                | open_tests::Event::IndexPosting
                    if chunks > 0 =>
                {
                    after += 1;
                }
                _ => {}
            }
            witness.set((chunks, after));
        });
        let q = HistoryQuery {
            subjects: vec![Term::NamedNode(NamedNode::new_unchecked("urn:missing"))],
            from: Some(HistoryBound::Commit(1)),
            to: Some(HistoryBound::Commit(head)),
            cancel: Some(flag.clone()),
            ..Default::default()
        };
        let res = if no_wait {
            store.try_published_history_changes(&q, 16 << 20)
        } else {
            store.published_history_changes(&q, 16 << 20)
        };
        drop(observer);
        assert!(
            matches!(res, Err(Error::Cancelled)),
            "no_wait={no_wait}: {res:?}"
        );
        assert_eq!(progress.get(), (1, 0), "no_wait={no_wait}");
        assert!(
            log.inner.lock().cache.is_empty(),
            "cancelled cold index must not be cached"
        );

        // 1b. Deadline expiration after the first cold index chunk stops with Timeout.
        log.inner.lock().cache.clear();
        let deadline = Instant::now() + Duration::from_millis(20);
        let expired = Rc::new(Cell::new((0usize, 0usize)));
        let witness = expired.clone();
        let observer = open_tests::Observe::new(move |event| {
            let (mut chunks, mut after) = witness.get();
            match event {
                open_tests::Event::IndexReadChunk => {
                    if chunks == 0 {
                        chunks = 1;
                        while Instant::now() <= deadline {
                            std::thread::sleep(Duration::from_millis(2));
                        }
                    } else {
                        after += 1;
                    }
                }
                open_tests::Event::IndexCrcChunk | open_tests::Event::IndexRecords
                    if chunks > 0 =>
                {
                    after += 1;
                }
                _ => {}
            }
            witness.set((chunks, after));
        });
        let q = HistoryQuery {
            subjects: vec![Term::NamedNode(NamedNode::new_unchecked("urn:missing"))],
            from: Some(HistoryBound::Commit(1)),
            to: Some(HistoryBound::Commit(head)),
            deadline: Some(deadline),
            ..Default::default()
        };
        let res = if no_wait {
            store.try_published_history_changes(&q, 16 << 20)
        } else {
            store.published_history_changes(&q, 16 << 20)
        };
        drop(observer);
        assert!(
            matches!(res, Err(Error::Timeout)),
            "no_wait={no_wait}: {res:?}"
        );
        assert_eq!(expired.get(), (1, 0), "no_wait={no_wait}");

        // 1c. Oversized cold index is refused before reading any chunk.
        log.inner.lock().cache.clear();
        let attempts = Rc::new(Cell::new(0usize));
        let witness = attempts.clone();
        let observer = open_tests::Observe::new(move |event| {
            if event == open_tests::Event::IndexReadAttempt {
                witness.set(witness.get() + 1);
            }
        });
        let q = HistoryQuery {
            subjects: vec![Term::NamedNode(NamedNode::new_unchecked("urn:missing"))],
            from: Some(HistoryBound::Commit(1)),
            to: Some(HistoryBound::Commit(head)),
            ..Default::default()
        };
        let res = if no_wait {
            store.try_published_history_changes(&q, 64 << 10)
        } else {
            store.published_history_changes(&q, 64 << 10)
        };
        drop(observer);
        assert!(
            matches!(res, Err(Error::BudgetExceeded(_))),
            "no_wait={no_wait}: {res:?}"
        );
        assert_eq!(attempts.get(), 0, "no_wait={no_wait}");

        // 2. Oversized matching record (> 256 KiB) is refused before reading when budget is small,
        //    and succeeds when the budget covers frame + decoded footprint.
        let q = HistoryQuery {
            subjects: vec![Term::NamedNode(NamedNode::new_unchecked("urn:target"))],
            from: Some(HistoryBound::Commit(head)),
            to: Some(HistoryBound::Commit(head)),
            ..Default::default()
        };
        let res = if no_wait {
            store.try_published_history_changes(&q, 64 << 10)
        } else {
            store.published_history_changes(&q, 64 << 10)
        };
        assert!(
            matches!(res, Err(Error::BudgetExceeded(_))),
            "no_wait={no_wait}: {res:?}"
        );

        let res = if no_wait {
            store.try_published_history_changes(&q, 16 << 20)
        } else {
            store.published_history_changes(&q, 16 << 20)
        }
        .unwrap();
        assert_eq!(res.changes.len(), 1, "no_wait={no_wait}");
        assert_eq!(res.changes[0].commit.seq, head, "no_wait={no_wait}");
    }
}

#[test]
fn cold_sidecar_capacity_and_overlap_memory_budget() {
    use crate::store::history_query::{HistoryBound, HistoryQuery};
    use std::rc::Rc;

    // 1. Direct spare-capacity check: b.len() + decoded fits limit, while
    //    b.capacity() + decoded exceeds limit.
    let dataset_id = uuid::Uuid::new_v4();
    let mut synth = SegIndex::default();
    synth.recs.push(RecEntry {
        seq: 1,
        offset: SEG_HEADER as u64,
        ts: 1,
        hole: None,
    });
    for i in 0..4_000u64 {
        synth.postings.push((i + 1, 0));
    }
    let encoded = synth.encode(dataset_id, 1, 1);
    let decoded_bytes = arc_slice_bytes(std::mem::size_of::<SegIndex>())
        + std::mem::size_of::<RecEntry>() as u64
        + 4_000u64 * std::mem::size_of::<(u64, u32)>() as u64;
    let mut raw_with_spare = Vec::with_capacity(encoded.len() + (64 << 10));
    raw_with_spare.extend_from_slice(&encoded);
    assert!(raw_with_spare.capacity() >= raw_with_spare.len() + (64 << 10));
    let spare_limit = raw_with_spare.len() as u64 + decoded_bytes + 4096;
    assert!(
        raw_with_spare.capacity() as u64 + decoded_bytes > spare_limit,
        "spare capacity must push total past spare_limit"
    );
    let decoded_events = Rc::new(Cell::new(0usize));
    let witness = decoded_events.clone();
    let observer = open_tests::Observe::new(move |event| {
        if event == open_tests::Event::IndexRecords {
            witness.set(witness.get() + 1);
        }
    });
    let budget = MemoryBudget::new(spare_limit);
    let _raw_guard = budget.reserve(raw_with_spare.capacity() as u64).unwrap();
    let res = SegIndex::decode_with(&raw_with_spare, dataset_id, &Unlimited, Some(&budget));
    drop(observer);
    assert!(
        matches!(res, Err(Error::BudgetExceeded(_))),
        "expected spare-capacity rejection, got {:?}",
        res.as_ref().err()
    );
    assert_eq!(
        decoded_events.get(),
        0,
        "allocated index records despite capacity overrun"
    );
    drop(_raw_guard);
    assert_eq!(budget.used(), 0);

    let exact_budget = MemoryBudget::new(raw_with_spare.capacity() as u64 + decoded_bytes);
    let _raw_guard = exact_budget
        .reserve(raw_with_spare.capacity() as u64)
        .unwrap();
    let (_, _, _, decoded_guard) =
        SegIndex::decode_with(&raw_with_spare, dataset_id, &Unlimited, Some(&exact_budget))
            .unwrap()
            .unwrap();
    assert_eq!(
        exact_budget.used(),
        raw_with_spare.capacity() as u64 + decoded_bytes
    );
    drop(_raw_guard);
    assert_eq!(exact_budget.used(), decoded_bytes);
    drop(decoded_guard);
    assert_eq!(exact_budget.used(), 0);

    // 2. End-to-end persistent store:
    //    - Segment 0 (commit 1): matching ~96 KiB literal for <urn:overlap>
    //    - Segment 1 (commit 2): 6,000 triples -> cold .idx > 128 KiB
    //    - Segment 2 (commit 3): second matching ~96 KiB literal for <urn:overlap>
    let dir = tempfile::tempdir().unwrap();
    let opts = StoreOptions {
        change_log_segment_bytes: 4096,
        ..Default::default()
    };
    let store = Store::open(dir.path(), opts).unwrap();
    store.change_log().unwrap().set_background(false);

    let payload_a = "a".repeat(96 << 10);
    crate::sparql::update::update(
        &store,
        &format!("INSERT DATA {{ <urn:overlap> <urn:p> \"{payload_a}\" . }}"),
        &Default::default(),
    )
    .unwrap();
    store.flush_change_log().unwrap();
    let c1 = store.head_commit().seq;

    let mut triples = String::new();
    use std::fmt::Write as _;
    for i in 0..6_000 {
        writeln!(&mut triples, "<urn:cap{i}> <urn:p> {i} .").unwrap();
    }
    crate::sparql::update::update(
        &store,
        &format!("INSERT DATA {{ {triples} }}"),
        &Default::default(),
    )
    .unwrap();
    store.flush_change_log().unwrap();
    let c2 = store.head_commit().seq;

    let payload_b = "b".repeat(96 << 10);
    crate::sparql::update::update(
        &store,
        &format!("INSERT DATA {{ <urn:overlap> <urn:p> \"{payload_b}\" . }}"),
        &Default::default(),
    )
    .unwrap();
    store.flush_change_log().unwrap();
    let c3 = store.head_commit().seq;

    let log = store.change_log().unwrap().clone();
    let (seg1_idx_path, seg1_idx_len) = {
        let mut inner = log.inner.lock();
        assert!(inner.segs.len() >= 3);
        assert!(inner.segs[1].sealed);
        inner.cache.clear();
        let path = inner.segs[1].idx_path().unwrap();
        let len = path.metadata().unwrap().len();
        (path, len)
    };
    assert!(
        seg1_idx_len > (128 << 10),
        "expected cold .idx > 128 KiB (non-power-of-two growth test), got {seg1_idx_len}"
    );

    // 2a. read_index_checked reserves exact capacity without geometric 2x jump past idx_len.
    let exact_raw_budget = MemoryBudget::new(seg1_idx_len);
    let mut noop = || Ok(());
    let (raw_bytes, raw_guard) = ChangeLog::read_index_with(
        &seg1_idx_path,
        &FnMutControl::new(&mut noop),
        Some(&exact_raw_budget),
    )
    .unwrap();
    assert_eq!(raw_bytes.len() as u64, seg1_idx_len);
    assert!(raw_bytes.capacity() as u64 <= seg1_idx_len);
    let seg1_decoded_bytes = {
        let (_, _, ix) = SegIndex::decode(&raw_bytes, log.dataset_id()).unwrap();
        arc_slice_bytes(std::mem::size_of::<SegIndex>())
            + (ix.recs.len() as u64) * (std::mem::size_of::<RecEntry>() as u64)
            + (ix.postings.len() as u64) * (std::mem::size_of::<(u64, u32)>() as u64)
    };
    drop(raw_bytes);
    drop(raw_guard);
    assert_eq!(exact_raw_budget.used(), 0);

    // 2b. Cold sidecar whose file length fits limit, while raw capacity + decoded exceeds limit.
    let len_only_limit = seg1_idx_len + 16_384;
    assert!(seg1_idx_len + seg1_decoded_bytes > len_only_limit);
    for no_wait in [true, false] {
        log.inner.lock().cache.clear();
        let stats = Rc::new(Cell::new((0usize, 0usize)));
        let witness = stats.clone();
        let observer = open_tests::Observe::new(move |event| {
            let (mut chunks, mut decodes) = witness.get();
            match event {
                open_tests::Event::IndexReadChunk => chunks += 1,
                open_tests::Event::IndexRecords => decodes += 1,
                _ => {}
            }
            witness.set((chunks, decodes));
        });
        let q = HistoryQuery {
            subjects: vec![Term::NamedNode(NamedNode::new_unchecked("urn:missing"))],
            from: Some(HistoryBound::Commit(c2)),
            to: Some(HistoryBound::Commit(c2)),
            ..Default::default()
        };
        let res = if no_wait {
            store.try_published_history_changes(&q, len_only_limit)
        } else {
            store.published_history_changes(&q, len_only_limit)
        };
        drop(observer);
        assert!(
            matches!(res, Err(Error::BudgetExceeded(_))),
            "no_wait={no_wait}: {res:?}"
        );
        let (chunks, decodes) = stats.get();
        assert!(
            chunks > 0,
            "no_wait={no_wait}: file length fit limit so raw read should proceed"
        );
        assert_eq!(
            decodes, 0,
            "no_wait={no_wait}: decoded index must be rejected before allocating entries"
        );
        assert!(log.inner.lock().cache.is_empty());
    }

    // 2c. Live overlap between accumulated results (commit 1) and cold index load (commit 2).
    let overlap_idx_limit = seg1_idx_len + seg1_decoded_bytes + (32 << 10);
    for no_wait in [true, false] {
        // Segment 1 alone fits overlap_idx_limit.
        log.inner.lock().cache.clear();
        let q_only_c2 = HistoryQuery {
            subjects: vec![Term::NamedNode(NamedNode::new_unchecked("urn:overlap"))],
            from: Some(HistoryBound::Commit(c2)),
            to: Some(HistoryBound::Commit(c2)),
            ..Default::default()
        };
        let solo = if no_wait {
            store.try_published_history_changes(&q_only_c2, overlap_idx_limit)
        } else {
            store.published_history_changes(&q_only_c2, overlap_idx_limit)
        }
        .unwrap();
        assert!(solo.changes.is_empty());

        // Segment 0 (~96 KiB result) + cold Segment 1 index exceeds overlap_idx_limit.
        log.inner.lock().cache.clear();
        let q_c1_c2 = HistoryQuery {
            subjects: vec![Term::NamedNode(NamedNode::new_unchecked("urn:overlap"))],
            from: Some(HistoryBound::Commit(c1)),
            to: Some(HistoryBound::Commit(c2)),
            ..Default::default()
        };
        let res = if no_wait {
            store.try_published_history_changes(&q_c1_c2, overlap_idx_limit)
        } else {
            store.published_history_changes(&q_c1_c2, overlap_idx_limit)
        };
        assert!(
            matches!(res, Err(Error::BudgetExceeded(_))),
            "no_wait={no_wait}: expected accumulated-result + cold-index overlap refusal, got {res:?}"
        );
    }

    // 2d. Live overlap between accumulated results (commit 1) and record read (commit 3)
    //     with warm indexes so no cold index load intervenes.
    //     Single commit peak is ~201 KiB (frame + decoded or decoded + result);
    //     overlapping commit 1 result (~96 KiB) with commit 3 read (~193 KiB) peaks near 297 KiB.
    let single_record_limit = 240 << 10;
    for no_wait in [true, false] {
        // Warm all segment indexes via an unbounded scan first.
        let warm_q = HistoryQuery {
            subjects: vec![Term::NamedNode(NamedNode::new_unchecked("urn:missing"))],
            from: Some(HistoryBound::Commit(c1)),
            to: Some(HistoryBound::Commit(c3)),
            ..Default::default()
        };
        store.history_changes(&warm_q).unwrap();

        // Commit 1 alone and commit 3 alone each fit single_record_limit.
        for seq in [c1, c3] {
            let q_one = HistoryQuery {
                subjects: vec![Term::NamedNode(NamedNode::new_unchecked("urn:overlap"))],
                from: Some(HistoryBound::Commit(seq)),
                to: Some(HistoryBound::Commit(seq)),
                ..Default::default()
            };
            let ok = if no_wait {
                store.try_published_history_changes(&q_one, single_record_limit)
            } else {
                store.published_history_changes(&q_one, single_record_limit)
            }
            .unwrap();
            assert_eq!(ok.changes.len(), 1);
        }

        // Combined commit 1..=3 overflows when commit 1's live results overlap commit 3's read.
        let q_both = HistoryQuery {
            subjects: vec![Term::NamedNode(NamedNode::new_unchecked("urn:overlap"))],
            from: Some(HistoryBound::Commit(c1)),
            to: Some(HistoryBound::Commit(c3)),
            ..Default::default()
        };
        let res = if no_wait {
            store.try_published_history_changes(&q_both, single_record_limit)
        } else {
            store.published_history_changes(&q_both, single_record_limit)
        };
        assert!(
            matches!(res, Err(Error::BudgetExceeded(_))),
            "no_wait={no_wait}: expected accumulated-result + record overlap refusal, got {res:?}"
        );
    }
}

#[test]
fn warm_segment_candidate_traversal_short_circuits_and_polls() {
    use crate::store::history_query::{HistoryBound, HistoryQuery};

    let store = Store::in_memory(StoreOptions {
        change_log_segment_bytes: 64 << 20,
        ..Default::default()
    });
    let log = store.change_log().unwrap().clone();
    log.set_background(false);

    // Populate one warm/live segment directly so we get > CHECK_STRIDE commits quickly:
    // - 1,200 commits with rdf:type
    // - 1,100 commits with <urn:sparse> and <urn:other> (none with rdf:type)
    // - 1 commit with <urn:hit> and rdf:type
    let rdf_type = NamedNode::new_unchecked("http://www.w3.org/1999/02/22-rdf-syntax-ns#type");
    let hold_sets = NamedNode::new_unchecked("urn:x-sparkles:evidence:sourceHoldSets");
    let other_pred = NamedNode::new_unchecked("urn:other");
    let rdf_type_key: Arc<[u8]> = Arc::from(id::iri_key(rdf_type.as_str()));
    let other_pred_key: Arc<[u8]> = Arc::from(id::iri_key(other_pred.as_str()));
    let sparse_key: Arc<[u8]> = Arc::from(id::iri_key("urn:sparse"));
    let hit_key: Arc<[u8]> = Arc::from(id::iri_key("urn:hit"));
    let thing_key: Arc<[u8]> = Arc::from(id::iri_key("urn:Thing"));
    let default_g: Arc<[u8]> = Arc::from(&[][..]);

    let make_commit = |seq: u64| {
        Arc::new(ChangeCommit {
            seq,
            timestamp_ms: seq as i64,
            kind: CommitKind::Update,
            bulk: false,
            inserted: 1,
            deleted: 0,
            author: None,
            message: None,
        })
    };

    let mut seq = 0u64;
    {
        let mut inner = log.inner.lock();
        for i in 0..1_200u64 {
            seq += 1;
            let s: Arc<[u8]> = Arc::from(id::iri_key(&format!("urn:noise:{i}")));
            let q: QuadKey = [
                default_g.clone(),
                s,
                rdf_type_key.clone(),
                thing_key.clone(),
            ];
            log.append(
                &mut inner,
                Record::Changes(make_commit(seq), vec![(true, q)]),
            )
            .unwrap();
        }
        for i in 0..1_100u64 {
            seq += 1;
            let o: Arc<[u8]> = Arc::from(id::iri_key(&format!("urn:val:{i}")));
            let q: QuadKey = [
                default_g.clone(),
                sparse_key.clone(),
                other_pred_key.clone(),
                o,
            ];
            log.append(
                &mut inner,
                Record::Changes(make_commit(seq), vec![(true, q)]),
            )
            .unwrap();
        }
        seq += 1;
        let hit_q: QuadKey = [
            default_g.clone(),
            hit_key.clone(),
            rdf_type_key.clone(),
            thing_key.clone(),
        ];
        log.append(
            &mut inner,
            Record::Changes(make_commit(seq), vec![(true, hit_q)]),
        )
        .unwrap();
        assert_eq!(inner.segs.len(), 1);
        assert!(inner.segs[0].index.is_some());
    }
    let hit_seq = seq;

    // 1. Missing subject with frequent rdf:type short-circuits with tiny max_bytes
    //    (far below the ~4,800 bytes copying 1,200 rdf:type postings would require).
    for descending in [false, true] {
        let filter = LogFilter {
            keys: [
                None,
                Some(vec![id::iri_key("urn:missing")]),
                Some(vec![
                    id::iri_key(rdf_type.as_str()),
                    id::iri_key(hold_sets.as_str()),
                ]),
                None,
            ],
        };
        let budget = MemoryBudget::new(256);
        let mut visited = 0usize;
        let holes = log
            .scan(
                1,
                hit_seq,
                &filter,
                descending,
                true,
                true,
                Some(&budget),
                &mut || Ok(()),
                None,
                &mut |_, _, _| {
                    visited += 1;
                    Ok(true)
                },
            )
            .unwrap();
        assert!(holes.is_empty());
        assert_eq!(visited, 0);
        assert_eq!(budget.used(), 0);
    }

    // 2. Sparse matching subject with frequent rdf:type drives from the subject role
    //    without copying rdf:type's 1,200 postings.
    for descending in [false, true] {
        let filter = LogFilter {
            keys: [
                None,
                Some(vec![id::iri_key("urn:hit")]),
                Some(vec![
                    id::iri_key(rdf_type.as_str()),
                    id::iri_key(hold_sets.as_str()),
                ]),
                None,
            ],
        };
        let budget = MemoryBudget::new(2048);
        let mut found = Vec::new();
        log.scan(
            1,
            hit_seq,
            &filter,
            descending,
            true,
            true,
            Some(&budget),
            &mut || Ok(()),
            None,
            &mut |c, _, _| {
                found.push(c.seq);
                Ok(true)
            },
        )
        .unwrap();
        assert_eq!(found, [hit_seq]);
        assert_eq!(budget.used(), 0);
    }

    // 3. Multi-run merge across two predicates matches unfiltered order both ways.
    for descending in [false, true] {
        let filter = LogFilter {
            keys: [
                None,
                None,
                Some(vec![
                    id::iri_key(rdf_type.as_str()),
                    id::iri_key(other_pred.as_str()),
                ]),
                None,
            ],
        };
        let mut merged = Vec::new();
        log.scan(
            1_195,
            1_210,
            &filter,
            descending,
            true,
            true,
            Some(&MemoryBudget::new(1 << 20)),
            &mut || Ok(()),
            None,
            &mut |c, _, _| {
                merged.push(c.seq);
                Ok(true)
            },
        )
        .unwrap();
        let mut expected: Vec<u64> = (1_195..=1_210).collect();
        if descending {
            expected.reverse();
        }
        assert_eq!(merged, expected, "descending={descending}");
    }

    // 4. Cooperative polling inside candidate traversal stops at CHECK_STRIDE
    //    even when no record matches. Key cancellation to the 2nd CandidateCheck
    //    event (cand_steps == CHECK_STRIDE) rather than a raw poll counter.
    let filter = LogFilter {
        keys: [
            None,
            Some(vec![id::iri_key("urn:sparse")]),
            Some(vec![
                id::iri_key(rdf_type.as_str()),
                id::iri_key(hold_sets.as_str()),
            ]),
            None,
        ],
    };
    let candidate_checks = std::rc::Rc::new(Cell::new(0usize));
    let witness = candidate_checks.clone();
    let observer = open_tests::Observe::new(move |event| {
        if event == open_tests::Event::CandidateCheck {
            witness.set(witness.get() + 1);
        }
    });
    #[cfg(feature = "failpoints")]
    let (fp_candidate_checks, _fp_reset) = {
        use std::sync::atomic::AtomicUsize;
        struct ResetObserver;
        impl Drop for ResetObserver {
            fn drop(&mut self) {
                set_changelog_read_observer(None);
            }
        }
        let counts = Arc::new(AtomicUsize::new(0));
        let c = counts.clone();
        set_changelog_read_observer(Some(Arc::new(move |event| {
            if event == ChangeLogReadEvent::CandidateCheck {
                c.fetch_add(1, Ordering::SeqCst);
            }
        })));
        (counts, ResetObserver)
    };
    let mut visited = 0usize;
    let res = log.scan(
        1,
        hit_seq,
        &filter,
        false,
        true,
        true,
        Some(&MemoryBudget::new(4096)),
        &mut || {
            if candidate_checks.get() >= 2 {
                Err(Error::Cancelled)
            } else {
                Ok(())
            }
        },
        None,
        &mut |_, _, _| {
            visited += 1;
            Ok(true)
        },
    );
    drop(observer);
    #[cfg(feature = "failpoints")]
    drop(_fp_reset);
    assert!(matches!(res, Err(Error::Cancelled)), "{res:?}");
    assert_eq!(
        candidate_checks.get(),
        2,
        "expected cancellation on the 2nd CandidateCheck (cand_steps == CHECK_STRIDE)"
    );
    #[cfg(feature = "failpoints")]
    assert_eq!(
        fp_candidate_checks.load(Ordering::SeqCst),
        2,
        "expected failpoints CandidateCheck observer to observe the 2nd traversal stride"
    );
    assert_eq!(visited, 0);

    // Also exercise published_history_changes against the real HistoryQuery wrapper.
    let q = HistoryQuery {
        subjects: vec![Term::NamedNode(NamedNode::new_unchecked("urn:missing"))],
        predicates: vec![rdf_type, hold_sets],
        from: Some(HistoryBound::Commit(1)),
        to: Some(HistoryBound::Commit(hit_seq)),
        ..Default::default()
    };
    let res = log.query_with(&q, hit_seq, true, Some(256)).unwrap();
    assert!(res.changes.is_empty());
}

#[test]
fn cold_index_and_record_overlap_memory_budget() {
    use crate::store::history_query::{HistoryBound, HistoryQuery};
    use std::fmt::Write as _;

    let dir = tempfile::tempdir().unwrap();
    let opts = StoreOptions {
        change_log_segment_bytes: 768 << 10,
        ..Default::default()
    };
    let store = Store::open(dir.path(), opts).unwrap();
    store.change_log().unwrap().set_background(false);

    let mut triples = String::new();
    for i in 0..6_000 {
        writeln!(&mut triples, "<urn:pad{i}> <urn:p> {i} .").unwrap();
    }
    crate::sparql::update::update(
        &store,
        &format!("INSERT DATA {{ {triples} }}"),
        &Default::default(),
    )
    .unwrap();
    store.flush_change_log().unwrap();
    let c1 = store.head_commit().seq;

    let payload = "x".repeat(160 << 10);
    crate::sparql::update::update(
        &store,
        &format!("INSERT DATA {{ <urn:coldhit> <urn:p> \"{payload}\" . }}"),
        &Default::default(),
    )
    .unwrap();
    store.flush_change_log().unwrap();
    let c2 = store.head_commit().seq;

    let seal_payload = "s".repeat(512 << 10);
    crate::sparql::update::update(
        &store,
        &format!("INSERT DATA {{ <urn:seal> <urn:p> \"{seal_payload}\" . }}"),
        &Default::default(),
    )
    .unwrap();
    store.flush_change_log().unwrap();

    let log = store.change_log().unwrap().clone();
    let (seg0_idx_path, seg0_idx_len) = {
        let mut inner = log.inner.lock();
        assert!(inner.segs[0].sealed, "segment 0 must be sealed");
        assert!(
            inner.segs[0].first <= c1 && inner.segs[0].last >= c2,
            "c1={c1} and c2={c2} must share sealed segment 0 ({}..={})",
            inner.segs[0].first,
            inner.segs[0].last
        );
        inner.cache.clear();
        let path = inner.segs[0].idx_path().unwrap();
        let len = path.metadata().unwrap().len();
        (path, len)
    };
    let raw_bytes = std::fs::read(&seg0_idx_path).unwrap();
    let seg0_decoded_bytes = {
        let (_, _, ix) = SegIndex::decode(&raw_bytes, log.dataset_id()).unwrap();
        arc_slice_bytes(std::mem::size_of::<SegIndex>())
            + (ix.recs.len() as u64) * (std::mem::size_of::<RecEntry>() as u64)
            + (ix.postings.len() as u64) * (std::mem::size_of::<(u64, u32)>() as u64)
    };
    let limit = (seg0_idx_len + seg0_decoded_bytes).max(360 << 10) + (24 << 10);
    assert!(
        seg0_decoded_bytes + (320 << 10) > limit,
        "decoded index ({seg0_decoded_bytes}) + record peak (~320 KiB) must exceed limit ({limit})"
    );

    for no_wait in [true, false] {
        // 1. Cold index decode alone fits limit, and bounded scans leave the shared cache empty.
        log.inner.lock().cache.clear();
        let q_missing = HistoryQuery {
            subjects: vec![Term::NamedNode(NamedNode::new_unchecked("urn:missing"))],
            from: Some(HistoryBound::Commit(c1)),
            to: Some(HistoryBound::Commit(c2)),
            ..Default::default()
        };
        let ok = if no_wait {
            store.try_published_history_changes(&q_missing, limit)
        } else {
            store.published_history_changes(&q_missing, limit)
        }
        .unwrap();
        assert!(ok.changes.is_empty(), "no_wait={no_wait}");
        assert!(
            log.inner.lock().cache.is_empty(),
            "no_wait={no_wait}: bounded cold scan must not insert decoded index into shared cache"
        );

        // 2. Matching record alone (with warm index loaded by an unbounded scan) fits limit.
        store.history_changes(&q_missing).unwrap();
        assert!(!log.inner.lock().cache.is_empty());
        let q_hit = HistoryQuery {
            subjects: vec![Term::NamedNode(NamedNode::new_unchecked("urn:coldhit"))],
            from: Some(HistoryBound::Commit(c2)),
            to: Some(HistoryBound::Commit(c2)),
            ..Default::default()
        };
        let ok = if no_wait {
            store.try_published_history_changes(&q_hit, limit)
        } else {
            store.published_history_changes(&q_hit, limit)
        }
        .unwrap();
        assert_eq!(ok.changes.len(), 1, "no_wait={no_wait}");

        // 3. Cold index + matching record live overlap exceeds limit and is refused.
        log.inner.lock().cache.clear();
        let res = if no_wait {
            store.try_published_history_changes(&q_hit, limit)
        } else {
            store.published_history_changes(&q_hit, limit)
        };
        assert!(
            matches!(res, Err(Error::BudgetExceeded(_))),
            "no_wait={no_wait}: expected cold index + record live overlap refusal, got {res:?}"
        );
        assert!(
            log.inner.lock().cache.is_empty(),
            "no_wait={no_wait}: failed bounded cold scan must leave shared cache empty"
        );
    }
}

#[test]
fn time_bound_cold_sidecar_memory_budget() {
    use crate::store::history_query::{HistoryBound, HistoryQuery};
    use std::fmt::Write as _;
    use std::rc::Rc;

    let dir = tempfile::tempdir().unwrap();
    let opts = StoreOptions {
        change_log_segment_bytes: 768 << 10,
        ..Default::default()
    };
    let store = Store::open(dir.path(), opts).unwrap();
    store.change_log().unwrap().set_background(false);

    let mut triples = String::new();
    for i in 0..6_000 {
        writeln!(&mut triples, "<urn:pad{i}> <urn:p> {i} .").unwrap();
    }
    crate::sparql::update::update(
        &store,
        &format!("INSERT DATA {{ {triples} }}"),
        &Default::default(),
    )
    .unwrap();
    store.flush_change_log().unwrap();
    let c1 = store.head_commit().seq;

    let payload = "x".repeat(160 << 10);
    crate::sparql::update::update(
        &store,
        &format!("INSERT DATA {{ <urn:coldhit> <urn:p> \"{payload}\" . }}"),
        &Default::default(),
    )
    .unwrap();
    store.flush_change_log().unwrap();
    let c2_commit = store.head_commit();
    let c2 = c2_commit.seq;
    let c2_ts = c2_commit.timestamp_ms;

    let seal_payload = "s".repeat(512 << 10);
    crate::sparql::update::update(
        &store,
        &format!("INSERT DATA {{ <urn:seal> <urn:p> \"{seal_payload}\" . }}"),
        &Default::default(),
    )
    .unwrap();
    store.flush_change_log().unwrap();

    let log = store.change_log().unwrap().clone();
    let (seg0_idx_path, seg0_idx_len) = {
        let mut inner = log.inner.lock();
        assert!(inner.segs[0].sealed, "segment 0 must be sealed");
        assert!(
            inner.segs[0].first <= c1 && inner.segs[0].last >= c2,
            "c1={c1} and c2={c2} must share sealed segment 0 ({}..={})",
            inner.segs[0].first,
            inner.segs[0].last
        );
        inner.cache.clear();
        let path = inner.segs[0].idx_path().unwrap();
        let len = path.metadata().unwrap().len();
        (path, len)
    };
    let raw_bytes = std::fs::read(&seg0_idx_path).unwrap();
    let seg0_decoded_bytes = {
        let (_, _, ix) = SegIndex::decode(&raw_bytes, log.dataset_id()).unwrap();
        arc_slice_bytes(std::mem::size_of::<SegIndex>())
            + (ix.recs.len() as u64) * (std::mem::size_of::<RecEntry>() as u64)
            + (ix.postings.len() as u64) * (std::mem::size_of::<(u64, u32)>() as u64)
    };

    let q_missing = HistoryQuery {
        subjects: vec![Term::NamedNode(NamedNode::new_unchecked("urn:missing"))],
        from: Some(HistoryBound::Time(c2_ts)),
        to: Some(HistoryBound::Time(c2_ts)),
        ..Default::default()
    };
    let q_hit = HistoryQuery {
        subjects: vec![Term::NamedNode(NamedNode::new_unchecked("urn:coldhit"))],
        from: Some(HistoryBound::Time(c2_ts)),
        to: Some(HistoryBound::Time(c2_ts)),
        ..Default::default()
    };

    // 1. Cap smaller than the cold sidecar refuses before reading raw chunks and leaves cache empty.
    let tiny_limit = seg0_idx_len / 2;
    log.inner.lock().cache.clear();
    let stats = Rc::new(Cell::new((0usize, 0usize)));
    let witness = stats.clone();
    let observer = open_tests::Observe::new(move |event| {
        let (mut chunks, mut decodes) = witness.get();
        match event {
            open_tests::Event::IndexReadChunk => chunks += 1,
            open_tests::Event::IndexRecords => decodes += 1,
            _ => {}
        }
        witness.set((chunks, decodes));
    });
    let res = store.published_history_changes(&q_missing, tiny_limit);
    drop(observer);
    assert!(
        matches!(res, Err(Error::BudgetExceeded(_))),
        "expected cold sidecar refusal under tiny time-bound cap, got {res:?}"
    );
    assert_eq!(
        stats.get(),
        (0, 0),
        "sidecar larger than cap must fail before reading chunks or decoding"
    );
    assert!(
        log.inner.lock().cache.is_empty(),
        "refused time-bound lookup must leave shared cache empty"
    );

    // 2. Cap fitting raw sidecar length but not raw + decoded refuses before decoding and leaves cache empty.
    let len_only_limit = seg0_idx_len + 16_384;
    assert!(seg0_idx_len + seg0_decoded_bytes > len_only_limit);
    log.inner.lock().cache.clear();
    let stats = Rc::new(Cell::new((0usize, 0usize)));
    let witness = stats.clone();
    let observer = open_tests::Observe::new(move |event| {
        let (mut chunks, mut decodes) = witness.get();
        match event {
            open_tests::Event::IndexReadChunk => chunks += 1,
            open_tests::Event::IndexRecords => decodes += 1,
            _ => {}
        }
        witness.set((chunks, decodes));
    });
    let res = store.published_history_changes(&q_missing, len_only_limit);
    drop(observer);
    assert!(
        matches!(res, Err(Error::BudgetExceeded(_))),
        "expected raw + decoded refusal under time-bound cap, got {res:?}"
    );
    let (chunks, decodes) = stats.get();
    assert!(chunks > 0, "file length fit cap so raw read should proceed");
    assert_eq!(
        decodes, 0,
        "decoded index must be refused before allocating entries"
    );
    assert!(
        log.inner.lock().cache.is_empty(),
        "refused time-bound decode must leave shared cache empty"
    );

    // 3. Cap fitting cold index succeeds for missing subject while leaving shared cache empty.
    let limit = (seg0_idx_len + seg0_decoded_bytes).max(360 << 10) + (24 << 10);
    assert!(
        seg0_decoded_bytes + (320 << 10) > limit,
        "decoded index ({seg0_decoded_bytes}) + record peak (~320 KiB) must exceed limit ({limit})"
    );
    log.inner.lock().cache.clear();
    let ok = store.published_history_changes(&q_missing, limit).unwrap();
    assert!(ok.changes.is_empty());
    assert!(
        log.inner.lock().cache.is_empty(),
        "budgeted time-bound lookup and scan must leave shared cache empty"
    );

    // 4. Cold index + matching record overlap is still refused under time bounds because
    //    timestamp resolution did not populate the shared cache.
    log.inner.lock().cache.clear();
    let res = store.published_history_changes(&q_hit, limit);
    assert!(
        matches!(res, Err(Error::BudgetExceeded(_))),
        "expected cold index + record overlap refusal under time bounds, got {res:?}"
    );
    assert!(
        log.inner.lock().cache.is_empty(),
        "failed time-bound overlap scan must leave shared cache empty"
    );

    // 5. Once warmed by an unbounded scan, the same time-bound query fits `limit`.
    store.history_changes(&q_missing).unwrap();
    assert!(!log.inner.lock().cache.is_empty());
    let ok = store.published_history_changes(&q_hit, limit).unwrap();
    assert_eq!(ok.changes.len(), 1);
}

#[test]
fn hole_normalization_polls_and_checks_before_return() {
    let store = Store::in_memory(StoreOptions {
        change_log_segment_bytes: 64 << 20,
        ..Default::default()
    });
    let log = store.change_log().unwrap().clone();
    log.set_background(false);

    let default_g: Arc<[u8]> = Arc::from(&[][..]);
    let pred_key: Arc<[u8]> = Arc::from(id::iri_key("urn:p"));
    let val_key: Arc<[u8]> = Arc::from(id::iri_key("urn:v"));

    // 5,000 alternating Changes/Summary commits -> 2,500 non-adjacent Bulk holes
    // (1,250 swaps in descending reverse, exceeding CHECK_STRIDE = 1,024),
    // followed by two adjacent Bulk commits and a trailing Gap commit.
    let mut seq = 0u64;
    {
        let mut inner = log.inner.lock();
        for i in 0..2_500u64 {
            seq += 1;
            let s: Arc<[u8]> = Arc::from(id::iri_key(&format!("urn:s:{i}")));
            let q: QuadKey = [default_g.clone(), s, pred_key.clone(), val_key.clone()];
            let c = Arc::new(ChangeCommit {
                seq,
                timestamp_ms: seq as i64,
                kind: CommitKind::Update,
                bulk: false,
                inserted: 1,
                deleted: 0,
                author: None,
                message: None,
            });
            log.append(&mut inner, Record::Changes(c, vec![(true, q)]))
                .unwrap();
            seq += 1;
            let summary = Arc::new(ChangeCommit {
                seq,
                timestamp_ms: seq as i64,
                kind: CommitKind::Update,
                bulk: true,
                inserted: 1,
                deleted: 0,
                author: None,
                message: None,
            });
            log.append(&mut inner, Record::Summary(summary)).unwrap();
        }
        // Adjacent bulk summary merges with seq 5,000.
        seq += 1;
        let adjacent_bulk = Arc::new(ChangeCommit {
            seq,
            timestamp_ms: seq as i64,
            kind: CommitKind::Update,
            bulk: true,
            inserted: 1,
            deleted: 0,
            author: None,
            message: None,
        });
        log.append(&mut inner, Record::Summary(adjacent_bulk))
            .unwrap();
        // Trailing gap record merges with to > newest gap.
        let gap_from = seq + 1;
        seq += 3;
        log.append(
            &mut inner,
            Record::Gap {
                from: gap_from,
                through: seq,
            },
        )
        .unwrap();
    }
    let head = seq;
    let filter = LogFilter {
        keys: [None, Some(vec![id::iri_key("urn:missing")]), None, None],
    };

    // 1. Ascending and descending produce identical normalized holes including merges.
    let asc = log
        .scan(
            1,
            head + 5,
            &filter,
            false,
            true,
            true,
            Some(&MemoryBudget::new(1 << 20)),
            &mut || Ok(()),
            None,
            &mut |_, _, _| Ok(true),
        )
        .unwrap();
    let desc = log
        .scan(
            1,
            head + 5,
            &filter,
            true,
            true,
            true,
            Some(&MemoryBudget::new(1 << 20)),
            &mut || Ok(()),
            None,
            &mut |_, _, _| Ok(true),
        )
        .unwrap();
    assert_eq!(asc, desc);
    assert_eq!(asc.len(), 2_501);
    assert_eq!(
        asc[2_499],
        Unrecorded {
            from: 5_000,
            to: 5_001,
            reason: UnrecordedReason::Bulk,
        }
    );
    assert_eq!(
        asc[2_500],
        Unrecorded {
            from: 5_002,
            to: head + 5,
            reason: UnrecordedReason::Gap,
        }
    );

    // 2. Cancellation and deadline expiration right after hole collection completes
    //    must stop before returning from scan (both ascending and descending).
    for descending in [false, true] {
        for use_deadline in [false, true] {
            let mut polls = 0usize;
            let mut armed = false;
            let mut deadline: Option<Instant> = None;
            let res = log.scan(
                1,
                head,
                &filter,
                descending,
                true,
                true,
                Some(&MemoryBudget::new(1 << 20)),
                &mut || {
                    polls += 1;
                    if let Some(limit) = deadline {
                        if Instant::now() >= limit {
                            return Err(Error::Timeout);
                        }
                    } else if armed {
                        return Err(Error::Cancelled);
                    }
                    // Polls: 1=entry, 2=post-lock, 3=seg, 4..7=hole@1024..4096, 8=role0.
                    // Trigger stop right after hole collection finishes on role0.
                    if polls == 8 {
                        if use_deadline {
                            let d = Instant::now() + Duration::from_millis(2);
                            while Instant::now() < d {
                                std::thread::sleep(Duration::from_millis(1));
                            }
                            deadline = Some(d);
                        } else {
                            armed = true;
                        }
                    }
                    Ok(())
                },
                None,
                &mut |_, _, _| Ok(true),
            );
            if use_deadline {
                assert!(
                    matches!(res, Err(Error::Timeout)),
                    "descending={descending}: expected Timeout before return, got {res:?}"
                );
            } else {
                assert!(
                    matches!(res, Err(Error::Cancelled)),
                    "descending={descending}: expected Cancelled before return, got {res:?}"
                );
            }
        }
    }

    // 3. End-to-end scan poll accounting distinguishes reverse stride and final pre-return checks.
    //    Ascending polls: 1..8 up to role0, 9=finish entry, 10=finish final.
    //    Descending polls: 1..8 up to role0, 9=finish entry, 10=reverse@CHECK_STRIDE, 11=finish final.
    let mut asc_total_polls = 0usize;
    log.scan(
        1,
        head,
        &filter,
        false,
        true,
        true,
        Some(&MemoryBudget::new(1 << 20)),
        &mut || {
            asc_total_polls += 1;
            Ok(())
        },
        None,
        &mut |_, _, _| Ok(true),
    )
    .unwrap();
    let mut desc_total_polls = 0usize;
    log.scan(
        1,
        head,
        &filter,
        true,
        true,
        true,
        Some(&MemoryBudget::new(1 << 20)),
        &mut || {
            desc_total_polls += 1;
            Ok(())
        },
        None,
        &mut |_, _, _| Ok(true),
    )
    .unwrap();
    assert_eq!(asc_total_polls, 10);
    assert_eq!(desc_total_polls, 11);

    // Letting entry and reverse stride checks pass still cancels on the final pre-return check.
    for (descending, stop_at) in [
        (false, asc_total_polls),
        (true, desc_total_polls - 1),
        (true, desc_total_polls),
    ] {
        let mut polls = 0usize;
        let res = log.scan(
            1,
            head,
            &filter,
            descending,
            true,
            true,
            Some(&MemoryBudget::new(1 << 20)),
            &mut || {
                polls += 1;
                if polls >= stop_at {
                    Err(Error::Cancelled)
                } else {
                    Ok(())
                }
            },
            None,
            &mut |_, _, _| Ok(true),
        );
        assert!(
            matches!(res, Err(Error::Cancelled)),
            "descending={descending} stop_at={stop_at}: {res:?}"
        );
        assert_eq!(polls, stop_at);
    }

    // 4. Directly exercise `reverse_holes_checked` with >1 stride of work (2 stride polls)
    //    and ordered `HoleCollector::finish` entry, mid-reverse, and final pre-return checks.
    let rev_len = 2 * (2 * CHECK_STRIDE + 50);
    let desc_holes: Vec<Unrecorded> = (0..rev_len as u64)
        .rev()
        .map(|idx| Unrecorded {
            from: idx * 2 + 1,
            to: idx * 2 + 1,
            reason: UnrecordedReason::Bulk,
        })
        .collect();
    let asc_holes: Vec<Unrecorded> = desc_holes.iter().copied().rev().collect();

    let mut rev_ok = desc_holes.clone();
    let mut rev_polls = 0usize;
    reverse_holes_checked(&mut rev_ok, true, &mut || {
        rev_polls += 1;
        Ok(())
    })
    .unwrap();
    assert_eq!(rev_ok, asc_holes);
    assert_eq!(
        rev_polls, 2,
        "expected two reverse stride polls for {rev_len} holes"
    );

    for (stop_poll, checked_idx) in [(1usize, CHECK_STRIDE), (2usize, 2 * CHECK_STRIDE)] {
        let mut partial = desc_holes.clone();
        let mut polls = 0usize;
        let err = reverse_holes_checked(&mut partial, true, &mut || {
            polls += 1;
            if polls >= stop_poll {
                Err(Error::Cancelled)
            } else {
                Ok(())
            }
        });
        assert!(matches!(err, Err(Error::Cancelled)), "{err:?}");
        assert_eq!(polls, stop_poll);
        assert_eq!(
            partial[checked_idx - 1],
            asc_holes[checked_idx - 1],
            "swaps before poll {stop_poll} must have run"
        );
        assert_eq!(
            partial[checked_idx], desc_holes[checked_idx],
            "cancellation at poll {stop_poll} must stop before swap {checked_idx}"
        );
    }

    let mut desc_collector = HoleCollector::new(None, true);
    for &h in &desc_holes {
        desc_collector.push(h).unwrap();
    }
    assert!(desc_collector.ordered);
    let mut desc_finish_polls = 0usize;
    let desc_got = desc_collector
        .finish(true, &mut || {
            desc_finish_polls += 1;
            Ok(())
        })
        .unwrap();
    assert_eq!(desc_got, asc_holes);
    assert_eq!(
        desc_finish_polls,
        1 + rev_polls + 1,
        "ordered descending finish must poll entry + reverse strides + final"
    );

    for stop_at in [1usize, 2, 3, desc_finish_polls] {
        let mut c = HoleCollector::new(None, true);
        for &h in &desc_holes {
            c.push(h).unwrap();
        }
        let mut polls = 0usize;
        let err = c.finish(true, &mut || {
            polls += 1;
            if polls >= stop_at {
                Err(Error::Cancelled)
            } else {
                Ok(())
            }
        });
        assert!(
            matches!(err, Err(Error::Cancelled)),
            "descending finish stop_at={stop_at}: {err:?}"
        );
        assert_eq!(polls, stop_at);
    }

    let mut asc_collector = HoleCollector::new(None, false);
    for &h in &asc_holes {
        asc_collector.push(h).unwrap();
    }
    assert!(asc_collector.ordered);
    let mut asc_finish_polls = 0usize;
    let asc_got = asc_collector
        .finish(true, &mut || {
            asc_finish_polls += 1;
            Ok(())
        })
        .unwrap();
    assert_eq!(asc_got, asc_holes);
    assert_eq!(
        asc_finish_polls, 2,
        "ordered ascending finish must poll entry and final pre-return checks"
    );
    for stop_at in [1usize, 2] {
        let mut c = HoleCollector::new(None, false);
        for &h in &asc_holes {
            c.push(h).unwrap();
        }
        let mut polls = 0usize;
        let err = c.finish(true, &mut || {
            polls += 1;
            if polls >= stop_at {
                Err(Error::Cancelled)
            } else {
                Ok(())
            }
        });
        assert!(
            matches!(err, Err(Error::Cancelled)),
            "ascending finish stop_at={stop_at}: {err:?}"
        );
        assert_eq!(polls, stop_at);
    }

    // 5. Directly exercise `sort_holes_checked` and `dedup_holes_checked` with >1 stride of work,
    //    and verify unordered `HoleCollector::finish` polls entry + sort + dedup + final.
    let mut raw = Vec::new();
    for i in (0..2_500u64).rev() {
        raw.push(Unrecorded {
            from: i * 3 + 1,
            to: i * 3 + 1,
            reason: UnrecordedReason::Bulk,
        });
        if i % 5 == 0 {
            raw.push(Unrecorded {
                from: i * 3 + 2,
                to: i * 3 + 2,
                reason: UnrecordedReason::Bulk,
            });
        }
    }
    assert_eq!(raw.len(), 3_000);
    let mut expected_sorted = raw.clone();
    expected_sorted.sort_unstable_by_key(|h| (h.from, h.reason as u8, h.to));
    let mut expected = expected_sorted.clone();
    expected.dedup_by(|b, a| {
        if a.reason == b.reason && b.from <= a.to + 1 {
            a.to = a.to.max(b.to);
            true
        } else {
            false
        }
    });

    let mut sorted = raw.clone();
    let mut sort_polls = 0usize;
    sort_holes_checked(&mut sorted, true, &mut || {
        sort_polls += 1;
        Ok(())
    })
    .unwrap();
    assert_eq!(sorted, expected_sorted);
    assert!(
        sort_polls > 1,
        "expected >1 heapsort stride poll, got {sort_polls}"
    );
    let mut sort_cancel_buf = raw.clone();
    let mut sort_cancel_polls = 0usize;
    let sort_err = sort_holes_checked(&mut sort_cancel_buf, true, &mut || {
        sort_cancel_polls += 1;
        if sort_cancel_polls >= 2 {
            Err(Error::Cancelled)
        } else {
            Ok(())
        }
    });
    assert!(matches!(sort_err, Err(Error::Cancelled)), "{sort_err:?}");
    assert_eq!(sort_cancel_polls, 2);

    let mut deduped = expected_sorted.clone();
    let mut dedup_polls = 0usize;
    dedup_holes_checked(&mut deduped, true, &mut || {
        dedup_polls += 1;
        Ok(())
    })
    .unwrap();
    assert_eq!(deduped, expected);
    assert_eq!(
        dedup_polls,
        2,
        "expected two dedup stride polls for {} sorted holes",
        expected_sorted.len()
    );
    for stop_poll in [1usize, 2] {
        let mut partial = expected_sorted.clone();
        let mut polls = 0usize;
        let err = dedup_holes_checked(&mut partial, true, &mut || {
            polls += 1;
            if polls >= stop_poll {
                Err(Error::Cancelled)
            } else {
                Ok(())
            }
        });
        assert!(matches!(err, Err(Error::Cancelled)), "{err:?}");
        assert_eq!(polls, stop_poll);
        assert_eq!(
            partial.len(),
            expected_sorted.len(),
            "mid-dedup cancellation at poll {stop_poll} must stop before truncate"
        );
    }

    let mut collector = HoleCollector::new(None, false);
    for &h in &raw {
        collector.push(h).unwrap();
    }
    assert!(!collector.ordered);
    let mut norm_polls = 0usize;
    let got = collector
        .finish(true, &mut || {
            norm_polls += 1;
            Ok(())
        })
        .unwrap();
    assert_eq!(got, expected);
    assert_eq!(
        norm_polls,
        1 + sort_polls + dedup_polls + 1,
        "unordered finish must poll entry + sort strides + dedup strides + final"
    );

    for stop_at in [
        1usize,
        1 + 2,
        1 + sort_polls + 1,
        1 + sort_polls + dedup_polls,
        norm_polls,
    ] {
        let mut cancel_collector = HoleCollector::new(None, false);
        for &h in &raw {
            cancel_collector.push(h).unwrap();
        }
        let mut cancel_polls = 0usize;
        let cancelled = cancel_collector.finish(true, &mut || {
            cancel_polls += 1;
            if cancel_polls >= stop_at {
                Err(Error::Cancelled)
            } else {
                Ok(())
            }
        });
        assert!(
            matches!(cancelled, Err(Error::Cancelled)),
            "unordered finish stop_at={stop_at}: {cancelled:?}"
        );
        assert_eq!(cancel_polls, stop_at);
    }
}

#[test]
fn unified_changelog_decoder_and_settings_parity_across_controls() {
    use crate::history::{HistoryOptions, ReadLimit};
    use crate::store::cold::ColdBudget;
    use std::sync::atomic::AtomicBool;

    // 1. Settings parity between Unlimited and ColdBudget, plus tight-budget refusal
    //    and uncapped cancellation/timeout enforcement.
    let dir = tempfile::tempdir().unwrap();
    let wanted = ChangeLogSettings {
        enabled: Some(true),
        keep_commits: Some(42),
        keep_age_ms: Some(60_000),
        max_bytes: Some(8 << 20),
    };
    write_settings(dir.path(), &wanted).unwrap();
    assert_eq!(
        read_settings_with(dir.path(), &mut Unlimited).unwrap(),
        wanted
    );

    let options = HistoryOptions::default();
    let mut budget = ColdBudget::new(ReadLimit {
        options: &options,
        memory: Some(1 << 20),
        held: 0,
    })
    .unwrap();
    assert_eq!(read_settings_with(dir.path(), &mut budget).unwrap(), wanted);
    assert_eq!(budget.used(), 0);

    let mut tiny = ColdBudget::new(ReadLimit {
        options: &options,
        memory: Some(16),
        held: 0,
    })
    .unwrap();
    assert!(matches!(
        read_settings_with(dir.path(), &mut tiny),
        Err(Error::BudgetExceeded(_))
    ));
    assert_eq!(tiny.used(), 0);

    let cancel = Arc::new(AtomicBool::new(false));
    let cancel_opts = HistoryOptions {
        cancel: Some(cancel.clone()),
        deadline: None,
    };
    let mut uncapped_cancel = ColdBudget::new(ReadLimit {
        options: &cancel_opts,
        memory: None,
        held: 0,
    })
    .unwrap();
    cancel.store(true, Ordering::Relaxed);
    assert!(matches!(
        read_settings_with(dir.path(), &mut uncapped_cancel),
        Err(Error::Cancelled)
    ));
    assert_eq!(uncapped_cancel.used(), 0);

    let deadline = Instant::now() + Duration::from_millis(20);
    let expired_opts = HistoryOptions {
        cancel: None,
        deadline: Some(deadline),
    };
    let mut uncapped_timeout = ColdBudget::new(ReadLimit {
        options: &expired_opts,
        memory: None,
        held: 0,
    })
    .unwrap();
    while Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(matches!(
        read_settings_with(dir.path(), &mut uncapped_timeout),
        Err(Error::Timeout)
    ));
    assert_eq!(uncapped_timeout.used(), 0);

    // 2. Unified record decoder, framing, payload, and hole helpers agree between
    //    Unlimited and checked Control carriers and honour cancellation/timeouts.
    let meta = Arc::new(ChangeCommit {
        seq: 7,
        timestamp_ms: 123_456,
        kind: CommitKind::Update,
        bulk: false,
        inserted: 1,
        deleted: 0,
        author: Some(Arc::from("alice")),
        message: Some(Arc::from("unified codec")),
    });
    let quad: QuadKey = [b"".as_slice(), b"<urn:s>", b"<urn:p>", b"\"obj\""].map(Arc::from);
    let wire = encode(&Record::Changes(meta.clone(), vec![(true, quad.clone())]));

    let mut ok = || Ok(());
    let (u_body, u_next) = frame_with(&wire, 0, &Unlimited).unwrap().unwrap();
    let (c_body, c_next) = frame_with(&wire, 0, &FnMutControl::new(&mut ok))
        .unwrap()
        .unwrap();
    assert_eq!((u_body, u_next), (c_body, c_next));

    let u_rec = decode_record_with(u_body, &Unlimited, OwnedRecordSink::default())
        .unwrap()
        .unwrap();
    let mut ok = || Ok(());
    let c_rec = decode_record_with(
        c_body,
        &FnMutControl::new(&mut ok),
        OwnedRecordSink::default(),
    )
    .unwrap()
    .unwrap();
    match (u_rec, c_rec) {
        (Record::Changes(um, uc), Record::Changes(cm, cc)) => {
            assert_eq!(um, cm);
            assert_eq!(uc, cc);
        }
        _ => panic!("expected changes records"),
    }

    let mut cancel_fn = || Err(Error::Cancelled);
    assert!(matches!(
        frame_with(&wire, 0, &FnMutControl::new(&mut cancel_fn)),
        Err(Error::Cancelled)
    ));
    let mut timeout_fn = || Err(Error::Timeout);
    assert!(matches!(
        decode_record_with(
            u_body,
            &FnMutControl::new(&mut timeout_fn),
            OwnedRecordSink::default(),
        ),
        Err(Error::Timeout)
    ));
}

fn bulk_history_merges_many_batches_without_losing_duplicates_or_order_on_reopen(
    options: fn() -> StoreOptions,
) {
    let root = tempfile::tempdir().unwrap();
    let opts = StoreOptions {
        bulk_threshold: 1,
        change_log_bulk_max_quads: 10_000,
        ..options()
    };
    let store = Store::open(root.path(), opts.clone()).unwrap();
    let rows = |start, end| {
        (start..end)
            .rev()
            .map(|i| format!("<urn:s{i:05}> <urn:p> <urn:o> .\n"))
            .collect::<String>()
    };
    store.load(&[history_source(&rows(0, 2000))]).unwrap();
    // Only the candidates fit the cap, and a reader forces the builder tap.
    let body = rows(1500, 10_500) + &rows(5000, 5500);
    let source = Source::from_reader(
        std::io::Cursor::new(body.into_bytes()),
        crate::io::RdfFormat::NTriples,
        None,
    );
    assert_eq!(store.load(&[source]).unwrap(), 8500);
    store.flush_change_log().unwrap();
    drop(store);
    let store = Store::open(root.path(), opts).unwrap();
    let mut seen = 0;
    store
        .change_log()
        .unwrap()
        .commits(2, 2, &mut || Ok(()), &mut |record| {
            let LogCommit::Changes(_, changes) = record else {
                panic!("missing bulk detail")
            };
            for (add, key) in changes {
                assert!(add);
                assert_eq!(&*key[1], format!("<urn:s{:05}", 2000 + seen).as_bytes());
                seen += 1;
            }
            Ok(true)
        })
        .unwrap();
    assert_eq!(seen, 8500);
}

crate::store::for_each_layout!(
    bulk_history_merges_many_batches_without_losing_duplicates_or_order_on_reopen
);
