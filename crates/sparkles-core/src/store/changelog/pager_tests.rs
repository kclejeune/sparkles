use super::*;
use crate::history::{HistoryOptions, ReadLimit};
use crate::store::cold::ColdBudget;
use crate::store::history_query::HistoryBound;
use crate::store::{Store, StoreOptions};

fn upd(s: &Store, u: &str) {
    crate::sparql::update::update(s, u, &Default::default()).unwrap();
}

fn options() -> StoreOptions {
    StoreOptions {
        change_log_segment_bytes: 4096,
        ..Default::default()
    }
}

/// 36 commits over several segments: the `i`th insertion of 30 adds `i % 7 + 1`
/// quads and the tenth 40 (commit 11), and every fifth is followed by a removal.
fn fill(s: &Store) {
    if let Some(log) = s.change_log() {
        log.set_background(false);
    }
    for i in 1..=30u32 {
        let n = if i == 10 { 40 } else { i % 7 + 1 };
        let body: String = (0..n)
            .map(|j| {
                let v = "v".repeat(((i * 31 + j * 17) % 300) as usize);
                format!("<urn:s{i}> <urn:p{}> \"{v}{j}\" . ", j % 3)
            })
            .collect();
        upd(s, &format!("INSERT DATA {{ {body} }}"));
        if i % 5 == 0 {
            let v = "v".repeat(((i * 31) % 300) as usize);
            upd(
                s,
                &format!("DELETE DATA {{ <urn:s{i}> <urn:p0> \"{v}0\" }}"),
            );
        }
    }
    assert_eq!(s.head_commit().seq, 36);
    s.flush_change_log().unwrap();
}

type Key = (u64, DiffOp, String);

fn key(c: &HistoryChange) -> Key {
    (c.commit.seq, c.op, c.quad.to_string())
}

/// Read `q` to its end in pages of `budget`, checking that each page holds whole
/// commits and stops at the first commit boundary after the budget.
fn paged(log: &Arc<ChangeLog>, q: &HistoryQuery, upto: u64, budget: usize) -> Vec<Vec<Key>> {
    let mut pages = log.pages(q.clone(), upto).unwrap();
    let mut out: Vec<Vec<Key>> = Vec::new();
    loop {
        let page = pages.next(budget, usize::MAX, &mut |_| Ok(())).unwrap();
        assert!(!page.truncated);
        if page.changes.is_empty() {
            assert!(pages.done(), "an empty page ends the read");
            break;
        }
        let keys: Vec<Key> = page.changes.iter().map(key).collect();
        let last = keys.last().unwrap().0;
        let before_last = keys.iter().take_while(|k| k.0 != last).count();
        assert!(
            before_last < budget,
            "a page stops after its budget: {keys:?}"
        );
        if let Some(prev) = out.last() {
            assert_ne!(
                prev.last().unwrap().0,
                keys[0].0,
                "a commit split across pages"
            );
        }
        out.push(keys);
    }
    out
}

fn queries() -> Vec<HistoryQuery> {
    let p0 = oxrdf::NamedNode::new("urn:p0").unwrap();
    vec![
        HistoryQuery::default(),
        HistoryQuery {
            predicates: vec![p0],
            ..Default::default()
        },
        HistoryQuery {
            op: Some(DiffOp::Remove),
            ..Default::default()
        },
        HistoryQuery {
            from: Some(HistoryBound::Commit(9)),
            to: Some(HistoryBound::Commit(20)),
            ..Default::default()
        },
    ]
}

#[test]
fn pages_put_together_are_the_query_in_both_orders() {
    for persistent in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let s = match persistent {
            true => Store::open(dir.path(), options()).unwrap(),
            false => Store::in_memory(options()),
        };
        fill(&s);
        let log = s.change_log().unwrap().clone();
        let head = s.head_commit().seq;
        for q in queries() {
            for descending in [false, true] {
                let q = HistoryQuery {
                    descending,
                    ..q.clone()
                };
                let want: Vec<Key> = log
                    .query(&q, head)
                    .unwrap()
                    .changes
                    .iter()
                    .map(key)
                    .collect();
                assert!(!want.is_empty());
                for budget in [1, 3, 16, 10_000] {
                    let got = paged(&log, &q, head, budget);
                    assert_eq!(
                        got.concat(),
                        want,
                        "persistent={persistent} descending={descending} budget={budget}"
                    );
                }
            }
        }
    }
}

#[test]
fn a_commit_larger_than_the_budget_comes_whole() {
    let s = Store::in_memory(options());
    fill(&s);
    let log = s.change_log().unwrap().clone();
    for descending in [false, true] {
        let q = HistoryQuery {
            descending,
            ..Default::default()
        };
        let pages = paged(&log, &q, 36, 3);
        let big: Vec<&Vec<Key>> = pages
            .iter()
            .filter(|p| p.iter().any(|k| k.0 == 11))
            .collect();
        assert_eq!(big.len(), 1);
        assert_eq!(big[0].iter().filter(|k| k.0 == 11).count(), 40);
    }
}

/// The read-only log of the commits through `through` of the persistent store at
/// `dir`, whose head is 36 unless `head` says otherwise.
fn read_only(dir: &std::path::Path, normal: &ChangeLog, through: u64, head: u64) -> Arc<ChangeLog> {
    let history = HistoryOptions::default();
    let mut budget = ColdBudget::new(ReadLimit {
        options: &history,
        memory: Some(16 << 20),
        held: 0,
    })
    .unwrap();
    ChangeLog::capture_read_only(
        dir,
        normal.dataset_id(),
        through,
        head,
        normal.limits,
        normal.settings(),
        &mut budget,
    )
    .unwrap()
    .value
}

/// Read `q` to its end in pages of `budget`, returning the largest admission each
/// page made and the commits it holds.
fn peaks(log: &Arc<ChangeLog>, q: &HistoryQuery, budget: usize) -> Vec<(u64, Vec<u64>)> {
    let mut pages = log.pages(q.clone(), u64::MAX).unwrap();
    let mut out = Vec::new();
    loop {
        let mut peak = 0;
        let page = pages
            .next(budget, usize::MAX, &mut |b| {
                peak = peak.max(b);
                Ok(())
            })
            .unwrap();
        if page.changes.is_empty() {
            break;
        }
        let mut commits: Vec<u64> = page.changes.iter().map(|c| c.commit.seq).collect();
        commits.dedup();
        out.push((peak, commits));
    }
    out
}

/// A full page stops before it reads the record of the next commit, or the index or
/// records of the next segment: the page before a large commit never admits it.
#[test]
fn a_full_page_reads_nothing_of_the_next_commit() {
    let dir = tempfile::tempdir().unwrap();
    for persistent in [false, true] {
        let root = dir.path().join(format!("db{persistent}"));
        let s = match persistent {
            true => Store::open(&root, options()).unwrap(),
            false => Store::in_memory(options()),
        };
        s.change_log().unwrap().set_background(false);
        // three small commits, one of 40 quads of 3,000 bytes each, three small
        for i in 1..=7u32 {
            let body: String = if i == 4 {
                (0..40)
                    .map(|j| format!("<urn:big> <urn:p> \"{}{j}\" . ", "v".repeat(3000)))
                    .collect()
            } else {
                format!("<urn:s{i}> <urn:p> \"{i}\" . ")
            };
            upd(&s, &format!("INSERT DATA {{ {body} }}"));
        }
        s.flush_change_log().unwrap();
        let normal = s.change_log().unwrap().clone();
        let mut logs = vec![("normal", normal.clone())];
        if persistent {
            logs.push(("read-only", read_only(&root, &normal, 7, 7)));
        }
        for (name, log) in logs {
            for descending in [false, true] {
                let q = HistoryQuery {
                    descending,
                    ..Default::default()
                };
                let pages = peaks(&log, &q, 1);
                assert_eq!(pages.len(), 7, "{name}: {pages:?}");
                let before = if descending { 5 } else { 3 };
                let (peak, commits) = pages.iter().find(|p| p.1 == [before]).unwrap();
                assert!(
                    *peak < 100_000,
                    "{name} persistent={persistent} descending={descending}: the page of \
                         commit {commits:?} admitted {peak} bytes"
                );
                let big = pages.iter().find(|p| p.1 == [4]).unwrap();
                assert!(big.0 > 120_000, "{name}: {big:?}");
            }
        }
    }
}

/// Retention that runs between the resolution of the range and the reader's pin
/// keeps the range: every commit is pinned while the range is resolved.
#[test]
fn retention_while_the_range_is_resolved_keeps_the_range() {
    for persistent in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let s = match persistent {
            true => Store::open(dir.path(), options()).unwrap(),
            false => Store::in_memory(options()),
        };
        fill(&s);
        let log = s.change_log().unwrap().clone();
        let all = HistoryQuery::default();
        let want: Vec<Key> = log
            .query(&all, 36)
            .unwrap()
            .changes
            .iter()
            .map(key)
            .collect();
        let oldest = || log.inner.lock().segs[0].first;
        let first = oldest();
        let mut pages = log
            .pages_hooked(all.clone(), 36, &mut || Ok(()), &mut || {
                s.set_change_log_settings(ChangeLogSettings {
                    keep_commits: Some(2),
                    ..Default::default()
                })
                .map(|_| ())
            })
            .unwrap();
        assert_eq!(oldest(), first, "persistent={persistent}");
        let mut got: Vec<Key> = Vec::new();
        loop {
            let page = pages.next(3, usize::MAX, &mut |_| Ok(())).unwrap();
            if page.changes.is_empty() {
                break;
            }
            got.extend(page.changes.iter().map(key));
        }
        assert_eq!(got, want, "persistent={persistent}");
        drop(pages);
        log.enforce(None).unwrap();
        assert!(oldest() > first, "persistent={persistent}");
    }
}

/// The flush a reader makes before it pins runs retention as an eager query's flush
/// does, so both read the same commits.
#[test]
fn the_opening_flush_runs_retention_as_an_eager_query_does() {
    for persistent in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        // a commit that fills its segment, flushed, and one more queued: the flush
        // of the second seals its segment and drops the first
        let fixture = |name: &str| {
            let s = match persistent {
                true => Store::open(&dir.path().join(name), options()).unwrap(),
                false => Store::in_memory(options()),
            };
            s.change_log().unwrap().set_background(false);
            s.set_change_log_settings(ChangeLogSettings {
                keep_commits: Some(1),
                ..Default::default()
            })
            .unwrap();
            for i in 0..2 {
                let body: String = (0..20)
                    .map(|j| format!("<urn:s{i}> <urn:p> \"{}{j}\" . ", "v".repeat(300)))
                    .collect();
                upd(&s, &format!("INSERT DATA {{ {body} }}"));
                if i == 0 {
                    s.flush_change_log().unwrap();
                }
            }
            s
        };
        let all = HistoryQuery::default();
        let eager = fixture("eager");
        let head = eager.head_commit().seq;
        let want: Vec<Key> = eager
            .change_log()
            .unwrap()
            .query(&all, head)
            .unwrap()
            .changes
            .iter()
            .map(key)
            .collect();
        assert!(
            !want.is_empty() && want.iter().all(|k| k.0 == head),
            "the flush keeps only the last commit: {want:?}"
        );
        let paging = fixture("paged");
        let got = paged(paging.change_log().unwrap(), &all, head, 3).concat();
        assert_eq!(got, want, "persistent={persistent}");
    }
}

/// A full page stops before it loads the index of the next segment: the page reads
/// though that index is missing.
#[test]
fn a_full_page_loads_no_index_of_the_next_segment() {
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(dir.path(), options()).unwrap();
    fill(&s);
    let log = s.change_log().unwrap().clone();
    let (last, next, idx) = {
        let inner = log.inner.lock();
        assert!(inner.segs.len() > 2 && inner.segs[1].sealed);
        (
            inner.segs[0].last,
            inner.segs[1].first,
            inner.segs[1].idx_path().unwrap(),
        )
    };
    let q = HistoryQuery {
        from: Some(HistoryBound::Commit(last)),
        ..Default::default()
    };
    let want: Vec<Key> = log.query(&q, 36).unwrap().changes.iter().map(key).collect();
    let aside = idx.with_extension("aside");
    std::fs::rename(&idx, &aside).unwrap();
    log.inner.lock().cache.retain(|c| c.0 != next);
    let mut pages = log.pages(q, 36).unwrap();
    let first = pages.next(1, usize::MAX, &mut |_| Ok(())).unwrap();
    std::fs::rename(&aside, &idx).unwrap();
    let mut got: Vec<Key> = first.changes.iter().map(key).collect();
    assert!(got.iter().all(|k| k.0 == last), "{got:?}");
    loop {
        let page = pages.next(1, usize::MAX, &mut |_| Ok(())).unwrap();
        if page.changes.is_empty() {
            break;
        }
        got.extend(page.changes.iter().map(key));
    }
    assert_eq!(got, want);
}

/// A log turned off after the flush, whose removal is still to come when the range
/// would be resolved, fails the read before its range is resolved, though the log is
/// on again before the read would start.
#[test]
fn a_log_turned_off_before_the_pin_fails_the_read() {
    let s = Store::in_memory(options());
    fill(&s);
    let log = s.change_log().unwrap().clone();
    let mut resolved = false;
    let r = log.pages_hooked(
        HistoryQuery::default(),
        36,
        // as `set_settings` leaves it once it has swapped the switch off and released
        // the pins, before it removes the log
        &mut || {
            log.enabled.store(false, Ordering::Release);
            Ok(())
        },
        // on again before the reader's last check
        &mut || {
            resolved = true;
            log.enabled.store(true, Ordering::Release);
            Ok(())
        },
    );
    assert!(matches!(r, Err(Error::HistoryUnsupported(_))));
    assert!(
        !resolved,
        "the range was resolved against a log being removed"
    );
    assert!(log.pins.lock().is_empty());
}

/// A page vector that grows admits its old and new buffers together, releases the
/// old one, and only then admits the change it grew for.
#[test]
fn a_growing_page_admits_its_change_after_the_old_buffer_goes() {
    let s = Store::in_memory(options());
    s.change_log().unwrap().set_background(false);
    let body: String = (0..100)
        .map(|j| format!("<urn:s> <urn:p> {j} . "))
        .collect();
    upd(&s, &format!("INSERT DATA {{ {body} }}"));
    s.flush_change_log().unwrap();
    let log = s.change_log().unwrap().clone();
    let mut pages = log.pages(HistoryQuery::default(), 1).unwrap();
    let mut seen: Vec<u64> = Vec::new();
    let page = pages
        .next(10_000, 65, &mut |b| {
            seen.push(b);
            Ok(())
        })
        .unwrap();
    assert_eq!(page.changes.len(), 65);
    let old = 64 * std::mem::size_of::<HistoryChange>() as u64;
    assert!(
        seen.windows(3)
            .any(|w| w[0].checked_sub(w[1]) == Some(old) && w[2] > w[1]),
        "{seen:?}"
    );
}

#[test]
fn a_read_only_log_pages_as_its_scan_in_both_orders() {
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(dir.path(), options()).unwrap();
    fill(&s);
    s.flush_change_log().unwrap();
    let normal = s.change_log().unwrap().clone();
    assert!(normal.status().segments > 3, "{:?}", normal.status());
    for through in [7, 20, 36] {
        let ro = read_only(dir.path(), &normal, through, 36);
        for q in queries() {
            for descending in [false, true] {
                let q = HistoryQuery {
                    descending,
                    ..q.clone()
                };
                let want: Vec<Key> = normal
                    .query(&q, through)
                    .unwrap()
                    .changes
                    .iter()
                    .map(key)
                    .collect();
                for budget in [1, 3, 16, 10_000] {
                    let got = paged(&ro, &q, 36, budget);
                    assert_eq!(
                        got.concat(),
                        want,
                        "through={through} descending={descending} budget={budget}"
                    );
                }
            }
        }
    }
}

#[test]
fn a_page_admits_what_it_holds_and_a_refusal_fails_the_page() {
    let size = std::mem::size_of::<HistoryChange>() as u64;
    for persistent in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let s = match persistent {
            true => Store::open(dir.path(), options()).unwrap(),
            false => Store::in_memory(options()),
        };
        fill(&s);
        let normal = s.change_log().unwrap().clone();
        let mut logs = vec![normal.clone()];
        if persistent {
            logs.push(read_only(dir.path(), &normal, 36, 36));
        }
        for log in logs {
            let ro = log.readonly.is_some();
            for descending in [false, true] {
                let q = HistoryQuery {
                    descending,
                    ..Default::default()
                };
                let mut pages = log.pages(q.clone(), 36).unwrap();
                let mut seen: Vec<u64> = Vec::new();
                let page = pages
                    .next(100, usize::MAX, &mut |b| {
                        seen.push(b);
                        Ok(())
                    })
                    .unwrap();
                assert!(page.changes.len() > 64, "{}", page.changes.len());
                let last = *seen.last().unwrap();
                let floor = page.changes.capacity() as u64 * size;
                assert!(last >= floor, "{last} < {floor}");
                // the vector grew from 64 changes to 128 with the old one admitted
                // beside the new one, and released after
                assert!(
                    seen.windows(2)
                        .any(|w| w[0].checked_sub(w[1]) == Some(64 * size)),
                    "ro={ro} descending={descending}"
                );
                if ro && descending {
                    // the offsets of a segment's records stay with the reader, and
                    // charged once the page is dropped
                    let kept = pages.kept_bytes();
                    assert!(kept > 0 && kept <= last, "{kept} {last}");
                    drop(page);
                    let mut charged = None;
                    pages
                        .page_dropped(&mut |b| {
                            charged = Some(b);
                            Ok(())
                        })
                        .unwrap();
                    assert_eq!(charged, Some(kept));
                }
                let mut pages = log.pages(q, 36).unwrap();
                let refused = pages.next(64, usize::MAX, &mut |b| {
                    if b > 2048 {
                        Err(Error::Invalid("refused".into()))
                    } else {
                        Ok(())
                    }
                });
                assert!(
                    matches!(refused, Err(Error::Invalid(_))),
                    "ro={ro} descending={descending}"
                );
            }
        }
    }
}

/// The access-control memo of the graphs a page reads is admitted with the page and
/// released after it.
#[test]
fn the_access_memo_is_admitted() {
    use crate::access::{GraphAccess, GraphRule, Graphs};
    let s = Store::in_memory(options());
    s.change_log().unwrap().set_background(false);
    for i in 0..40u32 {
        upd(
            &s,
            &format!(
                "INSERT DATA {{ GRAPH <urn:g{}> {{ <urn:s{i}> <urn:p> {i} }} }}",
                i % 20
            ),
        );
    }
    s.flush_change_log().unwrap();
    let log = s.change_log().unwrap().clone();
    let names: Vec<String> = (0..20).map(|i| format!("urn:g{i}")).collect();
    let access = Arc::new(GraphAccess::graphs(
        Graphs::Only(GraphRule::new(&names, &[] as &[&str])),
        Graphs::none(),
    ));
    let read = |access: Option<Arc<GraphAccess>>| {
        let mut pages = log
            .pages(
                HistoryQuery {
                    access,
                    ..Default::default()
                },
                40,
            )
            .unwrap();
        let (mut peak, mut last) = (0, 0);
        let page = pages
            .next(10_000, usize::MAX, &mut |b| {
                peak = peak.max(b);
                last = b;
                Ok(())
            })
            .unwrap();
        (page.changes.len(), peak, last)
    };
    let (n, peak, last) = read(None);
    let (n_memo, peak_memo, last_memo) = read(Some(access));
    assert_eq!((n, n_memo), (40, 40));
    // twenty graph keys and a table of at least twenty entries
    let memo = 20 * 16 + memo_table_bytes(20);
    assert!(peak_memo >= peak + memo, "{peak_memo} < {peak} + {memo}");
    assert_eq!(last_memo, last, "the memo goes with the page");
}

#[test]
fn a_page_stops_at_its_limit_with_changes_left() {
    let s = Store::in_memory(options());
    fill(&s);
    let log = s.change_log().unwrap().clone();
    let mut pages = log.pages(HistoryQuery::default(), 36).unwrap();
    let page = pages.next(10_000, 5, &mut |_| Ok(())).unwrap();
    assert!(page.truncated);
    assert_eq!(page.changes.len(), 5);
    // a page that reaches its limit ends the read and its pin
    assert!(pages.done());
    assert!(
        pages
            .next(10_000, 5, &mut |_| Ok(()))
            .unwrap()
            .changes
            .is_empty()
    );
    turn_off(&s).unwrap();
    drop(pages);
    // a limit of zero is reached before anything is read
    let s = Store::in_memory(options());
    fill(&s);
    let log = s.change_log().unwrap().clone();
    let mut pages = log.pages(HistoryQuery::default(), 36).unwrap();
    let page = pages.next(10_000, 0, &mut |_| Ok(())).unwrap();
    assert!(page.truncated && page.changes.is_empty() && pages.done());
    turn_off(&s).unwrap();
    drop(pages);
}

fn turn_off(s: &Store) -> Result<()> {
    s.set_change_log_settings(ChangeLogSettings {
        enabled: Some(false),
        ..Default::default()
    })
    .map(|_| ())
}

#[test]
fn a_pin_refuses_turning_the_log_off_and_writes_no_settings() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("db");
    let s = Store::open(&root, options()).unwrap();
    fill(&s);
    let log = s.change_log().unwrap().clone();
    let settings = || std::fs::read(root.join(CHANGE_LOG_FILE)).ok();
    let before = settings();
    let first = log.pages(HistoryQuery::default(), 36).unwrap();
    let mut second = log
        .pages(
            HistoryQuery {
                from: Some(HistoryBound::Commit(30)),
                ..Default::default()
            },
            36,
        )
        .unwrap();
    assert!(matches!(turn_off(&s), Err(Error::Conflict(_))));
    assert_eq!(settings(), before, "a refused change writes no settings");
    assert!(log.is_enabled());
    // the pins are independent: reading one to its end releases only its own
    while !second
        .next(4, usize::MAX, &mut |_| Ok(()))
        .unwrap()
        .changes
        .is_empty()
    {}
    assert!(second.done());
    assert!(matches!(turn_off(&s), Err(Error::Conflict(_))));
    drop(first);
    drop(s);
    // the log is on after a reopen, with every commit
    let s = Store::open(&root, options()).unwrap();
    assert_eq!(
        s.history_changes(&HistoryQuery::default())
            .unwrap()
            .changes
            .len(),
        log.query(&HistoryQuery::default(), 36)
            .unwrap()
            .changes
            .len()
    );
    drop(log);
    drop(second);
    turn_off(&s).unwrap();
    assert!(!s.change_log().unwrap().is_enabled());
}

#[test]
fn a_pin_goes_when_the_range_ends_or_is_empty() {
    let s = Store::in_memory(options());
    fill(&s);
    let log = s.change_log().unwrap().clone();
    let empty = log
        .pages(
            HistoryQuery {
                from: Some(HistoryBound::Commit(100)),
                ..Default::default()
            },
            36,
        )
        .unwrap();
    assert!(empty.done());
    let mut read = log.pages(HistoryQuery::default(), 36).unwrap();
    while !read
        .next(1000, usize::MAX, &mut |_| Ok(()))
        .unwrap()
        .changes
        .is_empty()
    {}
    // both readers are alive, and neither pins the log
    turn_off(&s).unwrap();
    drop((empty, read));
}

#[test]
fn retention_keeps_what_a_pin_holds_and_resumes_after_it_goes() {
    for persistent in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let s = match persistent {
            true => Store::open(dir.path(), options()).unwrap(),
            false => Store::in_memory(options()),
        };
        fill(&s);
        let log = s.change_log().unwrap().clone();
        assert!(log.status().segments > 3, "{:?}", log.status());
        let all = HistoryQuery::default();
        let want: Vec<Key> = log
            .query(&all, 36)
            .unwrap()
            .changes
            .iter()
            .map(key)
            .collect();
        // the segments, oldest first, and the first commit retention keeps when the
        // oldest pin is `pin`: two commits are kept, so a segment ending before 35 goes
        let segs: Vec<(u64, u64)> = log
            .inner
            .lock()
            .segs
            .iter()
            .map(|g| (g.first, g.last))
            .collect();
        let kept = |pin: u64| segs.iter().find(|g| g.1 >= pin.min(35)).unwrap().0;
        let oldest = || log.inner.lock().segs[0].first;
        assert!(kept(25) > segs[0].0 && kept(35) > kept(25), "{segs:?}");
        let mut pages = log.pages(all.clone(), 36).unwrap();
        let mut got: Vec<Key> = pages
            .next(3, usize::MAX, &mut |_| Ok(()))
            .unwrap()
            .changes
            .iter()
            .map(key)
            .collect();
        // a later reader's pin keeps less than the first's
        let later = log
            .pages(
                HistoryQuery {
                    from: Some(HistoryBound::Commit(25)),
                    ..Default::default()
                },
                36,
            )
            .unwrap();
        s.set_change_log_settings(ChangeLogSettings {
            keep_commits: Some(2),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(
            oldest(),
            segs[0].0,
            "the first reader's pin keeps every segment"
        );
        loop {
            let page = pages.next(3, usize::MAX, &mut |_| Ok(())).unwrap();
            if page.changes.is_empty() {
                break;
            }
            got.extend(page.changes.iter().map(key));
        }
        assert_eq!(got, want, "persistent={persistent}");
        // the first pin went with the end of its range; the later one still holds
        log.enforce(None).unwrap();
        assert_eq!(oldest(), kept(25), "{segs:?}");
        drop(later);
        log.enforce(None).unwrap();
        assert_eq!(oldest(), kept(35), "{segs:?}");
    }
}

fn cap_admit(limit: u64) -> impl FnMut(u64) -> Result<()> {
    move |bytes| {
        if bytes > limit {
            Err(Error::BudgetExceeded(crate::error::Budget {
                kind: crate::BudgetKind::Memory,
                limit,
                requested: bytes,
            }))
        } else {
            Ok(())
        }
    }
}

fn drain_capped(
    log: &Arc<ChangeLog>,
    q: &HistoryQuery,
    upto: u64,
    budget: usize,
    cap: u64,
) -> Result<(Vec<Key>, u64)> {
    let mut pages = log.pages(q.clone(), upto)?;
    let mut out = Vec::new();
    let mut peak = 0u64;
    let mut admit = cap_admit(cap);
    loop {
        let page = pages.next(budget, usize::MAX, &mut |b| {
            peak = peak.max(b);
            admit(b)
        })?;
        assert!(!page.truncated);
        if page.changes.is_empty() {
            assert!(pages.done(), "empty page must end the read");
            break;
        }
        out.extend(page.changes.iter().map(key));
    }
    Ok((out, peak))
}

/// Descending read-only paging skips segments whose `first > to`, never admitting
/// oversized commits from later segments outside the requested commit range.
#[test]
fn readonly_descending_skips_segments_above_to() {
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(dir.path(), options()).unwrap();
    s.change_log().unwrap().set_background(false);
    for i in 1..=5u32 {
        upd(&s, &format!("INSERT DATA {{ <urn:s{i}> <urn:p> \"{i}\" }}"));
    }
    // Seal the first segment before placing a 2 MiB record in a later segment (first > 5).
    upd(
        &s,
        &format!(
            "INSERT DATA {{ <urn:seal> <urn:p> \"{}\" }}",
            "x".repeat(6000)
        ),
    );
    upd(
        &s,
        &format!(
            "INSERT DATA {{ <urn:huge> <urn:p> \"{}\" }}",
            "y".repeat(2 << 20)
        ),
    );
    s.flush_change_log().unwrap();
    let head = s.head_commit().seq;
    assert_eq!(head, 7);
    let normal = s.change_log().unwrap().clone();
    assert!(
        normal
            .inner
            .lock()
            .segs
            .iter()
            .any(|seg| seg.first > 5 && seg.bytes >= (2 << 20)),
        "fixture must place the 2 MiB commit in a segment with first > 5"
    );
    let ro = read_only(dir.path(), &normal, head, head);
    let cap = 256 << 10;
    for descending in [false, true] {
        let q = HistoryQuery {
            from: Some(HistoryBound::Commit(1)),
            to: Some(HistoryBound::Commit(5)),
            descending,
            ..Default::default()
        };
        let want: Vec<Key> = normal
            .query(&q, head)
            .unwrap()
            .changes
            .iter()
            .map(key)
            .collect();
        assert_eq!(want.len(), 5);
        for budget in [1, 4096] {
            let (got, peak) = drain_capped(&ro, &q, head, budget, cap)
                .unwrap_or_else(|e| panic!("descending={descending} budget={budget}: {e}"));
            assert_eq!(got, want, "descending={descending} budget={budget}");
            assert!(peak <= cap, "peak {peak} > cap {cap}");
        }
    }
}

/// Both ascending and descending read-only paging stop once a validated record covers
/// `to`, never admitting an oversized commit `to + 1` in the same segment.
#[test]
fn readonly_pages_stop_before_the_record_after_to() {
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(
        dir.path(),
        StoreOptions {
            change_log_segment_bytes: 16 << 20,
            ..Default::default()
        },
    )
    .unwrap();
    s.change_log().unwrap().set_background(false);
    for i in 1..=5u32 {
        upd(&s, &format!("INSERT DATA {{ <urn:s{i}> <urn:p> \"{i}\" }}"));
    }
    upd(
        &s,
        &format!(
            "INSERT DATA {{ <urn:huge> <urn:p> \"{}\" }}",
            "z".repeat(2 << 20)
        ),
    );
    s.flush_change_log().unwrap();
    let head = s.head_commit().seq;
    assert_eq!(head, 6);
    let normal = s.change_log().unwrap().clone();
    assert_eq!(
        normal.status().segments,
        1,
        "fixture must hold commits 1..=6 in one segment"
    );
    let ro = read_only(dir.path(), &normal, head, head);
    let cap = 256 << 10;
    for descending in [false, true] {
        let q = HistoryQuery {
            from: Some(HistoryBound::Commit(1)),
            to: Some(HistoryBound::Commit(5)),
            descending,
            ..Default::default()
        };
        let want: Vec<Key> = normal
            .query(&q, head)
            .unwrap()
            .changes
            .iter()
            .map(key)
            .collect();
        assert_eq!(want.len(), 5);
        for budget in [1, 4096] {
            let (got, peak) = drain_capped(&ro, &q, head, budget, cap)
                .unwrap_or_else(|e| panic!("descending={descending} budget={budget}: {e}"));
            assert_eq!(got, want, "descending={descending} budget={budget}");
            assert!(peak <= cap, "peak {peak} > cap {cap}");
        }
    }
}

/// A zero page budget makes progress in every log kind and direction, while `limit == 0`
/// and a filter matching no rows return terminal empty pages.
#[test]
fn zero_page_budget_makes_progress_in_every_log_kind() {
    let dir = tempfile::tempdir().unwrap();
    let mem = Store::in_memory(options());
    let disk = Store::open(dir.path(), options()).unwrap();
    for s in [&mem, &disk] {
        s.change_log().unwrap().set_background(false);
        for i in 1..=4u32 {
            upd(
                s,
                &format!("INSERT DATA {{ <urn:s{i}> <urn:p> \"{i}a\" , \"{i}b\" }}"),
            );
        }
        s.flush_change_log().unwrap();
    }
    let mem_log = mem.change_log().unwrap().clone();
    let disk_log = disk.change_log().unwrap().clone();
    let ro_log = read_only(dir.path(), &disk_log, 4, 4);
    let logs = [
        ("memory", mem_log),
        ("persistent", disk_log),
        ("read-only", ro_log),
    ];
    for (kind, log) in logs {
        for descending in [false, true] {
            let q = HistoryQuery {
                descending,
                ..Default::default()
            };
            let want: Vec<Key> = log.query(&q, 4).unwrap().changes.iter().map(key).collect();
            assert_eq!(want.len(), 8);
            let mut pages = log.pages(q.clone(), 4).unwrap();
            let mut got = Vec::new();
            let mut ended = false;
            for _ in 0..want.len() + 2 {
                let page = pages.next(0, usize::MAX, &mut |_| Ok(())).unwrap();
                assert!(!page.truncated, "{kind} descending={descending}");
                if page.changes.is_empty() {
                    assert!(
                        pages.done(),
                        "{kind} descending={descending}: empty page was not terminal"
                    );
                    ended = true;
                    break;
                }
                got.extend(page.changes.iter().map(key));
            }
            assert!(
                ended,
                "{kind} descending={descending}: bounded loop did not finish"
            );
            assert_eq!(got, want, "{kind} descending={descending}");
            let extra = pages.next(0, usize::MAX, &mut |_| Ok(())).unwrap();
            assert!(extra.changes.is_empty() && !extra.truncated && pages.done());

            // A zero limit ends a live range even with cancellation pending.
            let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let mut lim0 = log
                .pages(
                    HistoryQuery {
                        cancel: Some(cancel.clone()),
                        ..q
                    },
                    4,
                )
                .unwrap();
            assert!(!lim0.done());
            assert_eq!(lim0.pin.is_some(), log.readonly.is_none());
            cancel.store(true, Ordering::Relaxed);
            let mut admissions = 0;
            let mut admit = |_| {
                admissions += 1;
                Ok(())
            };
            let p0 = lim0.next(0, 0, &mut admit).unwrap_or_else(|err| {
                panic!("{kind} descending={descending}: zero limit must terminate: {err}")
            });
            assert!(p0.changes.is_empty() && p0.truncated && lim0.done());
            assert!(lim0.pin.is_none());
            assert!(log.pins.lock().is_empty());
            let extra = lim0.next(1, 1, &mut admit).unwrap();
            assert!(extra.changes.is_empty() && !extra.truncated && lim0.done());
            assert_eq!(admissions, 0);

            // filter matching no rows returns a terminal empty page
            let none_q = HistoryQuery {
                predicates: vec![oxrdf::NamedNode::new("urn:no-such-pred").unwrap()],
                descending,
                ..Default::default()
            };
            let mut none = log.pages(none_q, 4).unwrap();
            let pn = none.next(0, usize::MAX, &mut |_| Ok(())).unwrap();
            assert!(pn.changes.is_empty() && !pn.truncated && none.done());
        }
    }
}

/// Writable history paging stops immediately with `Error::Cancelled` when cancellation is
/// raised during the first nonzero record admission, with no subsequent growth and no
/// leaked reader pin after drop.
#[test]
fn a_writable_page_observes_cancellation_during_record_admission() {
    use std::sync::atomic::AtomicBool;

    for persistent in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let s = match persistent {
            true => Store::open(dir.path(), options()).unwrap(),
            false => Store::in_memory(options()),
        };
        s.change_log().unwrap().set_background(false);
        let body: String = (0..4_200)
            .map(|j| format!("<urn:s> <urn:p> {j} . "))
            .collect();
        upd(&s, &format!("INSERT DATA {{ {body} }}"));
        s.flush_change_log().unwrap();
        let log = s.change_log().unwrap().clone();

        for descending in [false, true] {
            let cancel = Arc::new(AtomicBool::new(false));
            let q = HistoryQuery {
                cancel: Some(cancel.clone()),
                descending,
                ..Default::default()
            };
            let mut pages = log.pages(q, 1).unwrap();
            let mut flagged = false;
            let mut after_flag = 0usize;
            let res = pages.next(4096, usize::MAX, &mut |b| {
                if flagged {
                    after_flag += 1;
                } else if b > 0 {
                    flagged = true;
                    cancel.store(true, Ordering::Relaxed);
                }
                Ok(())
            });
            assert!(
                matches!(res, Err(Error::Cancelled)),
                "persistent={persistent} descending={descending}: got {:?}",
                res.map(|p| p.changes.len())
            );
            assert!(flagged, "persistent={persistent} descending={descending}");
            assert_eq!(
                after_flag, 0,
                "persistent={persistent} descending={descending}: admissions continued after cancellation"
            );
            drop(pages);
            assert!(log.pins.lock().is_empty());
        }
        turn_off(&s).unwrap();
    }
}

/// Writable history paging stops immediately with `Error::Cancelled` when cancellation is
/// raised during page/change growth admission after record decode.
#[test]
fn a_writable_page_observes_cancellation_during_change_admission() {
    use std::sync::atomic::AtomicBool;

    for persistent in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let s = match persistent {
            true => Store::open(dir.path(), options()).unwrap(),
            false => Store::in_memory(options()),
        };
        s.change_log().unwrap().set_background(false);
        let body: String = (0..4_200)
            .map(|j| format!("<urn:s> <urn:p> {j} . "))
            .collect();
        upd(&s, &format!("INSERT DATA {{ {body} }}"));
        s.flush_change_log().unwrap();
        let log = s.change_log().unwrap().clone();

        for descending in [false, true] {
            let cancel = Arc::new(AtomicBool::new(false));
            let q = HistoryQuery {
                cancel: Some(cancel.clone()),
                descending,
                ..Default::default()
            };
            let mut pages = log.pages(q, 1).unwrap();
            let mut nonzero = 0usize;
            let mut flagged = false;
            let mut after_flag = 0usize;
            let res = pages.next(4096, usize::MAX, &mut |b| {
                if flagged {
                    after_flag += 1;
                } else if b > 0 {
                    nonzero += 1;
                    // Past record decode (1..3 admissions) and initial 64-slot reserve,
                    // right inside change/page-growth admission well before change 4,200.
                    if nonzero == 70 {
                        flagged = true;
                        cancel.store(true, Ordering::Relaxed);
                    }
                }
                Ok(())
            });
            assert!(
                matches!(res, Err(Error::Cancelled)),
                "persistent={persistent} descending={descending}: got {:?}",
                res.map(|p| p.changes.len())
            );
            assert!(flagged, "persistent={persistent} descending={descending}");
            assert_eq!(
                after_flag, 0,
                "persistent={persistent} descending={descending}: change admissions continued after cancellation"
            );
            drop(pages);
            assert!(log.pins.lock().is_empty());
        }
        turn_off(&s).unwrap();
    }
}

#[test]
fn pager_only_next_preserves_query_stop_controls() {
    use std::sync::atomic::AtomicBool;

    let s = Store::in_memory(options());
    fill(&s);
    let log = s.change_log().unwrap().clone();
    let q = HistoryQuery {
        deadline: Some(Instant::now() - Duration::from_secs(1)),
        ..Default::default()
    };
    let mut pages = log.pages(q, 36).unwrap();
    assert!(!pages.done());
    assert!(matches!(
        pages.next(3, usize::MAX, &mut |_| Ok(())),
        Err(Error::Timeout)
    ));
    drop(pages);

    let cancel = Arc::new(AtomicBool::new(false));
    let q = HistoryQuery {
        cancel: Some(cancel.clone()),
        ..Default::default()
    };
    let mut pages = log.pages(q, 36).unwrap();
    assert!(!pages.done());
    cancel.store(true, Ordering::Relaxed);
    assert!(matches!(
        pages.next(3, usize::MAX, &mut |_| Ok(())),
        Err(Error::Cancelled)
    ));
}

/// Additional coverage for read-only upper-bound stopping: `to` inside a gap,
/// `to == through`, `from > to`, unmatched filter, damaged tail after `to`, damage
/// before `to`, and multiple page resumptions within one reverse offset list.
#[test]
fn readonly_upper_bound_edge_cases() {
    let cap = 256 << 10;

    // 1. Upper bound inside a gap, followed by an oversized commit in the same segment.
    {
        let dir = tempfile::tempdir().unwrap();
        let s = Store::open(
            dir.path(),
            StoreOptions {
                change_log_segment_bytes: 16 << 20,
                ..Default::default()
            },
        )
        .unwrap();
        s.change_log().unwrap().set_background(false);
        turn_off(&s).unwrap();
        for i in 1..=8u32 {
            upd(&s, &format!("INSERT DATA {{ <urn:lost:{i}> <urn:p> {i} }}"));
        }
        s.set_change_log_settings(ChangeLogSettings::default())
            .unwrap();
        upd(
            &s,
            &format!(
                "INSERT DATA {{ <urn:huge9> <urn:p> \"{}\" }}",
                "g".repeat(2 << 20)
            ),
        );
        s.flush_change_log().unwrap();
        let normal = s.change_log().unwrap().clone();
        assert_eq!(normal.status().segments, 1);
        let ro = read_only(dir.path(), &normal, 9, 9);
        for descending in [false, true] {
            let q = HistoryQuery {
                from: Some(HistoryBound::Commit(1)),
                to: Some(HistoryBound::Commit(5)),
                descending,
                ..Default::default()
            };
            let (got, peak) = drain_capped(&ro, &q, 9, 1, cap).unwrap();
            assert!(got.is_empty(), "descending={descending}");
            assert!(peak <= cap, "peak {peak} > cap {cap}");
        }
    }

    // 2. Same-segment commits 1..=5 + oversized 6: to == through (when captured through 5),
    //    from > to, unmatched filter, and multiple page resumptions within one reverse list.
    {
        let dir = tempfile::tempdir().unwrap();
        let s = Store::open(
            dir.path(),
            StoreOptions {
                change_log_segment_bytes: 16 << 20,
                ..Default::default()
            },
        )
        .unwrap();
        s.change_log().unwrap().set_background(false);
        for i in 1..=5u32 {
            upd(&s, &format!("INSERT DATA {{ <urn:s{i}> <urn:p> \"{i}\" }}"));
        }
        upd(
            &s,
            &format!(
                "INSERT DATA {{ <urn:huge6> <urn:p> \"{}\" }}",
                "h".repeat(2 << 20)
            ),
        );
        s.flush_change_log().unwrap();
        let normal = s.change_log().unwrap().clone();
        assert_eq!(normal.status().segments, 1);

        // to == through (through = 5, head = 6) never admits commit 6
        let ro5 = read_only(dir.path(), &normal, 5, 6);
        for descending in [false, true] {
            let q = HistoryQuery {
                from: Some(HistoryBound::Commit(1)),
                to: Some(HistoryBound::Commit(5)),
                descending,
                ..Default::default()
            };
            let want: Vec<Key> = normal
                .query(&q, 5)
                .unwrap()
                .changes
                .iter()
                .map(key)
                .collect();
            let (got, peak) = drain_capped(&ro5, &q, 6, 1, cap).unwrap();
            assert_eq!(got, want, "to == through descending={descending}");
            assert!(peak <= cap);
        }

        let ro6 = read_only(dir.path(), &normal, 6, 6);
        // from > to
        for descending in [false, true] {
            let q = HistoryQuery {
                from: Some(HistoryBound::Commit(5)),
                to: Some(HistoryBound::Commit(2)),
                descending,
                ..Default::default()
            };
            let (got, peak) = drain_capped(&ro6, &q, 6, 1, cap).unwrap();
            assert!(got.is_empty());
            assert_eq!(peak, 0);
        }
        // No matching filter rows with oversized commit 6 after `to = 5`
        for descending in [false, true] {
            let q = HistoryQuery {
                from: Some(HistoryBound::Commit(1)),
                to: Some(HistoryBound::Commit(5)),
                predicates: vec![oxrdf::NamedNode::new("urn:unmatched").unwrap()],
                descending,
                ..Default::default()
            };
            let (got, peak) = drain_capped(&ro6, &q, 6, 1, cap).unwrap();
            assert!(got.is_empty());
            assert!(peak <= cap);
        }
        // Multiple page resumptions within one reverse offset list (commits 5, 4, 3, 2, 1)
        let desc = HistoryQuery {
            from: Some(HistoryBound::Commit(1)),
            to: Some(HistoryBound::Commit(5)),
            descending: true,
            ..Default::default()
        };
        let mut pages = ro6.pages(desc, 6).unwrap();
        let mut seqs = Vec::new();
        loop {
            let page = pages.next(1, usize::MAX, &mut cap_admit(cap)).unwrap();
            if page.changes.is_empty() {
                assert!(pages.done());
                break;
            }
            assert_eq!(page.changes.len(), 1);
            seqs.push(page.changes[0].commit.seq);
        }
        assert_eq!(seqs, vec![5, 4, 3, 2, 1]);

        // 3. Damaged tail after `to`: corrupt commit 6's body on disk, commits 1..=5 stay readable.
        let seg_path = dir.path().join(CHANGES_DIR).join(seg_name(1));
        let offset6 = {
            let mut inner = normal.inner.lock();
            let ix = normal.index(&mut inner, 0).unwrap();
            ix.recs[5].offset
        };
        let mut raw = std::fs::read(&seg_path).unwrap();
        let corrupt_at = offset6 as usize + 12;
        raw[corrupt_at] ^= 0xff;
        std::fs::write(&seg_path, &raw).unwrap();
        let ro_tail = read_only(dir.path(), &normal, 6, 6);
        for descending in [false, true] {
            let q = HistoryQuery {
                from: Some(HistoryBound::Commit(1)),
                to: Some(HistoryBound::Commit(5)),
                descending,
                ..Default::default()
            };
            let (got, peak) = drain_capped(&ro_tail, &q, 6, 1, cap).unwrap();
            let expected_seqs: Vec<u64> = if descending {
                vec![5, 4, 3, 2, 1]
            } else {
                vec![1, 2, 3, 4, 5]
            };
            assert_eq!(
                got.iter().map(|k| k.0).collect::<Vec<_>>(),
                expected_seqs,
                "damaged tail after to descending={descending}"
            );
            assert!(peak <= cap);
        }

        // 4. Damage before `to`: corrupt commit 4 on disk -> stops at valid prefix 1..=3.
        let offset4 = {
            let mut inner = normal.inner.lock();
            let ix = normal.index(&mut inner, 0).unwrap();
            ix.recs[3].offset
        };
        raw[offset4 as usize + 12] ^= 0xff;
        std::fs::write(&seg_path, &raw).unwrap();
        let ro_mid = read_only(dir.path(), &normal, 6, 6);
        for descending in [false, true] {
            let q = HistoryQuery {
                from: Some(HistoryBound::Commit(1)),
                to: Some(HistoryBound::Commit(5)),
                descending,
                ..Default::default()
            };
            let (got, peak) = drain_capped(&ro_mid, &q, 6, 1, cap).unwrap();
            let expected_seqs: Vec<u64> = if descending {
                vec![3, 2, 1]
            } else {
                vec![1, 2, 3]
            };
            assert_eq!(
                got.iter().map(|k| k.0).collect::<Vec<_>>(),
                expected_seqs,
                "damage before to descending={descending}"
            );
            assert!(peak <= cap);
        }
    }
}

#[test]
fn newest_page_skips_an_oversized_older_body_and_accounts_for_offset_growth() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(
        dir.path(),
        StoreOptions {
            change_log_segment_bytes: 16 << 20,
            ..Default::default()
        },
    )
    .unwrap();
    let normal = store.change_log().unwrap();
    normal.set_background(false);
    upd(
        &store,
        &format!(
            "INSERT DATA {{ <urn:huge> <urn:p> \"{}\" }}",
            "z".repeat(2 << 20)
        ),
    );
    for i in 2..=35 {
        upd(&store, &format!("INSERT DATA {{ <urn:s{i}> <urn:p> {i} }}"));
    }
    store.flush_change_log().unwrap();
    assert_eq!(normal.status().segments, 1);
    let ro = read_only(dir.path(), normal, 35, 35);
    // The newest two rows exhaust the row budget before the large
    // record is reached. Walking the prefix must not decode that body.
    use crate::sparql::{CursorOptions, QueryOptions, select_cursor};
    let snapshot = |log| {
        Arc::new(
            crate::store::SnapshotBuilder::of_base(&store.snapshot())
                .change_log(Some(log))
                .build(),
        )
    };
    let query = "PREFIX hist: <urn:x-sparkles:history#>
        SELECT ?op { SERVICE hist:changes { << ?s ?p ?o >> hist:op ?op ; hist:order hist:descending } }";
    let opts = QueryOptions {
        max_rows: Some(1),
        max_memory_bytes: Some(512 << 10),
        no_cache: true,
        ..Default::default()
    };
    let mut cursor =
        select_cursor(snapshot(ro.clone()), query, &opts, &Default::default()).unwrap();
    assert!(
        matches!(cursor.next_batch(), Err(Error::BudgetExceeded(b)) if b.kind == crate::error::BudgetKind::Rows)
    );
    drop(cursor);
    let mut retained = 0;
    for to in [16, 17, 33] {
        let q = HistoryQuery {
            descending: true,
            to: Some(HistoryBound::Commit(to)),
            ..Default::default()
        };
        let mut pages = ro.pages(q, 35).unwrap();
        let mut admit = cap_admit(64 << 10);
        let page = pages.next(1, usize::MAX, &mut admit).unwrap();
        assert_eq!(page.changes[0].commit.seq, to);
        drop(page);
        pages
            .page_dropped(&mut |bytes| {
                assert!(bytes > retained);
                retained = bytes;
                Ok(())
            })
            .unwrap();
        for seq in (2..to).rev() {
            let page = pages.next(1, usize::MAX, &mut admit).unwrap();
            assert_eq!(page.changes[0].commit.seq, seq);
        }
        assert!(matches!(
            pages.next(1, usize::MAX, &mut admit),
            Err(Error::BudgetExceeded(_))
        ));
    }
    // One full page ends inside this same segment. Only the offsets,
    // not the page's records, must survive until the following pull.
    let body: String = (0..4096)
        .map(|i| format!("<urn:x{i}> <urn:p> {i} . "))
        .collect();
    upd(&store, &format!("INSERT DATA {{ {body} }}"));
    store.flush_change_log().unwrap();
    assert_eq!(normal.status().segments, 1);
    let ro = read_only(dir.path(), normal, 36, 36);
    let q = query.replace("hist:order", "hist:from 2 ; hist:order");
    let mut cursor = select_cursor(
        snapshot(ro),
        &q,
        &QueryOptions {
            no_cache: true,
            ..Default::default()
        },
        &CursorOptions {
            batch_rows: 4096,
            ..Default::default()
        },
    )
    .unwrap();
    let meter = cursor.memory_meter();
    assert_eq!(cursor.next_batch().unwrap().unwrap().len(), 4096);
    let between = meter.live_bytes();
    assert_eq!(cursor.next_batch().unwrap().unwrap().len(), 34);
    assert!(cursor.next_batch().unwrap().is_none());
    assert!(between >= meter.live_bytes() + retained);
}

#[test]
fn deletion_during_a_pinned_read_reports_a_history_conflict() {
    // Windows cannot move the entire directory while the writer holds
    // the tail open. Branch retirement can still move individual files.
    check_pinned_deletion(|_, log| {
        let inner = log.inner.lock();
        assert!(inner.segs[1].sealed);
        inner.segs[1].path.clone().unwrap()
    });
    #[cfg(not(windows))]
    check_pinned_deletion(|root, _| root.join(CHANGES_DIR));
}

fn check_pinned_deletion(deleted: impl FnOnce(&Path, &ChangeLog) -> PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path(), options()).unwrap();
    fill(&store);
    let log = store.change_log().unwrap();
    let mut pages = log.pages(HistoryQuery::default(), 36).unwrap();
    assert!(
        !pages
            .next(1, usize::MAX, &mut |_| Ok(()))
            .unwrap()
            .changes
            .is_empty()
    );
    std::fs::rename(deleted(dir.path(), log), dir.path().join("deleted")).unwrap();
    assert!(matches!(pages.next(4096, usize::MAX, &mut |_| Ok(())),
        Err(Error::Conflict(message)) if message.contains("deleted")));
}

/// A same-head adoption on a replica empties the log. A reader that has read some of the
/// old history must not end as if the rest of its range had no changes.
#[test]
fn replacing_the_log_between_two_pulls_ends_the_read_with_an_error() {
    let store = Store::in_memory(options());
    fill(&store);
    let log = store.change_log().unwrap();
    let mut pages = log.pages(HistoryQuery::default(), 36).unwrap();
    let first = pages.next(1, usize::MAX, &mut |_| Ok(())).unwrap();
    assert!(!first.changes.is_empty() && !pages.done());
    log.remove_all().unwrap();
    for _ in 0..2 {
        assert!(matches!(pages.next(1, usize::MAX, &mut |_| Ok(())),
            Err(Error::Conflict(message)) if message.contains("replaced")));
    }
    // a read that starts after it reports the commits as unrecorded
    let r = store.history_changes(&HistoryQuery::default()).unwrap();
    assert!(r.changes.is_empty());
    assert_eq!((r.unrecorded[0].from, r.unrecorded[0].to), (1, 36));
}
