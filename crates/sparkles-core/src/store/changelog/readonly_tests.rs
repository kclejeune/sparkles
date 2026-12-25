use super::*;
use crate::history::{HistoryOptions, ReadLimit};
use std::sync::atomic::{AtomicBool, Ordering};

fn history_fixture() -> (tempfile::TempDir, Store) {
    let root = tempfile::tempdir().unwrap();
    let store = Store::open(
        root.path(),
        StoreOptions {
            build: crate::builder::BuildOptions {
                threads: 1,
                ..Default::default()
            },
            change_log_segment_bytes: 4096,
            bulk_threshold: 0,
            change_log_bulk_max_quads: 0,
            ..Default::default()
        },
    )
    .unwrap();
    store.change_log().unwrap().set_background(false);
    store
        .set_change_log_settings(ChangeLogSettings {
            enabled: Some(false),
            ..Default::default()
        })
        .unwrap();
    for n in 1..=8 {
        crate::sparql::update::update(
            &store,
            &format!("INSERT DATA {{<urn:lost:{n}> <urn:p> {n}}}"),
            &Default::default(),
        )
        .unwrap();
    }
    store
        .set_change_log_settings(ChangeLogSettings::default())
        .unwrap();
    crate::sparql::update::update(
        &store,
        &format!(
            "INSERT DATA {{<urn:after:9> <urn:p> \"{}\"}}",
            "x".repeat(5000)
        ),
        &Default::default(),
    )
    .unwrap();
    crate::sparql::update::update(
        &store,
        "INSERT DATA {<urn:after:10> <urn:p> 10}",
        &Default::default(),
    )
    .unwrap();
    store
        .load(&[crate::io::Source::from_bytes(
            (0..32)
                .map(|n| format!("<urn:bulk:{n}> <urn:p> {n} .\n"))
                .collect::<String>()
                .into_bytes(),
            crate::io::RdfFormat::Turtle,
            None,
        )])
        .unwrap();
    crate::sparql::update::update(
        &store,
        "INSERT DATA {<urn:after:12> <urn:p> 12}",
        &Default::default(),
    )
    .unwrap();
    store.flush_change_log().unwrap();
    assert_eq!(store.head_commit().seq, 12);
    let summary = store
        .history_changes(&crate::store::HistoryQuery {
            from: Some(crate::store::HistoryBound::Commit(11)),
            to: Some(crate::store::HistoryBound::Commit(11)),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(
        summary.unrecorded.as_slice(),
        [Unrecorded {
            from: 11,
            to: 11,
            reason: UnrecordedReason::Bulk
        }]
    );
    (root, store)
}

fn log_bytes(root: &Path) -> std::collections::BTreeMap<std::ffi::OsString, Vec<u8>> {
    std::fs::read_dir(root.join(CHANGES_DIR))
        .unwrap()
        .map(|entry| {
            let entry = entry.unwrap();
            (entry.file_name(), std::fs::read(entry.path()).unwrap())
        })
        .collect()
}

#[test]
fn readonly_scans_match_ordinary_gap_summary_filters_limits_and_time_bounds() {
    let (root, store) = history_fixture();
    let normal = store.change_log().unwrap();
    let before = log_bytes(root.path());
    let options = HistoryOptions::default();
    for through in [6, 10, 12] {
        let mut budget = ColdBudget::new(ReadLimit {
            options: &options,
            memory: Some(16 << 20),
            held: 0,
        })
        .unwrap();
        let loaded =
            ReadOnlyLog::capture(root.path(), normal.dataset_id(), through, 12, &mut budget)
                .unwrap();
        let reader = &loaded.value;
        for descending in [false, true] {
            for unrelated in [false, true] {
                for limit in [None, Some(1)] {
                    for (from, to) in [
                        (0, 2),
                        (4, 6),
                        (8, 11),
                        (9, 12),
                        (11, 11),
                        (12, 12),
                        (13, 15),
                        (8, 7),
                    ] {
                        let filter = LogFilter {
                            keys: [
                                None,
                                None,
                                unrelated.then(|| vec![crate::id::iri_key("urn:unmatched")]),
                                None,
                            ],
                        };
                        let mut expected = Vec::new();
                        let holes = normal
                            .scan(
                                from,
                                to.min(through),
                                &filter,
                                descending,
                                true,
                                false,
                                None,
                                &mut || Ok(()),
                                None,
                                &mut |meta, add, quad| {
                                    expected.push((
                                        meta.seq,
                                        meta.timestamp_ms,
                                        meta.kind,
                                        add,
                                        quad.clone(),
                                    ));
                                    Ok(limit.is_none_or(|count| expected.len() < count))
                                },
                            )
                            .unwrap();
                        let mut actual = Vec::new();
                        let actual_holes = reader
                            .scan(
                                from,
                                to,
                                &filter,
                                descending,
                                None,
                                &mut || Ok(()),
                                &mut |meta, add, quad| {
                                    actual.push((
                                        meta.seq,
                                        meta.timestamp_ms,
                                        meta.kind,
                                        add,
                                        quad.clone(),
                                    ));
                                    Ok(limit.is_none_or(|count| actual.len() < count))
                                },
                            )
                            .unwrap();
                        assert_eq!(
                            actual, expected,
                            "rows through={through} range={from}..{to} descending={descending} unrelated={unrelated} limit={limit:?}"
                        );
                        assert_eq!(
                            actual_holes, holes,
                            "holes through={through} range={from}..{to} descending={descending} unrelated={unrelated} limit={limit:?}"
                        );
                    }
                }
            }
        }
        let earliest = store
            .resolve(&crate::history::At::Commit(9))
            .unwrap()
            .commit
            .timestamp_ms;
        for ms in [
            i64::MIN,
            earliest.saturating_sub(1),
            earliest,
            store.head_commit().timestamp_ms,
            i64::MAX,
        ] {
            assert_eq!(
                reader.commit_at_time(ms, None, &mut || Ok(())).unwrap(),
                normal
                    .commit_at_time_checked(ms, &mut || Ok(()), None)
                    .unwrap(),
                "time through={through} instant={ms}"
            );
        }
        drop(loaded.value);
        budget.release(loaded.charge);
        assert_eq!(budget.used(), 0);
    }
    assert_eq!(log_bytes(root.path()), before);
}

#[test]
fn readonly_commits_match_ordinary_summaries_gaps_and_visitor_stops() {
    let (root, store) = history_fixture();
    let normal = store.change_log().unwrap();
    let before = log_bytes(root.path());
    let options = HistoryOptions::default();
    for through in [6, 10, 12] {
        let mut budget = ColdBudget::new(ReadLimit {
            options: &options,
            memory: Some(16 << 20),
            held: 0,
        })
        .unwrap();
        let loaded =
            ReadOnlyLog::capture(root.path(), normal.dataset_id(), through, 12, &mut budget)
                .unwrap();
        for (from, to) in [
            (0, 3),
            (4, 6),
            (8, 11),
            (9, 12),
            (10, 12),
            (11, 11),
            (12, 12),
            (13, 15),
            (8, 7),
        ] {
            for limit in [None, Some(1)] {
                let mut expected = Vec::new();
                normal
                    .commits(from, to.min(through), &mut || Ok(()), &mut |record| {
                        expected.push(commit_value(record));
                        Ok(limit.is_none_or(|n| expected.len() < n))
                    })
                    .unwrap();
                let mut actual = Vec::new();
                loaded
                    .value
                    .commits(from, to, &mut || Ok(()), &mut |record| {
                        actual.push(commit_value(record));
                        Ok(limit.is_none_or(|n| actual.len() < n))
                    })
                    .unwrap();
                assert_eq!(
                    actual, expected,
                    "through={through} range={from}..{to} limit={limit:?}"
                );
            }
        }
        drop(loaded.value);
        budget.release(loaded.charge);
        assert_eq!(budget.used(), 0);
    }
    assert_eq!(log_bytes(root.path()), before);
}

fn commit_value(record: LogCommit) -> (u8, u64, Vec<(bool, QuadKey)>) {
    match record {
        LogCommit::Changes(meta, changes) => (1, meta.seq, changes),
        LogCommit::Summary(meta) => (2, meta.seq, Vec::new()),
        LogCommit::Missing => (0, 0, Vec::new()),
    }
}

#[test]
fn closed_log_routes_public_queries_and_refuses_all_writer_paths() {
    let (root, store) = history_fixture();
    let normal = store.change_log().unwrap();
    let before = log_bytes(root.path());
    let options = HistoryOptions::default();
    for through in [6, 10, 12] {
        let mut budget = ColdBudget::new(ReadLimit {
            options: &options,
            memory: Some(16 << 20),
            held: 0,
        })
        .unwrap();
        let loaded = ChangeLog::capture_read_only(
            root.path(),
            normal.dataset_id(),
            through,
            12,
            normal.limits,
            normal.settings(),
            &mut budget,
        )
        .unwrap();
        let log = &loaded.value;
        assert!(log.dir.is_none() && log.root.is_none());
        assert!(log.inner.lock().file.is_none());
        assert_eq!(log.status().first, Some(1));
        assert_eq!(log.status().last, Some(through));
        assert_eq!(log.status().error, None);
        for descending in [false, true] {
            for limit in [0, 1] {
                for (from, to) in [(1, 6), (8, 12), (9, 12), (11, 11), (13, 14)] {
                    let query = HistoryQuery {
                        from: Some(HistoryBound::Commit(from)),
                        to: Some(HistoryBound::Commit(to)),
                        descending,
                        limit,
                        ..Default::default()
                    };
                    let expected = normal.query(&query, through).unwrap();
                    // Even an overlarge requested bound cannot escape capture.
                    let actual = log.query(&query, u64::MAX).unwrap();
                    assert_eq!(format!("{actual:?}"), format!("{expected:?}"));
                }
            }
        }
        let time_query = HistoryQuery {
            from: Some(HistoryBound::Time(i64::MIN)),
            to: Some(HistoryBound::Time(i64::MAX)),
            ..Default::default()
        };
        assert_eq!(
            format!("{:?}", log.query(&time_query, u64::MAX).unwrap()),
            format!("{:?}", normal.query(&time_query, through).unwrap())
        );
        let cancelled = HistoryQuery {
            cancel: Some(Arc::new(AtomicBool::new(true))),
            from: Some(HistoryBound::Time(i64::MIN)),
            ..Default::default()
        };
        assert!(matches!(
            log.query(&cancelled, through),
            Err(Error::Cancelled)
        ));
        let expired = HistoryQuery {
            deadline: Some(Instant::now() - Duration::from_secs(1)),
            ..Default::default()
        };
        assert!(matches!(log.query(&expired, through), Err(Error::Timeout)));
        log.set_background(true);
        log.push(Pending {
            commit: ChangeCommit::of(&store.head_commit(), None, None),
            body: PendingBody::Keys(Vec::new()),
        });
        assert!(log.pending.lock().is_empty());
        log.flush(true).unwrap();
        assert!(matches!(
            log.enforce(None),
            Err(Error::HistoryUnsupported(_))
        ));
        assert!(matches!(
            log.remove_all(),
            Err(Error::HistoryUnsupported(_))
        ));
        assert!(matches!(
            log.set_settings(
                ChangeLogSettings {
                    enabled: Some(false),
                    ..Default::default()
                },
                12
            ),
            Err(Error::HistoryUnsupported(_))
        ));
        assert_eq!(log.settings(), normal.settings());
        assert_eq!(log_bytes(root.path()), before);
        drop(loaded.value);
        budget.release(loaded.charge);
        assert_eq!(budget.used(), 0);
    }
}

#[test]
fn late_capture_refusal_refunds_only_its_storage_and_preserves_files() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join(CHANGES_DIR);
    std::fs::create_dir(&dir).unwrap();
    let id = uuid::Uuid::new_v4();
    for first in [1, 2, 3] {
        std::fs::write(dir.join(seg_name(first)), seg_header(id)).unwrap();
    }
    let before = log_bytes(root.path());
    for timeout in [false, true] {
        let cancel = Arc::new(AtomicBool::new(false));
        let deadline = timeout.then(|| Instant::now() + Duration::from_secs(1));
        let options = HistoryOptions {
            cancel: Some(cancel.clone()),
            deadline,
        };
        let mut budget = ColdBudget::new(ReadLimit {
            options: &options,
            memory: Some(1 << 20),
            held: 0,
        })
        .unwrap();
        budget.charge(17).unwrap();
        let reached = AtomicBool::new(false);
        let observer = |stage: &str, _: usize| {
            if stage == "history capture envelope" {
                reached.store(true, Ordering::Relaxed);
                if let Some(deadline) = deadline {
                    std::thread::sleep(
                        deadline.saturating_duration_since(Instant::now())
                            + Duration::from_millis(2),
                    );
                } else {
                    cancel.store(true, Ordering::Relaxed);
                }
            }
        };
        budget.observe_keys(&observer);
        let result = ReadOnlyLog::capture(root.path(), id, 3, 3, &mut budget);
        assert!(
            reached.load(Ordering::Relaxed),
            "did not exercise late envelope refusal"
        );
        match result {
            Err(Error::Timeout) if timeout => {}
            Err(Error::Cancelled) if !timeout => {}
            _ => panic!("wrong late capture refusal"),
        }
        assert_eq!(
            budget.used(),
            17,
            "late capture retained freed segment storage"
        );
        assert_eq!(log_bytes(root.path()), before);
    }
}

#[test]
fn checked_history_codec_preserves_terms_metadata_and_full_record_validation() {
    let meta = Arc::new(ChangeCommit {
        seq: 9,
        timestamp_ms: 17,
        kind: CommitKind::Update,
        bulk: false,
        inserted: 1,
        deleted: 0,
        author: Some(Arc::from("é 🦀")),
        message: Some(Arc::from("retained revision")),
    });
    let key: QuadKey = [b"".as_slice(), b"<urn:s>", b"<urn:p>", b"\"value\""].map(Arc::from);
    let wire = encode(&Record::Changes(meta.clone(), vec![(true, key.clone())]));
    let Some(RecordView::Changes {
        meta: actual,
        terms,
        entries,
        count,
    }) = decode_view_with(&wire[8..], &Unlimited, false).unwrap()
    else {
        panic!("not a changes record");
    };
    assert_eq!(actual.seq, meta.seq);
    assert_eq!(actual.author, meta.author);
    assert_eq!(actual.message, meta.message);
    assert_eq!(count, 1);
    let mut cur = Cur { b: entries, i: 0 };
    assert_eq!(cur.u8(), Some(1));
    for expected in key {
        assert_eq!(terms[cur.varint().unwrap() as usize], expected);
    }
    // The final term reference is invalid. No partial RecordView is returned.
    let mut bad = wire[8..].to_vec();
    *bad.last_mut().unwrap() = 127;
    assert!(decode_view_with(&bad, &Unlimited, false).unwrap().is_none());
    let summary = encode(&Record::Summary(meta.clone()));
    assert!(
        matches!(decode_view_with(&summary[8..], &Unlimited, false).unwrap(), Some(RecordView::Summary(c)) if c.seq == meta.seq)
    );
    for padding in (64 << 10) - 4..(64 << 10) + 4 {
        let text = "a".repeat(padding) + "🦀éλ";
        let mut ok = || Ok(());
        assert_eq!(
            arc_text_with(text.as_bytes(), &FnMutControl::new(&mut ok))
                .unwrap()
                .as_deref(),
            Some(text.as_str())
        );
    }
    for bad in [
        vec![0x80; 70_000],
        vec![0xff],
        vec![0xf0, 0x90, 0x80],
        vec![0xc0, 0x80],
    ] {
        let mut ok = || Ok(());
        assert!(
            arc_text_with(&bad, &FnMutControl::new(&mut ok))
                .unwrap()
                .is_none()
        );
    }
}

fn timestamp_meta(seq: u64, timestamp_ms: i64) -> Arc<ChangeCommit> {
    Arc::new(ChangeCommit {
        seq,
        timestamp_ms,
        kind: CommitKind::Update,
        bulk: false,
        inserted: 2,
        deleted: 0,
        author: Some(Arc::from("test author")),
        message: Some(Arc::from("é 🦀")),
    })
}

fn timestamp_changes(seq: u64, timestamp_ms: i64, rows: usize) -> Vec<u8> {
    let quad: QuadKey = [b"".as_slice(), b"<urn:s>", b"<urn:p>", b"\"value\""].map(Arc::from);
    encode(&Record::Changes(
        timestamp_meta(seq, timestamp_ms),
        vec![(true, quad); rows],
    ))
}

fn timestamp_segment(root: &Path, first: u64, records: &[&[u8]]) -> CapturedSegment {
    let path = root.join(format!("{first}.log"));
    let mut wire = seg_header(uuid::Uuid::nil()).to_vec();
    for record in records {
        wire.extend_from_slice(record);
    }
    std::fs::write(&path, &wire).unwrap();
    CapturedSegment {
        first,
        extent: wire.len() as u64,
        file: File::open(&path).unwrap(),
    }
}

#[test]
fn timestamp_only_lookup_matches_owned_walk_without_building_term_owners() {
    use std::{cell::Cell, rc::Rc};

    let root = tempfile::tempdir().unwrap();
    let gap = encode(&Record::Gap {
        from: 3,
        through: 4,
    });
    let first = timestamp_changes(5, i64::MIN, 1);
    let tied = timestamp_changes(6, i64::MIN, 1);
    let at_head = encode(&Record::Summary(timestamp_meta(7, i64::MAX)));
    let after_head = timestamp_changes(8, i64::MAX, 1);
    let log = ReadOnlyLog {
        segments: vec![timestamp_segment(
            root.path(),
            3,
            &[&gap, &first, &tied, &at_head, &after_head],
        )],
        through: 5,
        head: 7,
    };
    let owned = Rc::new(Cell::new(0));
    let witness = owned.clone();
    let _observer = open_tests::Observe::new(move |event| {
        if event == open_tests::Event::ReadOnlyTermOwned {
            witness.set(witness.get() + 1);
        }
    });
    for (ms, expected) in [(i64::MIN, 6), (i64::MAX - 1, 6), (i64::MAX, 7)] {
        // Exercise the signed base's full-record walk. It even validates the
        // first record past head before rejecting it by sequence.
        let mut previous = None;
        log.walk(log.head, &Unlimited, &mut |_, _, record| {
            if record.timestamp().is_some_and(|time| time <= ms) {
                previous = Some(record.last());
            }
            Ok(true)
        })
        .unwrap();
        assert_eq!(owned.replace(0), 12);
        assert_eq!(previous, Some(expected));
        assert_eq!(
            log.commit_at_time(ms, None, &mut || Ok(())).unwrap(),
            previous
        );
        assert_eq!(owned.get(), 0);
    }
}

#[test]
fn timestamp_only_lookup_rejects_malformed_crc_valid_suffixes() {
    use crate::task::Control;
    use std::{cell::Cell, rc::Rc};

    let root = tempfile::tempdir().unwrap();
    let first = timestamp_changes(4, 40, 1);
    let good = timestamp_changes(5, 50, 2);
    let after = encode(&Record::Summary(timestamp_meta(6, 60)));
    let next_segment = encode(&Record::Summary(timestamp_meta(7, 70)));
    let log = |middle: &[u8]| ReadOnlyLog {
        segments: vec![
            timestamp_segment(root.path(), 4, &[&first, middle, &after]),
            timestamp_segment(root.path(), 7, &[&next_segment]),
        ],
        through: 7,
        head: 7,
    };
    assert_eq!(
        log(&good).commit_at_time(60, None, &mut || Ok(())).unwrap(),
        Some(6)
    );

    let mut meta = Cur {
        b: &good[8..],
        i: 9,
    };
    assert!(
        decode_meta_with(&mut meta, 5, &Unlimited)
            .unwrap()
            .is_some()
    );
    assert_eq!(meta.varint(), Some(4));
    let term_length = meta.i;
    let author = meta
        .b
        .windows(b"test author".len())
        .position(|w| w == b"test author")
        .unwrap();
    for damage in [
        "reference",
        "truncated",
        "trailing",
        "metadata",
        "term length",
        "kind",
        "sequence",
    ] {
        let mut body = good[8..].to_vec();
        match damage {
            "reference" => *body.last_mut().unwrap() = 127,
            "truncated" => {
                body.pop().unwrap();
            }
            "trailing" => body.push(0),
            "metadata" => body[author] = 0xff,
            "term length" => body[term_length] = 127,
            "kind" => body[0] = 0xff,
            "sequence" => body[1..9].copy_from_slice(&6_u64.to_le_bytes()),
            _ => unreachable!(),
        }
        let mut wire = (body.len() as u32).to_le_bytes().to_vec();
        wire.extend_from_slice(&crc32(&body).to_le_bytes());
        wire.extend_from_slice(&body);
        assert_eq!(frame(&wire, 0).unwrap().0, body.as_slice(), "{damage}");
        let log = log(&wire);
        assert_eq!(
            log.commit_at_time(39, None, &mut || Ok(())).unwrap(),
            None,
            "{damage}"
        );
        assert_eq!(
            log.commit_at_time(60, None, &mut || Ok(())).unwrap(),
            Some(4),
            "{damage}"
        );
        assert_eq!(
            log.commit_at_time(70, None, &mut || Ok(())).unwrap(),
            Some(7),
            "{damage}"
        );

        let mut rows = Vec::new();
        log.scan(
            4,
            7,
            &LogFilter {
                keys: [None, None, None, None],
            },
            false,
            None,
            &mut || Ok(()),
            &mut |meta, _, _| {
                rows.push(meta.seq);
                Ok(true)
            },
        )
        .unwrap();
        assert_eq!(rows, [4], "{damage} exposed rows from a rejected record");

        if damage == "reference" {
            let flag = Arc::new(AtomicBool::new(false));
            let control = Control::with_cancel(flag.clone());
            let refs = Rc::new(Cell::new(0));
            let witness = refs.clone();
            let _observer = open_tests::Observe::new(move |event| {
                if event == open_tests::Event::ReadOnlyReference(5) {
                    witness.set(witness.get() + 1);
                    flag.store(true, Ordering::Relaxed);
                }
            });
            assert!(matches!(
                log.commit_at_time(70, None, &mut || control.check()),
                Err(Error::Cancelled)
            ));
            assert_eq!(refs.get(), 1, "the bad reference followed the stop");
        }
    }
}

#[test]
fn checked_history_payload_copy_cancels_after_the_first_chunk() {
    let bytes = vec![b'x'; 4 << 20];
    let mut calls = 0;
    let mut check = || {
        calls += 1;
        if calls == 3 {
            Err(Error::Cancelled)
        } else {
            Ok(())
        }
    };
    let result = arc_bytes_with(&bytes, &FnMutControl::new(&mut check));
    assert!(matches!(result, Err(Error::Cancelled)));
    assert_eq!(calls, 3);
}

#[test]
fn checked_text_copy_can_stop_at_every_chunk_of_a_large_value() {
    let text = "é".repeat(512 << 10);
    let chunks = text.len() / (64 << 10);
    let mut total = 0;
    let mut count = || {
        total += 1;
        Ok(())
    };
    let copy = arc_text_with(text.as_bytes(), &FnMutControl::new(&mut count)).unwrap();
    assert_eq!(copy.as_deref(), Some(text.as_str()));
    // the validation and the copy each check once per chunk
    assert!(total >= 2 * chunks, "{total} checks for {chunks} chunks");
    for stop in 1..=total {
        let mut calls = 0;
        let mut check = || {
            calls += 1;
            if calls == stop {
                Err(Error::Cancelled)
            } else {
                Ok(())
            }
        };
        let result = arc_text_with(text.as_bytes(), &FnMutControl::new(&mut check));
        assert!(matches!(result, Err(Error::Cancelled)), "stop={stop}");
        assert_eq!(calls, stop);
    }
}

#[test]
fn readonly_frames_match_the_shared_codec_and_cancel_inside_large_reads() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("segment.log");
    let id = uuid::Uuid::new_v4();
    let record = encode(&Record::Gap {
        from: 3,
        through: 8,
    });
    let mut wire = seg_header(id).to_vec();
    wire.extend_from_slice(&record);
    std::fs::write(&path, &wire).unwrap();
    let segment = CapturedSegment {
        first: 3,
        extent: wire.len() as u64,
        file: File::open(&path).unwrap(),
    };
    let mut ok = || Ok(());
    let actual = segment
        .body_at(SEG_HEADER as u64, &FnMutControl::new(&mut ok))
        .unwrap()
        .unwrap();
    assert_eq!(actual.as_slice(), frame(&wire, SEG_HEADER).unwrap().0);
    assert!(matches!(
        decode(&actual),
        Some(Record::Gap {
            from: 3,
            through: 8
        })
    ));
    wire[SEG_HEADER + 4] ^= 1;
    std::fs::write(&path, &wire).unwrap();
    let mut ok = || Ok(());
    assert!(
        segment
            .body_at(SEG_HEADER as u64, &FnMutControl::new(&mut ok))
            .unwrap()
            .is_none()
    );
    assert_eq!(std::fs::read(&path).unwrap(), wire);
    let body = vec![7; 4 << 20];
    wire = seg_header(id).to_vec();
    wire.extend_from_slice(&(body.len() as u32).to_le_bytes());
    wire.extend_from_slice(&crc32(&body).to_le_bytes());
    wire.extend_from_slice(&body);
    std::fs::write(&path, &wire).unwrap();
    let segment = CapturedSegment {
        first: 3,
        extent: wire.len() as u64,
        file: File::open(&path).unwrap(),
    };
    let mut checks = 0;
    let mut stop = || {
        checks += 1;
        // The first chunk has been read; most of this record is still unread.
        if checks == 8 {
            Err(Error::Cancelled)
        } else {
            Ok(())
        }
    };
    let result = segment.body_at(SEG_HEADER as u64, &FnMutControl::new(&mut stop));
    assert!(matches!(result, Err(Error::Cancelled)));
    assert_eq!(checks, 8);
    assert_eq!(std::fs::read(&path).unwrap(), wire);
}

#[test]
fn captured_history_handles_keep_exact_files_and_selected_upper_bound() {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir(root.path().join(CHANGES_DIR)).unwrap();
    let id = uuid::Uuid::new_v4();
    for first in [20, 1, 9] {
        std::fs::write(
            root.path().join(CHANGES_DIR).join(seg_name(first)),
            seg_header(id),
        )
        .unwrap();
    }
    let options = HistoryOptions::default();
    let mut budget = ColdBudget::new(ReadLimit {
        options: &options,
        memory: Some(1 << 20),
        held: 0,
    })
    .unwrap();
    let loaded = ReadOnlyLog::capture(root.path(), id, 10, 10, &mut budget).unwrap();
    assert_eq!(loaded.value.through, 10);
    assert_eq!(
        loaded
            .value
            .segments
            .iter()
            .map(|s| s.first)
            .collect::<Vec<_>>(),
        [1, 9]
    );
    let path = root.path().join(CHANGES_DIR).join(seg_name(1));
    std::fs::rename(&path, path.with_extension("replaced")).unwrap();
    std::fs::write(&path, seg_header(uuid::Uuid::new_v4())).unwrap();
    assert_eq!(loaded.value.segments[0].extent, SEG_HEADER as u64);
    assert_eq!(
        loaded.value.segments[0].file.metadata().unwrap().len(),
        SEG_HEADER as u64
    );
    let mut header = [0; SEG_HEADER];
    use std::io::{Seek, SeekFrom};
    let mut descriptor = loaded.value.segments[0].file.try_clone().unwrap();
    descriptor.seek(SeekFrom::Start(0)).unwrap();
    descriptor.read_exact(&mut header).unwrap();
    assert_eq!(header, seg_header(id));
    drop(loaded.value);
    budget.release(loaded.charge);
    assert_eq!(budget.used(), 0);
}

#[test]
fn history_capture_refuses_and_cancels_without_sidecar_or_repair_writes() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join(CHANGES_DIR);
    std::fs::create_dir(&dir).unwrap();
    let id = uuid::Uuid::new_v4();
    for first in 1..10 {
        std::fs::write(dir.join(seg_name(first)), seg_header(id)).unwrap();
    }
    let cancel = Arc::new(AtomicBool::new(false));
    let options = HistoryOptions {
        cancel: Some(cancel.clone()),
        deadline: None,
    };
    let mut budget = ColdBudget::new(ReadLimit {
        options: &options,
        memory: Some(1024),
        held: 0,
    })
    .unwrap();
    assert!(matches!(
        ReadOnlyLog::capture(root.path(), id, 10, 10, &mut budget),
        Err(Error::BudgetExceeded(_))
    ));
    assert_eq!(budget.used(), 0);
    let observer = |stage: &str, at| {
        if stage == "history log segment" && at == 2 {
            cancel.store(true, Ordering::Relaxed);
        }
    };
    let mut budget = ColdBudget::new(ReadLimit {
        options: &options,
        memory: Some(1 << 20),
        held: 0,
    })
    .unwrap();
    budget.observe_keys(&observer);
    assert!(matches!(
        ReadOnlyLog::capture(root.path(), id, 10, 10, &mut budget),
        Err(Error::Cancelled)
    ));
    assert_eq!(budget.used(), 0);
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 9);
    for first in 1..10 {
        assert_eq!(
            std::fs::read(dir.join(seg_name(first))).unwrap(),
            seg_header(id)
        );
    }
}

#[test]
fn readonly_status_reports_refused_frame_allocation_instead_of_aborting() {
    let root = tempfile::tempdir().unwrap();
    let rec = timestamp_changes(1, 100, 1);
    let segment = timestamp_segment(root.path(), 1, &[&rec]);
    let reader = ReadOnlyLog {
        segments: vec![segment],
        through: 1,
        head: 1,
    };
    let log = ChangeLog::new(
        uuid::Uuid::nil(),
        None,
        LogLimits {
            segment_bytes: 64 << 20,
            default_max_bytes: 256 << 20,
            default_on: true,
            bulk_max_quads: 100_000,
            history_cache_bytes: 1 << 20,
        },
        ChangeLogSettings {
            enabled: Some(true),
            ..Default::default()
        },
        Inner::empty(),
        Some(reader),
        None,
    );

    // Under Unlimited, status() walks captured segments through fallible frame
    // reservation and maps refusal into ChangeLogStatus.error instead of aborting.
    {
        let _refuse = RefuseFrameAlloc::new(1);
        let status = log.status();
        assert_eq!(status.first, None);
        assert_eq!(status.last, None);
        let err = status
            .error
            .as_deref()
            .expect("refused frame allocation must surface in ChangeLogStatus.error");
        assert!(
            err.contains("history-log record allocation was refused"),
            "unexpected status error: {err}"
        );
    }

    // Normal status succeeds once allocation is allowed.
    let ok = log.status();
    assert_eq!(ok.first, Some(1));
    assert_eq!(ok.last, Some(1));
    assert_eq!(ok.error, None);

    // A bad-CRC frame within the captured extent still hits fallible reservation
    // before CRC verification or decoding.
    let mut bad_crc = rec;
    bad_crc[4] ^= 1;
    let bad_seg = timestamp_segment(root.path(), 2, &[&bad_crc]);
    let _refuse = RefuseFrameAlloc::new(1);
    assert!(matches!(
        bad_seg.body_at(SEG_HEADER as u64, &Unlimited),
        Err(Error::HistoryUnsupported(_))
    ));
}

#[test]
fn readonly_scan_preserves_from_only_hole_sort_on_same_start_overlap() {
    let root = tempfile::tempdir().unwrap();
    let gap_a = encode(&Record::Gap {
        from: 10,
        through: 12,
    });
    let gap_b = encode(&Record::Gap {
        from: 10,
        through: 12,
    });
    let bulk = encode(&Record::Summary(timestamp_meta(10, 100)));
    let ch11 = timestamp_changes(11, 110, 1);
    let ch12 = timestamp_changes(12, 120, 1);
    let log = ReadOnlyLog {
        segments: vec![
            timestamp_segment(root.path(), 10, &[&gap_a]),
            timestamp_segment(root.path(), 11, &[&gap_b]),
            timestamp_segment(root.path(), 12, &[&bulk, &ch11, &ch12]),
        ],
        through: 12,
        head: 12,
    };
    let holes = log
        .scan(
            10,
            12,
            &LogFilter {
                keys: [None, None, None, None],
            },
            false,
            None,
            &mut || Ok(()),
            &mut |_, _, _| Ok(true),
        )
        .unwrap();
    assert_eq!(
        holes,
        vec![
            Unrecorded {
                from: 10,
                to: 12,
                reason: UnrecordedReason::Gap,
            },
            Unrecorded {
                from: 10,
                to: 10,
                reason: UnrecordedReason::Bulk,
            },
            Unrecorded {
                from: 10,
                to: 12,
                reason: UnrecordedReason::Gap,
            },
        ]
    );
}
