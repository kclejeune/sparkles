use super::*;
use crate::budgeted::Unlimited;
use crate::replication::v2::{Body, DataCommit, IdentityMap, SettingsUpdate, TermStart};
use std::collections::BTreeMap;
use std::sync::mpsc;
use std::time::Duration;

fn genesis() -> StreamCut {
    StreamCut::genesis(Uuid::from_u128(0x51), Uuid::from_u128(0xd1)).unwrap()
}

fn prepared(n: u8) -> Prepared {
    Prepared {
        tag: 1,
        payload_digest: [n; 32],
    }
}

/// The public IDs of main and two branches.
const MEMBERS: [u128; 3] = [0xd1, 0xb1, 0xb2];

/// The empty cut of a family with two branches.
fn family() -> StreamCut {
    let mut cut = genesis();
    cut.heads = MEMBERS.map(|m| (Uuid::from_u128(m), 0)).into();
    cut
}

fn found(p: Prepared, stamp: RecordStamp, member: usize, seq: u64) -> Found {
    Found::Commit {
        stamp,
        branch_id: Uuid::from_u128(MEMBERS[member]),
        seq,
        payload_digest: p.payload_digest,
    }
}

fn recover(cut: &StreamCut, sources: &[Vec<Found>], required: u64) -> Result<Recovered> {
    recover_with(cut, sources, required, &Unlimited)
}

fn read_journal(path: &Path) -> Result<JournalImage> {
    read_journal_with(path, &Unlimited)
}

fn parse_journal(bytes: &[u8], path: &Path) -> Result<JournalImage> {
    scan(&mut { bytes }, bytes.len() as u64, path, &Unlimited)
}

/// A term start after `cut` that promotes main to `new_id` in the given term.
fn term_after(cut: &StreamCut, new_id: u128, incarnation: u128, epoch: u64) -> EnvelopeV2 {
    let before = match &cut.term {
        Some(t) => t.identities.clone(),
        None => IdentityMap::genesis(cut.dataset_id),
    };
    let head = cut.heads[&cut.dataset_id];
    let new_id = Uuid::from_u128(new_id);
    let identities = before.promoted(new_id, head, cut.stream_pos).unwrap();
    let mut header = cut.next_header().unwrap();
    header.dataset_id = new_id;
    header.lineage = identities.digest().unwrap();
    header.cluster_incarnation = Uuid::from_u128(incarnation);
    header.fencing_epoch = epoch;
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
    EnvelopeV2::new(header, EventV2::TermStart(term), Body::None).unwrap()
}

/// A valid bulk commit after `cut`, whose generation travels beside it.
fn bulk_after(cut: &StreamCut) -> EnvelopeV2 {
    let commit = crate::commit::CommitInfo {
        seq: cut.heads[&cut.dataset_id] + 1,
        timestamp_ms: 1,
        kind: crate::commit::CommitKind::Update,
        inserted: 0,
        deleted: 0,
        quads: 0,
        generation: 1,
        bulk: true,
        exact: true,
        reconstructed: false,
        default_graph: true,
        unvalidated: false,
    };
    let event = EventV2::DataCommit(DataCommit {
        branch_id: cut.dataset_id,
        commit,
        next_bnode: 0,
        message: None,
        digest: None,
        merged_from: None,
        bnode_map: None,
        configuration: None,
        control: None,
        changes: crate::replication::compute_changes_hash(&[]),
    });
    EnvelopeV2::new(cut.next_header().unwrap(), event, Body::Copy).unwrap()
}

fn settings_after(cut: &StreamCut, tag: &str) -> EnvelopeV2 {
    let event = EventV2::SettingsUpdate(SettingsUpdate {
        previous_tag: cut.settings_tag.clone().unwrap_or_default(),
        tag: tag.into(),
        files: BTreeMap::new(),
        prefixes: BTreeMap::new(),
        managed: None,
        evidence: None,
    });
    EnvelopeV2::new(cut.next_header().unwrap(), event, Body::None).unwrap()
}

/// A second member that finishes its sync first shows nothing until the first has.
#[test]
fn two_member_prefix() {
    let order = FamilySequencer::new(&genesis()).unwrap();
    let a = order.reserve(&[prepared(1), prepared(2)]).unwrap();
    let b = order.reserve(&[prepared(3)]).unwrap();
    assert_eq!(
        [a.stamps(), b.stamps()]
            .concat()
            .iter()
            .map(|s| s.stream_pos)
            .collect::<Vec<_>>(),
        [1, 2, 3]
    );
    b.durable();
    assert_eq!((order.durable(), order.exposed()), (0, 0));
    assert!(b.expose(3).is_err());

    let (tx, rx) = mpsc::channel();
    let waiter = std::thread::spawn(move || {
        b.await_turn().unwrap();
        tx.send(()).unwrap();
        b.expose(3).unwrap();
    });
    assert!(rx.recv_timeout(Duration::from_millis(50)).is_err());
    a.durable();
    assert_eq!((order.durable(), order.exposed()), (3, 0));
    a.await_turn().unwrap();
    a.expose(1).unwrap();
    // half of the first batch does not let the second one in
    assert!(rx.recv_timeout(Duration::from_millis(50)).is_err());
    assert!(a.expose(1).is_err());
    a.expose(2).unwrap();
    waiter.join().unwrap();
    assert_eq!(order.exposed(), 3);
    drop(a);
    order.wait_idle().unwrap();
}

/// A panic or an error after the claim stops the order there. The batch before it still
/// finishes, and every waiter behind it wakes with an error.
#[test]
fn ordered_fence_unwind() {
    let order = FamilySequencer::new(&genesis()).unwrap();
    let a = order.reserve(&[prepared(1)]).unwrap();
    let b = order.reserve(&[prepared(2)]).unwrap();
    let c = order.reserve(&[prepared(3)]).unwrap();
    c.durable();
    let waiter = std::thread::spawn(move || c.await_turn().is_err());
    let unwound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
        let _b = b;
        std::panic::resume_unwind(Box::new("a failed sync"));
    }));
    assert!(unwound.is_err());
    assert!(waiter.join().unwrap());
    assert!(order.reserve(&[prepared(4)]).is_err());
    assert!(order.try_exclusive().is_err());
    a.durable();
    a.await_turn().unwrap();
    a.expose(1).unwrap();
    assert_eq!((order.exposed(), order.durable()), (1, 1));
    assert!(order.wait_idle().is_err());
}

#[test]
fn a_partly_published_batch_fails_only_its_rest() {
    let order = FamilySequencer::new(&genesis()).unwrap();
    let a = order.reserve(&[prepared(1), prepared(2)]).unwrap();
    a.durable();
    a.await_turn().unwrap();
    a.expose(1).unwrap();
    drop(a);
    assert_eq!(order.exposed(), 1);
    assert!(order.reserve(&[prepared(3)]).is_err());
}

#[test]
fn an_exclusive_turn_needs_an_idle_order_and_blocks_claims() {
    let order = FamilySequencer::new(&genesis()).unwrap();
    let a = order.reserve(&[prepared(1)]).unwrap();
    assert!(order.try_exclusive().unwrap().is_none());
    a.durable();
    a.expose(1).unwrap();

    let turn = order.try_exclusive().unwrap().unwrap();
    assert!(order.try_exclusive().unwrap().is_none());
    let other = order.clone();
    let (tx, rx) = mpsc::channel();
    let blocked = std::thread::spawn(move || {
        let f = other.reserve(&[prepared(3)]).unwrap();
        tx.send(f.stamps()[0].stream_pos).unwrap();
        f.durable();
        f.await_turn().unwrap();
        f.expose(3).unwrap();
    });
    assert!(rx.recv_timeout(Duration::from_millis(50)).is_err());
    let f = turn.reserve(&[prepared(2)]).unwrap();
    f.durable();
    f.await_turn().unwrap();
    f.expose(2).unwrap();
    assert!(rx.recv_timeout(Duration::from_millis(50)).is_err());
    drop(f);
    assert_eq!(rx.recv().unwrap(), 3);
    blocked.join().unwrap();
    // an unused turn costs nothing
    drop(order.try_exclusive().unwrap().unwrap());
    assert_eq!(order.exposed(), 3);
    order.wait_idle().unwrap();
}

#[test]
fn positions_do_not_wrap() {
    let mut cut = genesis();
    cut.stream_pos = u64::MAX - 1;
    cut.record_hash = [1; 32];
    cut.anchor = crate::replication::v2::AnchorKind::Chain;
    let order = FamilySequencer::new(&cut).unwrap();
    assert!(order.reserve(&[prepared(1)]).is_err());
    assert!(order.reserve(&[]).is_err());
    // the refusals claimed nothing
    order.wait_idle().unwrap();
    cut.stream_pos = u64::MAX;
    assert!(FamilySequencer::new(&cut).is_err());
}

/// Two members and the journal, whose one event is a settings change.
#[test]
fn family_prefix_bfs() {
    explore_family(true);
}

#[test]
fn family_prefix_bfs_of_three_members() {
    explore_family(false);
}

/// Every schedule of three sources, one of which commits a batch of two, with a crash after
/// every step and every choice of the unsynchronized records that reached the disk. The
/// third source is the `journal` or another member.
///
/// The reference is a plain vector of positions. The model checks that nothing visible is
/// ever lost, that nothing is invented, and that a hole is reported as damage exactly when
/// a position after it had been visible.
fn explore_family(journal: bool) {
    #[derive(Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
    struct World {
        /// each source's step: 0 idle, 1 claimed and written, 2 synchronized, 3 published
        step: [u8; 3],
        /// the sources in the order of their claims
        claims: Vec<usize>,
    }
    const COUNT: [u64; 3] = [2, 1, 1];
    // The payload does not depend on the position that the event takes.
    let settings = settings_after(&family(), "a").event;
    let mut seen = std::collections::BTreeSet::new();
    let mut queue = vec![World {
        step: [0; 3],
        claims: vec![],
    }];
    let (mut crashes, mut discarded) = (0, 0);
    while let Some(w) = queue.pop() {
        if !seen.insert(w.clone()) {
            continue;
        }
        // Rebuild the records with the production claim.
        let order = FamilySequencer::new(&family()).unwrap();
        let mut logs: [Vec<Found>; 3] = Default::default();
        let mut reference: Vec<(usize, Hash)> = Vec::new();
        let mut fences = Vec::new();
        for &s in &w.claims {
            let is_event = journal && s == 2;
            let batch: Vec<_> = (0..COUNT[s])
                .map(|i| match is_event {
                    true => Prepared {
                        tag: settings.tag(),
                        payload_digest: settings.payload_digest().unwrap(),
                    },
                    false => prepared((s as u8 + 1) * 10 + i as u8),
                })
                .collect();
            let fence = order.reserve(&batch).unwrap();
            for (p, stamp) in batch.iter().zip(fence.stamps()) {
                let seq = logs[s].len() as u64 + 1;
                logs[s].push(if is_event {
                    let mut header = family().next_header().unwrap();
                    header.stream_pos = stamp.stream_pos;
                    header.parent_record_hash = reference.last().map_or([0; 32], |(_, hash)| *hash);
                    let event = EnvelopeV2::new(header, settings.clone(), Body::None).unwrap();
                    assert_eq!(event.stamp(), *stamp);
                    Found::Event(Arc::new(event))
                } else {
                    found(*p, *stamp, s, seq)
                });
                reference.push((s, stamp.record_hash));
            }
            fences.push((s, fence));
        }
        for (s, fence) in &fences {
            if w.step[*s] >= 2 {
                fence.durable();
            }
        }
        for (s, fence) in &fences {
            if w.step[*s] == 3 {
                fence.await_turn().unwrap();
                for stamp in fence.stamps() {
                    fence.expose(stamp.stream_pos).unwrap();
                }
            }
        }
        let visible = order.exposed();

        // Crash: a synchronized log is whole, and any prefix of another one survives.
        let free: Vec<_> = (0..3).filter(|&s| w.step[s] == 1).collect();
        let mut kept = [0usize; 3];
        fn each(free: &[usize], kept: &mut [usize; 3], f: &mut impl FnMut(&[usize; 3])) {
            let Some((&s, rest)) = free.split_first() else {
                return f(kept);
            };
            for n in 0..=COUNT[s] as usize {
                kept[s] = n;
                each(rest, kept, f);
            }
        }
        for s in 0..3 {
            if w.step[s] >= 2 {
                kept[s] = COUNT[s] as usize;
            }
        }
        each(&free, &mut kept, &mut |kept| {
            crashes += 1;
            let disk: Vec<_> = (0..3).map(|s| logs[s][..kept[s]].to_vec()).collect();
            let mut left = *kept;
            let expected = reference
                .iter()
                .take_while(|(s, _)| {
                    let ok = left[*s] > 0;
                    left[*s] = left[*s].saturating_sub(1);
                    ok
                })
                .count() as u64;
            let r = recover(&family(), &disk, visible).unwrap();
            assert_eq!(r.stream_pos, expected);
            assert!(expected >= visible, "a visible commit was lost");
            assert_eq!(
                r.record_hash,
                expected
                    .checked_sub(1)
                    .map_or([0; 32], |i| reference[i as usize].1)
            );
            assert_eq!(r.keep.iter().sum::<usize>() as u64, expected);
            discarded += kept.iter().sum::<usize>() - expected as usize;
            // Recovering the repaired logs again changes nothing.
            let repaired: Vec<_> = disk
                .iter()
                .zip(&r.keep)
                .map(|(d, k)| d[..*k].to_vec())
                .collect();
            assert_eq!(recover(&family(), &repaired, visible).unwrap(), r);
            // The same hole below a visible position is damage.
            if (expected as usize) < reference.len() {
                assert!(recover(&family(), &disk, expected + 1).is_err());
            }
        });

        for s in 0..3 {
            let mut next = w.clone();
            next.step[s] += 1;
            match w.step[s] {
                0 => next.claims.push(s),
                1 => {}
                2 => {
                    // a publication waits for the one before it
                    let at = w.claims.iter().position(|c| *c == s).unwrap();
                    if at > 0 && w.step[w.claims[at - 1]] != 3 {
                        continue;
                    }
                }
                _ => continue,
            }
            queue.push(next);
        }
    }
    assert!(seen.len() > 100 && crashes > 300 && discarded > 0);
}

#[test]
fn recovery_refuses_forks_and_foreign_records() {
    let order = FamilySequencer::new(&genesis()).unwrap();
    let batch = [prepared(1), prepared(2), prepared(3)];
    let fence = order.reserve(&batch).unwrap();
    let all: Vec<_> = batch
        .iter()
        .zip(fence.stamps())
        .zip(1..)
        .map(|((p, s), seq)| found(*p, *s, 0, seq))
        .collect();
    let of = |picked: &[usize]| picked.iter().map(|&i| all[i].clone()).collect::<Vec<_>>();
    let ok = recover(&genesis(), &[of(&[0, 2]), of(&[1])], 3).unwrap();
    assert_eq!((ok.stream_pos, ok.keep), (3, vec![2, 1]));

    for sources in [
        vec![of(&[0, 1, 2]), of(&[1])],
        vec![of(&[1, 0])],
        // position 1 is lost, and two records claim a position after the hole
        vec![of(&[1]), of(&[1])],
        vec![of(&[0, 2]), of(&[2])],
        vec![of(&[1, 2]), vec![], of(&[2])],
    ] {
        let refused = recover(&genesis(), &sources, 0);
        assert!(matches!(refused, Err(Error::Corrupt(_))), "{refused:?}");
    }
    // the same hole without the second claim is an interrupted write
    let short = recover(&genesis(), &[of(&[0, 2])], 0).unwrap();
    assert_eq!((short.stream_pos, short.keep), (1, vec![1]));
    type Edit = fn(&mut RecordStamp, &mut Uuid, &mut u64, &mut Hash);
    for edit in [
        (|_, _, _, digest| digest[0] ^= 1) as Edit,
        |stamp, _, _, _| stamp.record_hash[0] ^= 1,
        |stamp, _, _, _| {
            stamp.fencing_epoch = 1;
            stamp.cluster_incarnation = Uuid::from_u128(1);
        },
        |_, branch, _, _| *branch = Uuid::from_u128(MEMBERS[1]),
        |_, _, seq, _| *seq += 1,
    ] {
        let mut bad = all.clone();
        let Found::Commit {
            stamp,
            branch_id,
            seq,
            payload_digest,
        } = &mut bad[1]
        else {
            unreachable!()
        };
        edit(stamp, branch_id, seq, payload_digest);
        assert!(matches!(
            recover(&genesis(), &[bad], 0),
            Err(Error::Corrupt(_))
        ));
    }
}

#[test]
fn journal_round_trips_rotates_and_repairs_its_tail() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(FAMILY_LOG_FILE);
    let start = genesis();
    let mut log = FamilyLog::install(&path, &start, &[]).unwrap();
    let mut cuts = vec![start.clone()];
    let mut events = Vec::new();
    for tag in ["a", "b", "c"] {
        let e = settings_after(cuts.last().unwrap(), tag);
        cuts.push(cuts.last().unwrap().follow(&e).unwrap());
        log.append(&e).unwrap();
        events.push(e);
    }
    assert!(log.append(&events[0]).is_err(), "a repeated position");
    let whole = std::fs::read(&path).unwrap();
    let image = read_journal(&path).unwrap();
    assert_eq!(image.valid_len, image.file_len);
    assert_eq!(
        image.events.iter().map(|(e, _)| &**e).collect::<Vec<_>>(),
        events.iter().collect::<Vec<_>>()
    );
    // the header, byte for byte
    assert_eq!(&whole[..12], b"\x89SPKFAM\n\x01\0\0\0");
    assert_eq!(&whole[12..28], start.stream_id.as_bytes());

    // A torn last frame, or a length that grew before its bytes, is an interrupted append.
    let second = image.events[1].1 as usize;
    for torn in [
        whole[..second + 1].to_vec(),
        whole[..whole.len() - 1].to_vec(),
        [&whole[..second], &[0; 500]].concat(),
    ] {
        std::fs::write(&path, &torn).unwrap();
        let image = read_journal(&path).unwrap();
        assert_eq!(image.events.len(), 2);
        assert_eq!(
            std::fs::read(&path).unwrap(),
            torn,
            "reading repairs nothing"
        );
        let mut log = FamilyLog::open(&path, &image, 2).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), whole[..second]);
        log.append(&events[2]).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), whole);
    }

    // Recovery may keep fewer events than the file holds, and never more.
    assert!(FamilyLog::open(&path, &read_journal(&path).unwrap(), 4).is_err());
    assert_eq!(std::fs::read(&path).unwrap(), whole);
    FamilyLog::open(&path, &read_journal(&path).unwrap(), 0).unwrap();
    assert_eq!(read_journal(&path).unwrap().events.len(), 0);

    // Rotation moves the checkpoint and keeps the events after it.
    FamilyLog::install(&path, &cuts[2], &events[2..]).unwrap();
    let image = read_journal(&path).unwrap();
    assert_eq!((image.checkpoint, image.events.len()), (cuts[2].clone(), 1));
    assert!(FamilyLog::install(&path, &cuts[2], &events[1..]).is_err());
    assert_eq!(read_journal(&path).unwrap().events.len(), 1);
}

#[test]
fn journal_refuses_damage_and_unknown_versions() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(FAMILY_LOG_FILE);
    let start = genesis();
    let mut log = FamilyLog::install(&path, &start, &[]).unwrap();
    let a = settings_after(&start, "a");
    let b = settings_after(&start.follow(&a).unwrap(), "b");
    log.append(&a).unwrap();
    log.append(&b).unwrap();
    let whole = std::fs::read(&path).unwrap();
    let image = read_journal(&path).unwrap();
    let first_end = image.events[0].1 as usize;
    // Any flipped bit before the last frame is refused, including one in a length.
    for at in 0..first_end {
        let mut bad = whole.clone();
        bad[at] ^= 0x10;
        assert!(parse_journal(&bad, &path).is_err(), "byte {at}");
    }
    let mut newer = whole.clone();
    newer[8] = 2;
    assert!(matches!(
        parse_journal(&newer, &path),
        Err(Error::Unsupported(_))
    ));
    for (version, kind) in [(2, EVENT), (1, 2)] {
        let body = &whole[first_end + 6..whole.len() - 4];
        let mut f = frame(kind, body).unwrap();
        f[4] = version;
        let end = f.len() - 4;
        let crc = crate::commit::crc32_of(&[&f[..end]]);
        f[end..].copy_from_slice(&crc.to_le_bytes());
        let bad = [&whole[..first_end], &f].concat();
        assert!(matches!(
            parse_journal(&bad, &path),
            Err(Error::Unsupported(_))
        ));
    }
    // a second checkpoint, and none
    let again = [
        &whole[..],
        &frame(CHECKPOINT, &start.encode().unwrap()).unwrap(),
    ]
    .concat();
    assert!(parse_journal(&again, &path).is_err());
    assert!(parse_journal(&whole[..HEADER], &path).is_err());
    // a declared length past the limit allocates nothing and is no frame
    assert!(sealed_body(&u32::MAX.to_le_bytes()).is_none());
}

/// A data commit belongs to its member's log. Among the events it is refused wherever it is:
/// before the cut, next in the order, or after a hole.
#[test]
fn recovery_refuses_a_data_commit_among_the_events() {
    let start = genesis();
    let settings = settings_after(&start, "a");
    let cut = start.follow(&settings).unwrap();
    let bulk = Found::Event(Arc::new(bulk_after(&start)));
    let mut later = cut.clone();
    later.stream_pos += 5;
    let later = Found::Event(Arc::new(bulk_after(&later)));
    let first = Found::Event(Arc::new(settings));
    for (cut, sources) in [
        (&start, vec![vec![bulk.clone()]]),
        (&cut, vec![vec![bulk]]),
        (&start, vec![vec![first.clone(), later.clone()]]),
        (&start, vec![vec![first], vec![later]]),
    ] {
        match recover(cut, &sources, 0) {
            Err(Error::Corrupt(e)) => assert!(e.contains("is not a journal event"), "{e}"),
            other => panic!("{other:?}"),
        }
    }
}

/// A term start that rolls the term back is a correctly hashed record, so only the rules of
/// a follower find it. Recovery applies the same ones.
#[test]
fn recovery_refuses_what_a_follower_refuses() {
    let start = genesis();
    let settings = settings_after(&start, "a");
    let cut = start.follow(&settings).unwrap();
    let first = term_after(&cut, 0xd2, 0xaa, 5);
    let fenced = cut.follow(&first).unwrap();
    let journal = |events: &[&EnvelopeV2]| {
        vec![
            events
                .iter()
                .map(|e| Found::Event(Arc::new((*e).clone())))
                .collect::<Vec<_>>(),
        ]
    };

    let good = term_after(&fenced, 0xd3, 0xaa, 6);
    let r = recover(&start, &journal(&[&settings, &first, &good]), 3).unwrap();
    assert_eq!((r.stream_pos, r.record_hash), (3, good.record_hash));
    for (incarnation, epoch) in [(0xaa, 4), (0xaa, 5), (0xab, 6), (0, 0)] {
        let bad = term_after(&fenced, 0xd3, incarnation, epoch);
        bad.verify().unwrap();
        assert!(fenced.follow(&bad).is_err());
        let refused = recover(&start, &journal(&[&settings, &first, &bad]), 0);
        assert!(matches!(refused, Err(Error::Corrupt(_))), "{refused:?}");
    }
    // settings that replace another version chain by hash and still do not follow
    let stale = {
        let EventV2::SettingsUpdate(mut s) = settings_after(&cut, "b").event else {
            unreachable!()
        };
        s.previous_tag = "z".into();
        EnvelopeV2::new(
            cut.next_header().unwrap(),
            EventV2::SettingsUpdate(s),
            Body::None,
        )
        .unwrap()
    };
    let refused = recover(&start, &journal(&[&settings, &stale]), 0);
    assert!(matches!(refused, Err(Error::Corrupt(_))));
}

/// Nothing reaches the file that a reader would refuse.
#[test]
fn the_journal_writes_only_what_reads_back() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(FAMILY_LOG_FILE);
    let start = genesis();
    let a = settings_after(&start, "a");
    let cut = start.follow(&a).unwrap();
    let mut log = FamilyLog::install(&path, &start, [&a]).unwrap();
    let whole = std::fs::read(&path).unwrap();

    let mut wrong_hash = settings_after(&cut, "b");
    wrong_hash.record_hash[0] ^= 1;
    let mut with_body = settings_after(&cut, "b");
    with_body.body = Body::Changes(Vec::new());
    // it follows the position and not the record there
    let mut other = cut.clone();
    other.record_hash[0] ^= 1;
    let fork = settings_after(&other, "b");
    for bad in [bulk_after(&cut), wrong_hash, with_body, fork] {
        assert!(log.append(&bad).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), whole);
        assert!(FamilyLog::install(&path, &start, [&a, &bad]).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), whole);
        assert!(!path.with_extension("tmp").exists());
    }
    // a refusal does not stop the writer
    let b = settings_after(&cut, "b");
    log.append(&b).unwrap();
    assert_eq!(read_journal(&path).unwrap().events.len(), 2);

    // the installed file keeps the limit that the reader enforces
    let len = std::fs::metadata(&path).unwrap().len();
    let both = std::fs::read(&path).unwrap();
    let refused = FamilyLog::install_within(&path, &start, [&a, &b], len - 1);
    assert!(matches!(refused.err(), Some(Error::Conflict(_))));
    assert_eq!(std::fs::read(&path).unwrap(), both);
    FamilyLog::install_within(&path, &start, [&a, &b], len).unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), both);
    let mut empty = &[][..];
    assert!(scan(&mut empty, MAX_LOG + 1, &path, &Unlimited).is_err());
}

/// The bytes that one append can leave behind are bounded by the largest event, so a longer
/// tail is damage. It is refused before any of it is read.
#[test]
fn a_tail_longer_than_one_append_is_damage() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(FAMILY_LOG_FILE);
    let len = {
        FamilyLog::install(&path, &genesis(), &[]).unwrap();
        std::fs::metadata(&path).unwrap().len()
    };
    let file = OpenOptions::new().write(true).open(&path).unwrap();
    for tail in [MAX_APPEND + 1, 40 << 20, 64 << 20] {
        file.set_len(len + tail).unwrap();
        assert!(matches!(read_journal(&path), Err(Error::Corrupt(_))));
        assert_eq!(std::fs::metadata(&path).unwrap().len(), len + tail);
    }
    file.set_len(len + MAX_APPEND).unwrap();
    let image = read_journal(&path).unwrap();
    assert_eq!((image.valid_len, image.events.len()), (len, 0));

    // The largest event takes exactly that many bytes, and it reads back.
    let sized = |n: usize| {
        let EventV2::SettingsUpdate(mut s) = settings_after(&genesis(), "a").event else {
            unreachable!()
        };
        s.files = BTreeMap::from([("queries.json".into(), Some(vec![7; n]))]);
        EnvelopeV2::new(
            genesis().next_header().unwrap(),
            EventV2::SettingsUpdate(s),
            Body::None,
        )
    };
    let fixed = sized(0).unwrap().event.payload().unwrap().len();
    let most = sized(crate::replication::v2::MAX_PAYLOAD - fixed).unwrap();
    FamilyLog::install(&path, &genesis(), [&most]).unwrap();
    assert_eq!(std::fs::metadata(&path).unwrap().len(), len + MAX_APPEND);
    assert!(*read_journal(&path).unwrap().events[0].0 == most);

    // An installation is atomic, so a damaged checkpoint is never an interrupted append.
    let whole = std::fs::read(&path).unwrap();
    let torn = parse_journal(&whole[..len as usize - 1], &path);
    assert!(matches!(torn, Err(Error::Corrupt(_))));
}

/// Recovery stops when it is cancelled, and a read admits its memory before it takes it.
#[test]
fn recovery_is_bounded_and_cancellable() {
    use crate::task::Control as Task;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(FAMILY_LOG_FILE);
    let start = genesis();
    let EventV2::SettingsUpdate(mut s) = settings_after(&start, "a").event else {
        unreachable!()
    };
    s.files = BTreeMap::from([("queries.json".into(), Some(vec![7; 4 << 20]))]);
    let big = EnvelopeV2::new(
        start.next_header().unwrap(),
        EventV2::SettingsUpdate(s),
        Body::None,
    )
    .unwrap();
    FamilyLog::install(&path, &start, [&big]).unwrap();
    let whole = std::fs::read(&path).unwrap();

    let enough = Preparation::new(Task::none(), 32 << 20).unwrap();
    let image = super::read_journal(&path, &enough).unwrap();
    let small = Preparation::new(Task::none(), 1 << 20).unwrap();
    let refused = super::read_journal(&path, &small);
    assert!(
        matches!(refused, Err(Error::BudgetExceeded(_))),
        "{refused:?}"
    );

    let task = Task::none();
    let stopped = Preparation::new(task.clone(), 32 << 20).unwrap();
    task.cancel.cancel();
    assert!(super::read_journal(&path, &stopped).is_err());
    let sources = [vec![Found::Event(image.events[0].0.clone())]];
    assert!(super::recover(&start, &sources, 0, &stopped).is_err());
    assert_eq!(
        super::recover(&start, &sources, 1, &enough)
            .unwrap()
            .stream_pos,
        1
    );
    assert_eq!(std::fs::read(&path).unwrap(), whole);
}
