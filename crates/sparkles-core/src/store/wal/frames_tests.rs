//! Exercise the actual frame retry loop at offsets inside and between commits.
use super::*;

fn frame(seq: u64, ops: usize) -> Vec<u8> {
    encode_txn(
        &vec![(WAL_INSERT, [Id(seq); 4]); ops],
        crate::history::ConfigurationBinding::LegacyUnbound,
        0,
        Seal {
            seq,
            timestamp_ms: 100,
            kind: CommitKind::Update,
            flags: 0,
            unfenced: 0,
        },
    )
    .unwrap()
}

#[test]
fn cancelled_encoding_stops_inside_a_large_transaction() {
    let mut polls = 0;
    let result = encode_txn_with_control(
        &vec![(WAL_INSERT, [Id(1); 4]); 16_384],
        &[],
        crate::history::ConfigurationBinding::LegacyUnbound,
        0,
        Seal {
            seq: 1,
            timestamp_ms: 1,
            kind: CommitKind::Update,
            flags: 0,
            unfenced: 0,
        },
        || {
            polls += 1;
            if polls == 3 {
                Err(Error::Cancelled)
            } else {
                Ok(())
            }
        },
    );
    assert!(matches!(result, Err(Error::Cancelled)));
    assert_eq!(polls, 3);
}

#[test]
fn short_writes_resume_inside_frames_and_recover_only_complete_records() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("wal.log");
    let frames = [frame(1, 1), frame(2, 3), frame(3, 2)];
    let all = frames.concat();
    for cut in 0..=all.len() {
        let file = File::create(&path).unwrap();
        write_all_at(&file, &header_record(), 0).unwrap();
        let mut bufs = frames.each_ref().map(|f| IoSlice::new(f));
        let mut sent = 0;
        let mut interrupt = true;
        let result = write_all_frames(&mut bufs, WAL_REC as u64, |parts, at| {
            if std::mem::take(&mut interrupt) {
                return Err(std::io::ErrorKind::Interrupted.into());
            }
            assert_eq!(at, (WAL_REC + sent) as u64);
            let n = (cut - sent).min(71).min(all.len() - sent);
            let bytes: Vec<_> = parts
                .iter()
                .flat_map(|p| p.iter().copied())
                .take(n)
                .collect();
            assert_eq!(bytes, all[sent..sent + n]);
            write_all_at(&file, &bytes, at)?;
            sent += n;
            Ok(n)
        });
        if cut < all.len() {
            assert_eq!(result.unwrap_err().kind(), std::io::ErrorKind::WriteZero);
        } else {
            result.unwrap();
        }
        drop(file);
        let mut cursor = WalCursor::open(&path, WalPoint { seq: 0, offset: 0 }).unwrap();
        let mut end = 0;
        for (i, frame) in frames.iter().enumerate() {
            end += frame.len();
            if end > cut {
                break;
            }
            let (seq, data) = cursor.next().unwrap().unwrap();
            assert_eq!(seq, i as u64 + 1);
            assert_eq!(data, &frame[..frame.len() - WAL_REC]);
        }
        assert!(cursor.next().unwrap().is_none(), "cut at {cut}");
    }
}

#[test]
fn prefix_padding_and_offsets_are_checked_before_writing() {
    let mut alloc = 0;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("wal.log");
    let file = open_for_append(&path, PLAIN_VERSION).unwrap();
    let data = [frame(1, 1), frame(2, 30), frame(3, 9)];
    let mut frames = data.each_ref().map(|f| IoSlice::new(f));
    assert!(!DirectLog::fits(u64::MAX - 1, 33, u64::MAX));
    assert!(write_prefix(&file, u64::MAX - 1, &mut alloc, &mut frames, 0).is_err());
    assert_eq!(file.metadata().unwrap().len(), WAL_REC as u64);
    write_prefix(&file, WAL_REC as u64, &mut alloc, &mut frames, 128 << 10).unwrap();
    file.sync_data().unwrap();
    let bytes = std::fs::read(path).unwrap();
    assert_eq!(bytes.len() as u64, alloc);
    let end = WAL_REC + data.iter().map(Vec::len).sum::<usize>();
    assert_eq!(&bytes[WAL_REC..end], data.concat());
    assert!(bytes[end..].iter().all(|&b| b == 0));
}

/// Time equal synced writes and sequential scans independently. Only evict
/// pages of this private fixture. Each reader checks the complete sequence.
#[cfg(target_os = "linux")]
#[test]
#[ignore]
fn measure_wal_frames_and_sequential_reads() {
    use rustix::fs::{Advice, fadvise};
    use std::time::Instant;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("wal.log");
    let file = open_for_append(&path, PLAIN_VERSION).unwrap();
    let chunks: Vec<_> = (1..=512).map(|i| frame(i, 1984)).collect();
    let bytes = chunks.iter().map(Vec::len).sum::<usize>();
    let expected = bytes as u64 + WAL_REC as u64;
    // Give both arms allocated, written extents from the first round.
    let mut offset = WAL_REC as u64;
    for chunk in &chunks {
        write_all_at(&file, chunk, offset).unwrap();
        offset += chunk.len() as u64;
    }
    file.sync_data().unwrap();
    for round in 0..6 {
        for vectored in [round % 2 == 0, round % 2 != 0] {
            let mut at = WAL_REC as u64;
            let mut alloc = file.metadata().unwrap().len();
            let start = Instant::now();
            for batch in chunks.as_chunks::<32>().0 {
                if vectored {
                    let mut parts: [_; 32] = std::array::from_fn(|i| IoSlice::new(&batch[i]));
                    write_prefix(&file, at, &mut alloc, &mut parts, 0).unwrap();
                } else {
                    let joined: Vec<_> = batch.iter().flat_map(|p| p.iter().copied()).collect();
                    write_commit(&file, at, &mut alloc, &joined, 0).unwrap();
                }
                file.sync_data().unwrap();
                at += batch.iter().map(|v| v.len() as u64).sum::<u64>();
            }
            assert_eq!(at, expected);
            eprintln!(
                "round={round} vectored={vectored} write_us={} bytes={bytes}",
                start.elapsed().as_micros()
            );
            let mut cursor = WalCursor::open(&path, WalPoint { seq: 0, offset: 0 }).unwrap();
            for (i, frame) in chunks.iter().enumerate() {
                let (seq, ops) = cursor.next().unwrap().unwrap();
                assert_eq!(seq, i as u64 + 1);
                assert_eq!(ops, &frame[..frame.len() - WAL_REC]);
            }
            assert!(cursor.next().unwrap().is_none());
        }
        for sequential in [round % 2 != 0, round % 2 == 0] {
            fadvise(&file, 0, None, Advice::DontNeed).unwrap();
            let reader = File::open(&path).unwrap();
            let start = Instant::now();
            if sequential {
                fadvise(&reader, 0, None, Advice::Sequential).unwrap();
            }
            let mut cursor = WalCursor::new(reader, &path, WalPoint { seq: 0, offset: 0 }).unwrap();
            for (i, frame) in chunks.iter().enumerate() {
                let (seq, ops) = cursor.next().unwrap().unwrap();
                assert_eq!(seq, i as u64 + 1);
                assert_eq!(ops, &frame[..frame.len() - WAL_REC]);
            }
            assert_eq!(cursor.position().offset, expected);
            assert!(cursor.next().unwrap().is_none());
            eprintln!(
                "round={round} sequential={sequential} read_us={}",
                start.elapsed().as_micros()
            );
        }
    }
}

#[test]
fn zero_header_replay_checks_only_the_captured_extent_and_polls() {
    let store = Store::in_memory(StoreOptions::default());
    let snap = store.snapshot();
    let progress = ReplayProgress::default();
    assert_eq!(progress.bytes(), None);
    let from = ReplayFrom {
        progress: Some(&progress),
        generation: &snap.generation,
        cache: &snap.cache,
        results: &snap.results,
        base: store.head_commit(),
        gen_no: 0,
        next_bnode: 0,
        keep_touched: false,
        path: Path::new("wal.log"),
        start: snap.generation.base_delta(),
        annotated: None,
    };
    let mut bytes = vec![0; WAL_REC * 65_537];
    let extent = bytes.len() as u64;
    bytes.push(WAL_INSERT);
    let run = |size, cancel| {
        replay_wal(
            &from,
            std::io::Cursor::new(&bytes),
            size,
            &mut |records, _| {
                assert_eq!(progress.bytes(), Some((records * WAL_REC as u64, extent)));
                if cancel {
                    Err(Error::Cancelled)
                } else {
                    Ok(())
                }
            },
            &mut |_| Ok(()),
        )
    };
    assert_eq!(run(extent, false).unwrap().good, 0);
    // The first record precedes the zero-filled blocks. The block that
    // crosses the poll boundary also covers the last record in this file.
    assert_eq!(progress.bytes(), Some((extent, extent)));
    assert!(matches!(run(extent, true), Err(Error::Cancelled)));
    assert!(matches!(run(extent + 1, false), Err(Error::Corrupt(_))));
}
