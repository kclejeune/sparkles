//! Read-only streaming committed-prefix checks. These records confer no authority.
use super::*;
use crate::store::cold::ColdBudget;

fn gf2_matrix_times(mat: &[u32; 32], mut vec: u32) -> u32 {
    let mut sum = 0u32;
    let mut idx = 0usize;
    while vec != 0 {
        if vec & 1 != 0 {
            sum ^= mat[idx];
        }
        vec >>= 1;
        idx += 1;
    }
    sum
}

fn gf2_matrix_square(square: &mut [u32; 32], mat: &[u32; 32]) {
    for (n, slot) in square.iter_mut().enumerate() {
        *slot = gf2_matrix_times(mat, mat[n]);
    }
}

/// Combine `crc1 = crc32(a)` and `crc2 = crc32(b)` into `crc32(a || b)` where `len2 = b.len()`.
pub(crate) fn crc32_combine(mut crc1: u32, crc2: u32, mut len2: u64) -> u32 {
    if len2 == 0 {
        return crc1;
    }
    let mut odd = [0u32; 32];
    let mut even = [0u32; 32];
    odd[0] = 0xedb8_8320;
    let mut row = 1u32;
    for slot in odd.iter_mut().skip(1) {
        *slot = row;
        row <<= 1;
    }
    gf2_matrix_square(&mut even, &odd);
    gf2_matrix_square(&mut odd, &even);
    while len2 != 0 {
        gf2_matrix_square(&mut even, &odd);
        if len2 & 1 != 0 {
            crc1 = gf2_matrix_times(&even, crc1);
        }
        len2 >>= 1;
        if len2 == 0 {
            break;
        }
        gf2_matrix_square(&mut odd, &even);
        if len2 & 1 != 0 {
            crc1 = gf2_matrix_times(&odd, crc1);
        }
        len2 >>= 1;
    }
    crc1 ^ crc2
}

pub(crate) fn is_data_record(tag: u8) -> bool {
    matches!(
        tag,
        WAL_INSERT | WAL_DELETE | WAL_CONFIGURATION | WAL_CONTROL
    )
}

/// Whether `rec` is a version-2 `WAL_COMMIT` whose `seq - 1 - unfenced >= seq` claim could
/// prove `seq` durable once its CRC verifies over its transaction's data records.
pub(crate) fn commit_record_claims_durable(rec: &[u8], seq: u64) -> bool {
    if rec.len() < WAL_REC || rec[0] != WAL_COMMIT || rec[26] != commit::WAL_COMMIT_V2 {
        return false;
    }
    let s = u64::from_le_bytes(rec[9..17].try_into().unwrap());
    s.checked_sub(1 + commit::wal_commit_unfenced(rec))
        .is_some_and(|d| d >= seq)
}

fn record_crc32(bytes: &[u8]) -> u32 {
    let mut c = flate2::Crc::new();
    c.update(bytes);
    c.sum()
}

/// Whether `recs[at]` itself is a valid checksummed commit record over a strict suffix of the
/// contiguous data-record run immediately preceding `at`, proving `seq` durable.
///
/// This catches corruption that flips an earlier durable commit's `WAL_COMMIT` tag byte into a
/// data record tag (merging its records into the next commit's CRC window) even when that later
/// commit is the final record in the log.
pub(crate) fn commit_at_proves_durable(recs: &[[u8; WAL_REC]], at: usize, seq: u64) -> bool {
    let Some(rec) = recs.get(at) else {
        return false;
    };
    if !commit_record_claims_durable(rec, seq) {
        return false;
    }
    let expected = u32::from_le_bytes(rec[29..33].try_into().unwrap());
    let mut tail_crc = record_crc32(&rec[..29]);
    let mut tail_len = 29u64;
    let mut pending_match = tail_crc == expected;
    for prev in recs[..at].iter().rev() {
        if !is_data_record(prev[0]) {
            break;
        }
        if pending_match {
            return true;
        }
        tail_crc = crc32_combine(record_crc32(prev), tail_crc, tail_len);
        tail_len += WAL_REC as u64;
        pending_match = tail_crc == expected;
    }
    false
}

/// The same durability evidence as `wal_torn_from`, without retaining the log or
/// materializing any data transaction. The caller owns this exact file descriptor
/// and its captured extent; a path replacement cannot select another log.
pub(in crate::store) fn durable_after<R: Read + Seek>(
    reader: &mut BufReader<R>,
    extent: u64,
    at: usize,
    seq: u64,
    budget: &ColdBudget<'_>,
) -> Result<bool> {
    budget.check()?;
    let resume = reader.stream_position()?;
    let result = (|| {
        let total_recs = (extent / WAL_REC as u64) as usize;
        // First check whether record `at` itself is an intact later commit whose CRC
        // failed only because an earlier durable commit's `WAL_COMMIT` tag flipped into
        // a data record tag.
        if at < total_recs {
            let at_off = at
                .checked_mul(WAL_REC)
                .ok_or_else(|| Error::Corrupt("WAL record offset overflow".into()))?
                as u64;
            reader.seek(SeekFrom::Start(at_off))?;
            let mut rec_at = [0; WAL_REC];
            reader.read_exact(&mut rec_at)?;
            if commit_record_claims_durable(&rec_at, seq) {
                let expected = u32::from_le_bytes(rec_at[29..33].try_into().unwrap());
                let mut tail_crc = record_crc32(&rec_at[..29]);
                let mut tail_len = 29u64;
                let mut pending_match = tail_crc == expected;
                let mut prev = [0; WAL_REC];
                for index in (0..at).rev() {
                    budget.key_step("WAL durability record", index)?;
                    reader.seek(SeekFrom::Start(index as u64 * WAL_REC as u64))?;
                    reader.read_exact(&mut prev)?;
                    if !is_data_record(prev[0]) {
                        break;
                    }
                    if pending_match {
                        return Ok(true);
                    }
                    tail_crc = crc32_combine(record_crc32(&prev), tail_crc, tail_len);
                    tail_len += WAL_REC as u64;
                    pending_match = tail_crc == expected;
                }
            }
        }
        let start = at
            .checked_add(1)
            .and_then(|n| n.checked_mul(WAL_REC))
            .ok_or_else(|| Error::Corrupt("WAL record offset overflow".into()))?
            as u64;
        reader.seek(SeekFrom::Start(start))?;
        let mut record = [0; WAL_REC];
        let mut crc = flate2::Crc::new();
        for index in at.saturating_add(1)..total_recs {
            budget.key_step("WAL durability record", index)?;
            reader.read_exact(&mut record)?;
            match record[0] {
                WAL_INSERT | WAL_DELETE | WAL_CONFIGURATION | WAL_CONTROL => crc.update(&record),
                WAL_COMMIT => {
                    match commit::open_wal_commit_with_crc(&record, crc) {
                        Some(Ok((s, ..)))
                            if s.checked_sub(1 + commit::wal_commit_unfenced(&record))
                                .is_some_and(|durable| durable >= seq) =>
                        {
                            return Ok(true);
                        }
                        _ => {}
                    }
                    crc = flate2::Crc::new();
                }
                _ => crc = flate2::Crc::new(),
            }
        }
        budget.check()?;
        Ok(false)
    })();
    // Restore even after refusal or cancellation; this never writes or repairs.
    let restore = reader.seek(SeekFrom::Start(resume));
    match result {
        Err(error) => Err(error),
        Ok(value) => {
            restore?;
            Ok(value)
        }
    }
}

#[cfg(test)]
mod tests {
    #[allow(clippy::too_many_arguments)]
    fn prove_prefix(
        reader: &mut BufReader<File>,
        extent: u64,
        base: u64,
        target: u64,
        dvocab_len: u64,
        annotated: Option<&[u64]>,
        path: &Path,
        budget: &ColdBudget<'_>,
    ) -> Result<ProvenWal> {
        prove_prefix_with(
            reader,
            extent,
            base,
            target,
            dvocab_len,
            annotated,
            path,
            budget,
            &mut |_| Ok(()),
        )
    }

    use super::*;
    use crate::history::{HistoryOptions, ReadLimit};

    fn data(value: u8) -> [u8; WAL_REC] {
        let mut out = [value; WAL_REC];
        out[0] = WAL_INSERT;
        out
    }
    fn commit_record(seq: u64, data: &[u8], unfenced: u8) -> [u8; WAL_REC] {
        let mut out = [0; WAL_REC];
        out[0] = WAL_COMMIT;
        commit::seal_wal_commit_unfenced(&mut out, seq, 100, CommitKind::Update, 0, unfenced, data);
        out
    }

    #[test]
    fn normal_record_observer_excludes_actual_durability_lookahead_rereads() {
        struct Counted {
            cursor: std::io::Cursor<Vec<u8>>,
            read_bytes: usize,
        }
        impl Read for Counted {
            fn read(&mut self, output: &mut [u8]) -> std::io::Result<usize> {
                let count = self.cursor.read(output)?;
                self.read_bytes += count;
                Ok(count)
            }
        }
        impl Seek for Counted {
            fn seek(&mut self, seek: SeekFrom) -> std::io::Result<u64> {
                self.cursor.seek(seek)
            }
        }
        let mut wire = header_record().to_vec();
        for seq in [1, 2] {
            let mut data = [0; WAL_REC];
            data[0] = WAL_INSERT;
            wire.extend_from_slice(&data);
            let mut commit = [0; WAL_REC];
            commit[0] = WAL_COMMIT;
            commit::seal_wal_commit_unfenced(
                &mut commit,
                seq,
                100,
                CommitKind::Update,
                if seq == 1 {
                    commit::WAL_FLAG_ANNOTATED
                } else {
                    0
                },
                0,
                &data,
            );
            wire.extend_from_slice(&commit);
        }
        let options = HistoryOptions::default();
        let budget = ColdBudget::new(ReadLimit {
            options: &options,
            memory: Some(0),
            held: 0,
        })
        .unwrap();
        let mut reader = BufReader::with_capacity(
            WAL_REC,
            Counted {
                cursor: std::io::Cursor::new(wire.clone()),
                read_bytes: 0,
            },
        );
        let mut observed = Vec::new();
        let mut offsets = Vec::new();
        let proof = prove_prefix_recording(
            &mut reader,
            wire.len() as u64,
            0,
            2,
            u64::MAX,
            Some(&[]),
            Path::new("record-observer"),
            &budget,
            &mut |_| Ok(()),
            &mut |offset, record| {
                offsets.push(offset);
                observed.extend_from_slice(record);
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(proof.head.seq, 2);
        assert_eq!(proof.head.offset, wire.len() as u64);
        assert!(
            reader.get_ref().read_bytes > wire.len(),
            "missing middle membership must actually cause lookahead"
        );
        assert_eq!(
            observed, wire,
            "only ordinary parser records enter the digest"
        );
        assert_eq!(
            offsets,
            (0..5)
                .map(|index| index * WAL_REC as u64)
                .collect::<Vec<_>>()
        );
        let mut unchanged = BufReader::with_capacity(WAL_REC, std::io::Cursor::new(&wire));
        let old = prove_prefix_with(
            &mut unchanged,
            wire.len() as u64,
            0,
            2,
            u64::MAX,
            Some(&[]),
            Path::new("record-observer"),
            &budget,
            &mut |_| Ok(()),
        )
        .unwrap();
        assert_eq!(old.head.seq, proof.head.seq);
        assert_eq!(old.head.offset, proof.head.offset);
    }

    #[test]
    fn normal_record_observer_refusal_never_returns_a_prefix_proof() {
        let mut wire = header_record().to_vec();
        wire.extend_from_slice(&data(1));
        let options = HistoryOptions::default();
        let budget = ColdBudget::new(ReadLimit {
            options: &options,
            memory: Some(0),
            held: 0,
        })
        .unwrap();
        let mut reader = BufReader::new(std::io::Cursor::new(&wire));
        let mut observed = 0;
        let result = prove_prefix_recording(
            &mut reader,
            wire.len() as u64,
            0,
            0,
            u64::MAX,
            None,
            Path::new("record-observer"),
            &budget,
            &mut |_| Ok(()),
            &mut |offset, _| {
                if offset > 0 {
                    return Err(Error::Cancelled);
                }
                observed += 1;
                Ok(())
            },
        );
        assert!(matches!(result, Err(Error::Cancelled)));
        assert_eq!(observed, 1);
    }

    #[test]
    fn the_committed_bound_ends_at_the_last_commit_record_and_hides_no_damage() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("wal.log");
        let options = HistoryOptions::default();
        let budget = || {
            ColdBudget::new(ReadLimit {
                options: &options,
                memory: Some(4096),
                held: 0,
            })
            .unwrap()
        };
        let bound = |wire: &[u8]| {
            std::fs::write(&path, wire).unwrap();
            let mut budget = budget();
            let mut reader = budget.buffered(&path).unwrap().value;
            committed_bound(&mut reader, wire.len() as u64, &budget).unwrap()
        };
        let rec = WAL_REC as u64;
        let d = data(0);
        let zeros = [0; WAL_REC];
        // preallocated zeros and an in-flight record after the last commit are outside
        let wire: Vec<_> = [
            header_record(),
            d,
            commit_record(11, &d, 0),
            d,
            zeros,
            zeros,
        ]
        .into_iter()
        .flatten()
        .collect();
        assert_eq!(bound(&wire), 3 * rec);
        // a log with only its header, and an empty one
        assert_eq!(bound(&[header_record(), zeros].concat()), rec);
        assert_eq!(bound(&[]), 0);
        // a torn or missing header keeps the whole extent for the open's refusals
        let torn: Vec<_> = [zeros, d, commit_record(11, &d, 0), zeros].concat();
        assert_eq!(bound(&torn), torn.len() as u64);
        let headerless: Vec<_> = [d, commit_record(11, &d, 0)].concat();
        assert_eq!(bound(&headerless), headerless.len() as u64);
        // damage that a later durable commit proves is still inside the bound and refused
        let mut damaged = commit_record(11, &d, 0);
        damaged[30] ^= 0xff;
        let wire: Vec<_> = [
            header_record(),
            d,
            damaged,
            d,
            commit_record(12, &d, 0),
            zeros,
        ]
        .into_iter()
        .flatten()
        .collect();
        let end = bound(&wire);
        assert_eq!(end, 5 * rec);
        let mut budget = budget();
        let mut reader = budget.buffered(&path).unwrap().value;
        let refused = prove_prefix(
            &mut reader,
            end,
            10,
            u64::MAX,
            u64::MAX,
            None,
            &path,
            &budget,
        );
        assert!(matches!(refused, Err(Error::Corrupt(_))), "{refused:?}");
    }

    #[test]
    fn committed_prefix_refuses_durable_damage_but_keeps_exact_unsynced_boundary() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("wal.log");
        let options = HistoryOptions::default();
        for unfenced in [0, 1] {
            let d = data(0);
            let mut first = commit_record(11, &d, 0);
            first[27] = commit::WAL_FLAG_ANNOTATED;
            commit::seal_wal_commit_unfenced(
                &mut first,
                11,
                100,
                CommitKind::Update,
                commit::WAL_FLAG_ANNOTATED,
                0,
                &d,
            );
            let second = commit_record(12, &d, unfenced);
            let wire: Vec<_> = [header_record(), d, first, d, second]
                .into_iter()
                .flatten()
                .collect();
            std::fs::write(&path, &wire).unwrap();
            let mut budget = ColdBudget::new(ReadLimit {
                options: &options,
                memory: Some(4096),
                held: 0,
            })
            .unwrap();
            let loaded = budget.buffered(&path).unwrap();
            let mut reader = loaded.value;
            // The later fenced commit proves a missing annotation was external damage;
            // an unfenced suffix has no such proof and stops before the first commit.
            let proof = prove_prefix(
                &mut reader,
                wire.len() as u64,
                10,
                11,
                u64::MAX,
                Some(&[]),
                &path,
                &budget,
            )
            .unwrap();
            assert_eq!(proof.head.seq, if unfenced == 0 { 12 } else { 10 });
            assert_eq!(proof.selected.is_some(), unfenced == 0);
            assert_eq!(std::fs::read(&path).unwrap(), wire);
            let mut damaged = wire.clone();
            damaged[WAL_REC + 1] ^= 1;
            std::fs::write(&path, &damaged).unwrap();
            let mut reader = BufReader::new(File::open(&path).unwrap());
            let result = prove_prefix(
                &mut reader,
                damaged.len() as u64,
                10,
                11,
                u64::MAX,
                None,
                &path,
                &budget,
            );
            if unfenced == 0 {
                assert!(matches!(result, Err(Error::Corrupt(_))));
            } else {
                assert_eq!(result.unwrap().head.seq, 10);
            }
            assert_eq!(std::fs::read(&path).unwrap(), damaged);
        }
    }

    #[test]
    fn physical_observations_skip_the_header_and_refuse_a_headerless_log() {
        let temporary = tempfile::tempdir().unwrap();
        let path = temporary.path().join("wal.log");
        let options = HistoryOptions::default();
        let data = data(0);
        let mut wire = header_record().to_vec();
        for seq in [11, 12] {
            wire.extend_from_slice(&data);
            wire.extend_from_slice(&commit_record(seq, &data, 0));
        }
        std::fs::write(&path, &wire).unwrap();
        let mut budget = ColdBudget::new(ReadLimit {
            options: &options,
            memory: Some(4096),
            held: 0,
        })
        .unwrap();
        let mut reader = budget.buffered(&path).unwrap().value;
        let mut observed = Vec::new();
        let proof = prove_prefix_with(
            &mut reader,
            wire.len() as u64,
            10,
            u64::MAX,
            u64::MAX,
            None,
            &path,
            &budget,
            &mut |record| {
                observed.push((record.point.seq, record.start_offset, record.point.offset));
                Ok(())
            },
        )
        .unwrap();
        let start = WAL_REC as u64;
        assert_eq!(
            observed,
            [
                (11, start, start + 2 * WAL_REC as u64),
                (12, start + 2 * WAL_REC as u64, start + 4 * WAL_REC as u64),
            ]
        );
        assert_eq!(proof.head.offset, wire.len() as u64);
        assert_eq!(std::fs::read(&path).unwrap(), wire);
        // the same records without the header are the pre-release headerless log, which
        // is refused with the dump-and-reload message before any record is read
        let headerless = &wire[WAL_REC..];
        std::fs::write(&path, headerless).unwrap();
        let mut reader = budget.buffered(&path).unwrap().value;
        let Err(error) = prove_prefix(
            &mut reader,
            headerless.len() as u64,
            10,
            u64::MAX,
            u64::MAX,
            None,
            &path,
            &budget,
        ) else {
            panic!("a headerless log is refused");
        };
        assert!(matches!(error, Error::Unsupported(_)), "{error}");
        assert!(error.to_string().contains("wal version 0"), "{error}");
        assert!(error.to_string().contains("sparkles dump"), "{error}");
        assert_eq!(std::fs::read(&path).unwrap(), headerless);
    }

    #[test]
    fn scalar_commit_observations_are_controlled_and_provisional_until_final_proof() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("wal.log");
        let data = data(0);
        let wire: Vec<u8> = [
            header_record(),
            data,
            commit_record(11, &data, 0),
            data,
            commit_record(12, &data, 0),
        ]
        .into_iter()
        .flatten()
        .collect();
        std::fs::write(&path, &wire).unwrap();
        let options = HistoryOptions::default();
        let mut budget = ColdBudget::new(ReadLimit {
            options: &options,
            memory: Some(4096),
            held: 0,
        })
        .unwrap();
        let mut reader = budget.buffered(&path).unwrap().value;
        let mut observed = Vec::new();
        let proof = prove_prefix_with(
            &mut reader,
            wire.len() as u64,
            10,
            11,
            u64::MAX,
            None,
            &path,
            &budget,
            &mut |record| {
                observed.push((
                    record.point.seq,
                    record.start_offset,
                    record.point.offset,
                    record.metadata,
                ));
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(proof.head.seq, 12);
        assert_eq!(
            observed,
            [
                (11, 33, 99, Some((100, CommitKind::Update, 0))),
                (12, 99, 165, Some((100, CommitKind::Update, 0)))
            ]
        );
        // commit 11's data damaged while commit 12's record proves it durable: the
        // proof refuses the log, and no commit is observed before the refusal
        let mut damaged = wire.clone();
        damaged[WAL_REC + 1] ^= 1;
        std::fs::write(&path, &damaged).unwrap();
        let mut reader = budget.buffered(&path).unwrap().value;
        observed.clear();
        let result = prove_prefix_with(
            &mut reader,
            damaged.len() as u64,
            10,
            11,
            u64::MAX,
            None,
            &path,
            &budget,
            &mut |record| {
                observed.push((
                    record.point.seq,
                    record.start_offset,
                    record.point.offset,
                    record.metadata,
                ));
                Ok(())
            },
        );
        assert!(matches!(result, Err(Error::Corrupt(_))), "{result:?}");
        assert!(
            observed.is_empty(),
            "no observation precedes the refusal of a damaged durable prefix"
        );
        std::fs::write(&path, &wire).unwrap();
        let mut reader = budget.buffered(&path).unwrap().value;
        let mut visits = 0;
        assert!(matches!(
            prove_prefix_with(
                &mut reader,
                wire.len() as u64,
                10,
                11,
                u64::MAX,
                None,
                &path,
                &budget,
                &mut |_| {
                    visits += 1;
                    Err(Error::Cancelled)
                }
            ),
            Err(Error::Cancelled)
        ));
        assert_eq!(visits, 1);
        assert_eq!(std::fs::read(&path).unwrap(), wire);
    }

    #[test]
    fn streaming_durability_matches_existing_classifier_for_damage_and_fences() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("wal.log");
        let options = HistoryOptions::default();
        for unfenced in [0, 1, 2, 255] {
            let mut records = vec![header_record(), data(1)];
            records.push(commit_record(11, &records[1], unfenced));
            records.push(data(2));
            records.push(commit_record(12, &records[3], unfenced));
            records.push(data(3));
            records.push(commit_record(13, &records[5], unfenced));
            let original: Vec<_> = records.iter().flatten().copied().collect();
            for damage in 0..records.len() {
                for byte in [0, 9, 26, 28, 32] {
                    let mut wire = original.clone();
                    wire[damage * WAL_REC + byte] ^= 0x7f;
                    std::fs::write(&path, &wire).unwrap();
                    let mut budget = ColdBudget::new(ReadLimit {
                        options: &options,
                        memory: Some(4096),
                        held: 0,
                    })
                    .unwrap();
                    let loaded = budget.buffered(&path).unwrap();
                    let mut reader = loaded.value;
                    reader.seek(SeekFrom::Start(3)).unwrap();
                    for seq in [10, 11, 12, 13, 14] {
                        let actual =
                            durable_after(&mut reader, wire.len() as u64, damage, seq, &budget)
                                .unwrap();
                        assert_eq!(
                            actual,
                            !wal_torn_from(&wire, damage, seq),
                            "damage={damage} byte={byte} seq={seq}"
                        );
                        assert_eq!(reader.stream_position().unwrap(), 3);
                    }
                    assert_eq!(std::fs::read(&path).unwrap(), wire);
                }
            }
        }
    }
}

/// Capture only committed offsets and sequence numbers. Reconstructing a selected
/// state's counts remains the selected replay's job; this never constructs head.
#[derive(Debug)]
pub(crate) struct ProvenWal {
    pub(crate) head: WalPoint,
    pub(crate) selected: Option<WalPoint>,
}

/// The end of the last commit record among the first `extent` bytes, as a bound for a
/// later [`prove_prefix_with`] of a log that a live writer may still append to.
///
/// A reader beside a live writer calls this before it counts the vocabulary and the
/// annotations, and proves only up to the bound. A writer starts a group's records only
/// after every earlier group's terms, annotations and records are written, and a group's
/// commit records never claim its own commits durable. Every commit that a record below
/// the bound proves durable therefore had its terms written before this pass, so before
/// the count. Records beyond the bound, or zeros a buffer read before the writer reached
/// them, cannot then turn the writer's in-flight group into damage. A closed log loses
/// nothing to the bound, since only a commit record proves an earlier commit durable. A
/// log whose first record is not a header keeps its whole extent, so the refusals of a
/// headerless or torn-header log still see every byte. A log that a compaction trims
/// while this reads it ends the bound at the trimmed end.
pub(crate) fn committed_bound<R: Read + Seek>(
    reader: &mut BufReader<R>,
    extent: u64,
    budget: &ColdBudget<'_>,
) -> Result<u64> {
    let records = (extent / WAL_REC as u64) as usize;
    if records == 0 {
        budget.check()?;
        return Ok(extent);
    }
    reader.seek(SeekFrom::Start(0))?;
    let mut record = [0; WAL_REC];
    reader.read_exact(&mut record)?;
    if record[0] != WAL_HEADER {
        budget.check()?;
        return Ok(extent);
    }
    let mut end = WAL_REC as u64;
    for index in 1..records {
        budget.key_step("WAL bound record", index)?;
        match reader.read_exact(&mut record) {
            Ok(()) => {}
            // A compaction that switched away from this log trims its preallocated
            // zeros to the last commit (`trim_wal`), so a log shorter than its length
            // was taken ends after every commit record it still holds.
            Err(error) if error.kind() == std::io::ErrorKind::UnexpectedEof => break,
            Err(error) => return Err(error.into()),
        }
        if record[0] == WAL_COMMIT {
            end = (index as u64 + 1) * WAL_REC as u64;
        }
    }
    budget.check()?;
    Ok(end)
}

/// Provisional metadata of one physically decoded commit. Observations may be
/// used only after the complete probe succeeds, including its final durable bound.
/// The origin reader resolves timestamps/counts; this is not admission or identity.
#[derive(Clone, Copy, Debug)]
pub(crate) struct WalCommitObservation {
    /// Actual first byte of this transaction, after a header or the prior commit.
    /// This framing position is not itself authenticated imported authority.
    pub(crate) start_offset: u64,
    pub(crate) point: WalPoint,
    pub(crate) metadata: Option<(i64, CommitKind, u8)>,
    pub(crate) configuration: Option<crate::evidence::Sha256Digest>,
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn prove_prefix_with<R: Read + Seek>(
    reader: &mut BufReader<R>,
    extent: u64,
    base: u64,
    target: u64,
    dvocab_len: u64,
    annotated: Option<&[u64]>,
    path: &Path,
    budget: &ColdBudget<'_>,
    visit: &mut dyn FnMut(WalCommitObservation) -> Result<()>,
) -> Result<ProvenWal> {
    prove_prefix_recording(
        reader,
        extent,
        base,
        target,
        dvocab_len,
        annotated,
        path,
        budget,
        visit,
        &mut |_, _| Ok(()),
    )
}

/// Observe the fixed records used by the ordinary parser, never its durability
/// lookahead/rereads. Both record bytes and commit observations remain provisional
/// until the complete prefix proof succeeds. This grants no source identity.
#[allow(clippy::too_many_arguments)]
pub(crate) fn prove_prefix_recording<
    R: Read + Seek,
    F: FnMut(u64, &[u8; WAL_REC]) -> Result<()>,
>(
    reader: &mut BufReader<R>,
    extent: u64,
    base: u64,
    target: u64,
    dvocab_len: u64,
    annotated: Option<&[u64]>,
    path: &Path,
    budget: &ColdBudget<'_>,
    visit: &mut dyn FnMut(WalCommitObservation) -> Result<()>,
    record_used: &mut F,
) -> Result<ProvenWal> {
    prove_prefix_bounded(
        reader,
        extent,
        base,
        target,
        dvocab_len,
        annotated,
        path,
        budget,
        visit,
        record_used,
        false,
        None,
    )
}

/// Like [`prove_prefix_recording`], stopping once commit `target` (and every record
/// up through its `WAL_COMMIT` record) has been observed and recorded.
#[allow(clippy::too_many_arguments)]
pub(crate) fn prove_prefix_recording_through<
    R: Read + Seek,
    F: FnMut(u64, &[u8; WAL_REC]) -> Result<()>,
>(
    reader: &mut BufReader<R>,
    extent: u64,
    base: u64,
    target: u64,
    dvocab_len: u64,
    annotated: Option<&[u64]>,
    path: &Path,
    budget: &ColdBudget<'_>,
    visit: &mut dyn FnMut(WalCommitObservation) -> Result<()>,
    record_used: &mut F,
) -> Result<ProvenWal> {
    prove_prefix_bounded(
        reader,
        extent,
        base,
        target,
        dvocab_len,
        annotated,
        path,
        budget,
        visit,
        record_used,
        true,
        None,
    )
}

/// Prove the log only through commit `target`, as a past-state read of `target`
/// replays it. Damage to a later commit, durable or not, belongs to the reads of
/// that commit, so it cannot refuse an earlier one. Observations end at `target`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn prove_prefix_through<R: Read + Seek>(
    reader: &mut BufReader<R>,
    extent: u64,
    base: u64,
    target: u64,
    dvocab_len: u64,
    annotated: Option<&[u64]>,
    path: &Path,
    budget: &ColdBudget<'_>,
    visit: &mut dyn FnMut(WalCommitObservation) -> Result<()>,
) -> Result<ProvenWal> {
    prove_prefix_bounded(
        reader,
        extent,
        base,
        target,
        dvocab_len,
        annotated,
        path,
        budget,
        visit,
        &mut |_, _| Ok(()),
        true,
        None,
    )
}

/// Probe published transactions from an indexed boundary, streaming at most
/// `records` fixed-size records. A result is only conclusive if the reader
/// verifies the commit at `through`. The caller supplies the matching vocabulary
/// bound from the live snapshot and never uses this read to establish durability.
#[allow(clippy::too_many_arguments)]
pub(in crate::store) fn changed_through(
    mut file: File,
    path: &Path,
    from: WalPoint,
    after: u64,
    through: u64,
    dvocab_len: u64,
    records: u64,
    budget: &ColdBudget<'_>,
    matches: impl Fn([Id; 4]) -> bool,
) -> Result<Option<bool>> {
    use std::cell::Cell;

    const BUFFER_BYTES: usize = 8192;
    budget.owned_limit()?.check(BUFFER_BYTES as u64)?;
    let version = descriptor_version(&mut file, path)?;
    let extent = file.metadata()?.len().min(
        from.offset
            .saturating_add(records.saturating_mul(WAL_REC as u64)),
    );
    let mut reader = BufReader::with_capacity(BUFFER_BYTES, file);
    let previous = Cell::new(from.seq);
    let mut matched = false;
    let proof = prove_prefix_bounded(
        &mut reader,
        extent,
        from.seq,
        through,
        dvocab_len,
        None,
        path,
        budget,
        &mut |commit| {
            previous.set(commit.point.seq);
            Ok(())
        },
        &mut |_, record| {
            if previous.get() >= after && wal_is_quad(record[0]) && matches(record_quad(record)) {
                matched = true;
            }
            Ok(())
        },
        true,
        Some((from, version)),
    )?;
    Ok(proof.selected.map(|_| matched))
}

#[allow(clippy::too_many_arguments)]
fn prove_prefix_bounded<R: Read + Seek, F: FnMut(u64, &[u8; WAL_REC]) -> Result<()>>(
    reader: &mut BufReader<R>,
    extent: u64,
    base: u64,
    target: u64,
    dvocab_len: u64,
    annotated: Option<&[u64]>,
    path: &Path,
    budget: &ColdBudget<'_>,
    visit: &mut dyn FnMut(WalCommitObservation) -> Result<()>,
    record_used: &mut F,
    stop_at_target: bool,
    published_start: Option<(WalPoint, u32)>,
) -> Result<ProvenWal> {
    let (mut head, mut wal_version) = published_start.unwrap_or((
        WalPoint {
            seq: base,
            offset: 0,
        },
        0,
    ));
    let start = head.offset;
    reader.seek(SeekFrom::Start(start))?;
    let mut selected = (target == head.seq).then_some(head);
    if stop_at_target && selected.is_some() {
        budget.check()?;
        return Ok(ProvenWal { head, selected });
    }
    let mut crc = flate2::Crc::new();
    let mut needed = 0;
    let mut configuration = ConfigurationRecords::default();
    let mut record = [0; WAL_REC];
    let corrupt = || Error::Corrupt(format!("{}: invalid committed WAL prefix", path.display()));
    for index in (start / WAL_REC as u64) as usize..(extent / WAL_REC as u64) as usize {
        budget.key_step("WAL prefix record", index)?;
        reader.read_exact(&mut record)?;
        if index == 0 && record[0] != WAL_HEADER {
            // The same rule as the open's: the pre-release headerless log is refused with
            // the dump-and-reload message, a record of zeros with bytes after it is
            // corrupt, and a record of zeros alone is the header a crash tore at the
            // log's creation, so the log holds nothing.
            version_at_start(&record, extent, path)?;
            break;
        }
        match record[0] {
            WAL_HEADER if index == 0 => {
                wal_version = header_version(&record, path)?;
                head.offset = WAL_REC as u64;
            }
            WAL_INSERT | WAL_DELETE => {
                configuration.data(&record);
                crc.update(&record);
                let quad = std::array::from_fn(|j| {
                    Id(u64::from_le_bytes(
                        record[1 + j * 8..9 + j * 8].try_into().unwrap(),
                    ))
                });
                needed = needed.max(delta_ids_end(std::iter::once(&quad)));
            }
            WAL_CONFIGURATION | WAL_CONTROL => {
                configuration.data(&record);
                crc.update(&record);
            }
            WAL_COMMIT => {
                let next = head.seq.checked_add(1).ok_or_else(corrupt)?;
                // a commit record without metadata, or failing its checksum, or naming
                // terms the vocabulary lacks, is damage: a torn tail unless a later
                // record proves it durable
                let (seq, timestamp, kind, flags) =
                    match commit::open_wal_commit_with_crc(&record, crc) {
                        Some(Ok(meta)) if needed <= dvocab_len => meta,
                        _ => {
                            if published_start.is_some()
                                || durable_after(reader, extent, index, next, budget)?
                            {
                                return Err(corrupt());
                            }
                            break;
                        }
                    };
                let configuration_digest = configuration.finish(wal_version, flags)?;
                if let Some(seqs) = annotated
                    && flags & commit::WAL_FLAG_ANNOTATED != 0
                    && seqs.binary_search(&seq).is_err()
                    && !durable_after(reader, extent, index, next, budget)?
                {
                    break;
                }
                if seq != next {
                    return Err(corrupt());
                }
                head.seq = seq;
                let start_offset = head.offset;
                head.offset = (index as u64 + 1) * WAL_REC as u64;
                if head.seq == target {
                    selected = Some(head);
                }
                budget.check()?;
                visit(WalCommitObservation {
                    start_offset,
                    point: head,
                    configuration: configuration_digest,
                    metadata: Some((timestamp, kind, flags)),
                })?;
                budget.check()?;
                if stop_at_target && selected.is_some() {
                    record_used(index as u64 * WAL_REC as u64, &record)?;
                    return Ok(ProvenWal { head, selected });
                }
                crc = flate2::Crc::new();
                needed = 0;
                configuration = ConfigurationRecords::default();
            }
            _ => {
                let next = head.seq.checked_add(1).ok_or_else(corrupt)?;
                if published_start.is_some() || durable_after(reader, extent, index, next, budget)?
                {
                    return Err(corrupt());
                }
                break;
            }
        }
        record_used(index as u64 * WAL_REC as u64, &record)?;
    }
    budget.check()?;
    Ok(ProvenWal { head, selected })
}
