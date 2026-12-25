//! The records that stamp a member's transaction with its family position (WAL version 4,
//! spec F10 §13.3).
//!
//! A version 4 transaction is a version 3 transaction with two more records before its
//! commit record: the position and term ([`POSITION`]), then the record hash ([`HASH`]).
//! Every transaction of the version has both, so no commit is durable without its place in
//! the family's order. The commit's checksum covers them like any other record.
//!
//! The position is known only when a sealed batch is about to be written, long after its
//! quads were encoded. [`PreparedTransaction`] therefore reserves the two records, keeps
//! the checksum of the bytes before them, and fills both and the commit's checksum without
//! reading the quads again.
//!
//! No writer selects version 4, and [`crate::formats::WAL`] refuses a log of it, until
//! recovery of a whole family replaces the recovery of each member alone.

use crate::commit;
use crate::error::{Error, Result};
use crate::replication::v2::{ConfigurationKind, RecordStamp};
use crate::store::{WAL_COMMIT, WAL_REC};
use uuid::Uuid;

/// The record with a transaction's position, epoch and incarnation.
pub const POSITION: u8 = 6;
/// The record with a transaction's record hash.
pub const HASH: u8 = 7;
/// Reserved for a signature over the transaction's record hash. Version 4 refuses it, so a
/// release that writes one raises the version and no reader can overlook it.
pub const RESERVED_SIGNATURE: u8 = 8;
/// Reserved for a reference to derived facts that the commit binds and that are stored
/// outside its quads. Version 4 refuses it, as it does [`RESERVED_SIGNATURE`].
pub const RESERVED_DERIVED_TIER: u8 = 9;
/// The bytes that a stamp adds to a transaction.
pub const STAMP_BYTES: usize = 2 * WAL_REC;
/// The commit flag, in version 4 only, for a commit that may have changed the default
/// graph. The quads of a replicated commit are its net changes, which cannot always
/// reproduce what the original writer recorded.
pub const FLAG_DEFAULT_GRAPH: u8 = 0x10;
/// The commit flags, in version 4 only, with the kind of the configuration reference (see
/// [`ConfigurationKind`]). The reference's own record holds nothing but the digest.
pub const CONFIGURATION_KIND: u8 = 0x60;

fn damaged(what: &str) -> Error {
    Error::Corrupt(format!("invalid sealed WAL family stamp: {what}"))
}

/// The two records of `stamp`.
pub fn encode(stamp: &RecordStamp) -> Result<[u8; STAMP_BYTES]> {
    stamp.check()?;
    let mut out = [0; STAMP_BYTES];
    let (position, hash) = out.split_at_mut(WAL_REC);
    position[0] = POSITION;
    position[1..9].copy_from_slice(&stamp.stream_pos.to_le_bytes());
    position[9..17].copy_from_slice(&stamp.fencing_epoch.to_le_bytes());
    position[17..].copy_from_slice(stamp.cluster_incarnation.as_bytes());
    hash[0] = HASH;
    hash[1..].copy_from_slice(&stamp.record_hash);
    Ok(out)
}

/// Split the records of a sealed version 4 transaction, without its commit record, into
/// the records that version 3 knows and the stamp. `flags` are the commit's.
///
/// The caller has already matched the commit's checksum, so every irregularity is damage
/// or a bug of the writer, and never an interrupted append.
pub fn split(data: &[u8], flags: u8) -> Result<(&[u8], RecordStamp)> {
    if !data.len().is_multiple_of(WAL_REC) {
        return Err(damaged("a partial record"));
    }
    let (rest, tail) = data
        .len()
        .checked_sub(STAMP_BYTES)
        .map(|at| data.split_at(at))
        .ok_or_else(|| damaged("a transaction without one"))?;
    let (position, hash) = tail.split_at(WAL_REC);
    if position[0] != POSITION || hash[0] != HASH {
        return Err(damaged("a transaction without one"));
    }
    if rest
        .as_chunks::<WAL_REC>()
        .0
        .iter()
        .any(|r| matches!(r[0], POSITION | HASH))
    {
        return Err(damaged("a transaction with two"));
    }
    let stamp = RecordStamp {
        stream_pos: u64::from_le_bytes(position[1..9].try_into().expect("eight bytes")),
        fencing_epoch: u64::from_le_bytes(position[9..17].try_into().expect("eight bytes")),
        cluster_incarnation: Uuid::from_slice(&position[17..]).expect("sixteen bytes"),
        record_hash: hash[1..].try_into().expect("a digest"),
    };
    stamp.check()?;
    if let Some(r) = rest
        .as_chunks::<WAL_REC>()
        .0
        .iter()
        .find(|r| matches!(r[0], RESERVED_SIGNATURE | RESERVED_DERIVED_TIER))
    {
        return Err(damaged(&format!("the reserved record tag {}", r[0])));
    }
    let kind = (flags & CONFIGURATION_KIND) >> CONFIGURATION_KIND.trailing_zeros();
    if flags & commit::WAL_FLAG_CONFIGURATION == 0 && kind != 0 {
        return Err(damaged("a configuration kind without its reference"));
    }
    ConfigurationKind::from_code(kind)?;
    // Quads, control chunks and the configuration reference keep the version 3 rules, and
    // so do the flags that describe them.
    crate::store::wal::configuration_records(
        rest,
        crate::formats::WAL_CONTROL_VERSION,
        flags & !FLAG_DEFAULT_GRAPH,
    )?;
    Ok((rest, stamp))
}

/// A transaction encoded with room for its stamp.
pub struct PreparedTransaction {
    bytes: Vec<u8>,
    /// the checksum of the bytes before the stamp
    prefix: flate2::Crc,
    default_graph: bool,
}

impl PreparedTransaction {
    /// Reserve the stamp in `sealed`, a complete transaction of an earlier version whose
    /// last record is its commit record.
    pub fn new(mut sealed: Vec<u8>, default_graph: bool) -> Result<PreparedTransaction> {
        let commit_at = sealed
            .len()
            .checked_sub(WAL_REC)
            .filter(|at| at.is_multiple_of(WAL_REC) && sealed[*at] == WAL_COMMIT)
            .ok_or_else(|| Error::Invalid("a WAL transaction ends with its commit".into()))?;
        let mut prefix = flate2::Crc::new();
        prefix.update(&sealed[..commit_at]);
        sealed
            .try_reserve_exact(STAMP_BYTES)
            .map_err(|_| Error::Invalid("cannot allocate a WAL transaction".into()))?;
        sealed.extend_from_slice(&[0; STAMP_BYTES]);
        sealed.copy_within(commit_at..commit_at + WAL_REC, commit_at + STAMP_BYTES);
        sealed[commit_at..commit_at + STAMP_BYTES].fill(0);
        Ok(PreparedTransaction {
            bytes: sealed,
            prefix,
            default_graph,
        })
    }

    /// The transaction's size in the log, which filling the stamp does not change.
    #[allow(clippy::len_without_is_empty)]
    pub fn len(&self) -> usize {
        self.bytes.len()
    }

    /// Fill the stamp and seal the commit record over it.
    pub fn seal(mut self, stamp: &RecordStamp) -> Result<Vec<u8>> {
        let at = self.bytes.len() - WAL_REC - STAMP_BYTES;
        self.bytes[at..at + STAMP_BYTES].copy_from_slice(&encode(stamp)?);
        let commit = at + STAMP_BYTES;
        if self.default_graph {
            self.bytes[commit + 27] |= FLAG_DEFAULT_GRAPH;
        }
        let mut tail = flate2::Crc::new();
        tail.update(&self.bytes[at..commit + 29]);
        self.prefix.combine(&tail);
        let crc = self.prefix.sum();
        self.bytes[commit + 29..].copy_from_slice(&crc.to_le_bytes());
        Ok(self.bytes)
    }
}

/// The stamp and the commit flags of one whole sealed transaction, or `None` when its
/// commit record does not match its checksum.
pub fn open(txn: &[u8]) -> Result<Option<(RecordStamp, u8)>> {
    let Some((data, commit)) = txn.split_last_chunk::<WAL_REC>() else {
        return Ok(None);
    };
    if commit[0] != WAL_COMMIT {
        return Ok(None);
    }
    match commit::open_wal_commit(commit, data) {
        Some(Ok((_, _, _, flags))) => Ok(Some((split(data, flags)?.1, flags))),
        _ => Ok(None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commit::{CommitKind, WAL_FLAG_CONTROL, crc32_of};
    use crate::history::ConfigurationBinding;
    use crate::id::Id;
    use crate::store::wal::{Seal, encode_txn_with_control};
    use crate::store::{WAL_CONTROL, WAL_DELETE, WAL_INSERT};

    fn stamp() -> RecordStamp {
        RecordStamp {
            stream_pos: 0x0102_0304_0506_0708,
            fencing_epoch: 9,
            cluster_incarnation: Uuid::from_u128(0xa1),
            record_hash: [0x5a; 32],
        }
    }

    /// A version 3 transaction with `ops` quads and, when `control` is set, a frame.
    fn plain(ops: usize, control: bool) -> Vec<u8> {
        let ops: Vec<_> = (0..ops)
            .map(|i| {
                let op = if i % 2 == 0 { WAL_INSERT } else { WAL_DELETE };
                (op, [Id(i as u64 + 1); 4])
            })
            .collect();
        let mut frame = Vec::new();
        if control {
            frame = vec![0; crate::control::FRAME_HEADER + 40];
            frame[0] = crate::control::FRAME_VERSION;
            let len = frame.len() as u32;
            frame[1..5].copy_from_slice(&len.to_le_bytes());
        }
        encode_txn_with_control(
            &ops,
            &frame,
            ConfigurationBinding::LegacyUnbound,
            77,
            Seal {
                seq: 3,
                timestamp_ms: 1_700_000_000_000,
                kind: CommitKind::Update,
                flags: 0,
                unfenced: 2,
            },
            || Ok(()),
        )
        .unwrap()
    }

    /// Seal `txn` again after an edit, so that only the grammar can refuse it.
    fn reseal(txn: &mut [u8]) {
        let end = txn.len() - 4;
        let crc = crc32_of(&[&txn[..end]]);
        txn[end..].copy_from_slice(&crc.to_le_bytes());
    }

    #[test]
    fn v4_stamp_grammar() {
        for (ops, control) in [(0, false), (1, false), (5, false), (0, true), (3, true)] {
            let v3 = plain(ops, control);
            let prepared = PreparedTransaction::new(v3.clone(), true).unwrap();
            assert_eq!(prepared.len(), v3.len() + 66);
            let v4 = prepared.seal(&stamp()).unwrap();
            // the saved checksum equals one over the whole transaction
            let mut again = v4.clone();
            reseal(&mut again);
            assert_eq!(again, v4);

            let (found, flags) = open(&v4).unwrap().unwrap();
            assert_eq!(found, stamp());
            assert_ne!(flags & FLAG_DEFAULT_GRAPH, 0);
            assert_eq!(flags & WAL_FLAG_CONTROL != 0, control);
            let data = &v4[..v4.len() - WAL_REC];
            assert_eq!(split(data, flags).unwrap().0, &v3[..v3.len() - WAL_REC]);

            // the byte layout
            let at = v4.len() - 99;
            assert_eq!(v4[at], 6);
            assert_eq!(v4[at + 1..at + 9], [8, 7, 6, 5, 4, 3, 2, 1]);
            assert_eq!(v4[at + 9..at + 17], [9, 0, 0, 0, 0, 0, 0, 0]);
            assert_eq!(&v4[at + 17..at + 33], Uuid::from_u128(0xa1).as_bytes());
            assert_eq!(v4[at + 33], 7);
            assert_eq!(v4[at + 34..at + 66], [0x5a; 32]);
            // the commit record keeps its other fields
            assert_eq!(
                v4[v4.len() - 33..v4.len() - 6],
                v3[v3.len() - 33..v3.len() - 6]
            );

            // every byte is under the checksum, the tags included
            for i in 0..v4.len() {
                let mut bad = v4.clone();
                bad[i] ^= 1;
                assert!(!matches!(open(&bad), Ok(Some(_))), "byte {i}");
            }
            // earlier versions refuse a sealed stamp
            for version in [1, 2, 3] {
                assert!(
                    crate::store::wal::configuration_records(
                        data,
                        version,
                        flags & !FLAG_DEFAULT_GRAPH
                    )
                    .is_err()
                );
            }
        }
    }

    /// The reference's record keeps its digest, and the flags name how to resolve it.
    #[test]
    fn an_unknown_configuration_kind_is_refused() {
        let v3 = plain(1, false);
        let mut records = v3.as_chunks::<WAL_REC>().0.to_vec();
        let at = records.len() - 1;
        let mut reference = [0xcc; WAL_REC];
        reference[0] = crate::store::WAL_CONFIGURATION;
        records[at][27] |= commit::WAL_FLAG_CONFIGURATION;
        records.insert(at, reference);
        let mut v4 = PreparedTransaction::new(records.concat(), false)
            .unwrap()
            .seal(&stamp())
            .unwrap();
        assert!(open(&v4).unwrap().is_some());
        let flags = v4.len() - WAL_REC + 27;
        v4[flags] |= 0x20;
        reseal(&mut v4);
        assert!(matches!(open(&v4), Err(Error::Unsupported(_))));
    }

    #[test]
    fn sealed_transactions_with_a_bad_stamp_are_corrupt() {
        let v3 = plain(2, true);
        let v4 = PreparedTransaction::new(v3.clone(), false)
            .unwrap()
            .seal(&stamp())
            .unwrap();
        let records: Vec<[u8; WAL_REC]> = v4.as_chunks::<WAL_REC>().0.to_vec();
        let n = records.len();
        let refused = |records: Vec<[u8; WAL_REC]>| {
            let mut txn = records.concat();
            reseal(&mut txn);
            assert!(matches!(open(&txn), Err(Error::Corrupt(_))));
        };
        let edit = |f: &dyn Fn(&mut Vec<[u8; WAL_REC]>)| {
            let mut r = records.clone();
            f(&mut r);
            refused(r);
        };
        edit(&|r| r.swap(n - 3, n - 2));
        edit(&|r| {
            r.remove(n - 2);
        });
        edit(&|r| {
            r.remove(n - 3);
        });
        edit(&|r| r.insert(n - 3, records[n - 3]));
        edit(&|r| r.insert(n - 2, records[n - 2]));
        edit(&|r| r.insert(0, records[n - 3]));
        // a quad or a control chunk after the stamp
        edit(&|r| r.insert(n - 1, records[0]));
        edit(&|r| r.swap(n - 4, n - 2));
        assert_eq!(records[n - 4][0], WAL_CONTROL);
        // position zero, and a term with one half missing
        edit(&|r| r[n - 3][1..9].fill(0));
        edit(&|r| r[n - 3][9..17].fill(0));
        edit(&|r| r[n - 3][17..].fill(0));
        // unknown and contradictory flags
        for flag in [
            0x20,
            0x40,
            0x80,
            WAL_FLAG_CONTROL,
            commit::WAL_FLAG_CONFIGURATION,
        ] {
            edit(&|r| r[n - 1][27] ^= flag);
        }
        // the tags reserved for a signature and a derived-tier reference
        for tag in [RESERVED_SIGNATURE, RESERVED_DERIVED_TIER] {
            for at in [0, n - 3, n - 1] {
                edit(&|r| r.insert(at, [tag; WAL_REC]));
            }
        }
        // a transaction of an earlier version
        let mut txn = v3;
        reseal(&mut txn);
        assert!(matches!(open(&txn), Err(Error::Corrupt(_))));
        assert!(PreparedTransaction::new(vec![0; 10], false).is_err());
        assert!(PreparedTransaction::new(Vec::new(), false).is_err());
    }
}
