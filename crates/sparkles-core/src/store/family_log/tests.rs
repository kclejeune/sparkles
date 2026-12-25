use super::*;
use crate::replication::v2::{Body, EventV2, SettingsUpdate};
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

fn found(p: Prepared, stamp: RecordStamp) -> Found {
    Found {
        stamp,
        tag: p.tag,
        payload_digest: p.payload_digest,
        term: None,
    }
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

/// Every schedule of two members and one journal event, with a crash after every step and
/// every choice of the unsynchronized records that reached the disk.
///
/// The reference is a plain vector of positions. The model checks that nothing visible is
/// ever lost, that nothing is invented, and that a hole is reported as damage exactly when
/// a position after it had been visible.
#[test]
fn family_prefix_bfs() {
    #[derive(Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
    struct World {
        /// each source's step: 0 idle, 1 claimed and written, 2 synchronized, 3 published
        step: [u8; 3],
        /// the sources in the order of their claims
        claims: Vec<usize>,
    }
    const COUNT: [u64; 3] = [2, 1, 1];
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
        let order = FamilySequencer::new(&genesis()).unwrap();
        let mut logs: [Vec<Found>; 3] = Default::default();
        let mut reference = Vec::new();
        let mut fences = Vec::new();
        for &s in &w.claims {
            let batch: Vec<_> = (0..COUNT[s])
                .map(|i| prepared((s as u8 + 1) * 10 + i as u8))
                .collect();
            let fence = order.reserve(&batch).unwrap();
            for (p, stamp) in batch.iter().zip(fence.stamps()) {
                logs[s].push(found(*p, *stamp));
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
            let r = recover(&genesis(), &disk, visible).unwrap();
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
            assert_eq!(recover(&genesis(), &repaired, visible).unwrap(), r);
            // The same hole below a visible position is damage.
            if (expected as usize) < reference.len() {
                assert!(recover(&genesis(), &disk, expected + 1).is_err());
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
        .map(|(p, s)| found(*p, *s))
        .collect();
    let ok = recover(&genesis(), &[vec![all[0], all[2]], vec![all[1]]], 3).unwrap();
    assert_eq!((ok.stream_pos, ok.keep), (3, vec![2, 1]));

    let fork = recover(&genesis(), &[all.clone(), vec![all[1]]], 0);
    assert!(matches!(fork, Err(Error::Corrupt(_))));
    let backwards = recover(&genesis(), &[vec![all[1], all[0]]], 0);
    assert!(matches!(backwards, Err(Error::Corrupt(_))));
    for edit in [
        (|f: &mut Found| f.payload_digest[0] ^= 1) as fn(&mut Found),
        |f| f.tag = 2,
        |f| f.stamp.record_hash[0] ^= 1,
        |f| {
            f.stamp.fencing_epoch = 1;
            f.stamp.cluster_incarnation = Uuid::from_u128(1);
        },
    ] {
        let mut bad = all.clone();
        edit(&mut bad[1]);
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
        image.events.iter().map(|(e, _)| e).collect::<Vec<_>>(),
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

    // Recovery may keep fewer events than the file holds.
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
