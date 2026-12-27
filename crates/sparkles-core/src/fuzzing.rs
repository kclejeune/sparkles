//! The private on-disk decoders, for the fuzz targets in `fuzz/` and for
//! `tests/decoder_corpus.rs`. The module is part of the `failpoints` test hooks and is
//! absent from other builds.

use crate::history::ConfigurationBinding;
use crate::id::Id;
use crate::store::wal::{self, WalCursor, WalPoint};
use crate::{Error, Result, commit, control, index, vocab};
use std::fs::File;
use std::path::Path;

/// The rows of a segment and whether its frames are bit-packed, from the header of a
/// permutation's `.seg` file. `range` is set for a file of the `partitioned` format.
pub fn segment_header(bytes: &[u8], range: bool) -> Result<(usize, bool)> {
    index::parse_segment_header(bytes, range)
}

/// The values of one column frame.
pub fn column(bytes: &[u8], rows: usize) -> Result<Vec<u64>> {
    index::decode_column(bytes, rows).map(|col| col.to_vec())
}

/// `values` as an LZ4 column frame.
pub fn encode_column(values: &[u64]) -> Vec<u8> {
    index::encode_column(values, &mut Vec::new())
}

/// How many groups a sparse vocabulary index holds. `None` refuses it.
pub fn sparse_index(bytes: &[u8], blocks: usize, data_len: u64) -> Option<usize> {
    vocab::sparse_index_groups(bytes, blocks, data_len)
}

/// What a read of a whole log returned.
#[derive(Debug, Default)]
pub struct WalRead {
    /// each commit's number and its data records
    pub commits: Vec<(u64, Vec<u8>)>,
    /// the control frame of each commit that has one
    pub frames: Vec<control::Frame>,
    /// the byte after the last commit
    pub end: u64,
}

/// The version of the log `bytes`, as a replay reads it.
pub fn wal_version(bytes: &[u8]) -> Result<u32> {
    wal::committed_version_of(bytes, Path::new("wal.log"))
}

/// Read every commit of a log whose generation starts at commit `base`.
pub fn read_wal(file: File, base: u64) -> Result<WalRead> {
    let start = WalPoint {
        seq: base,
        offset: 0,
    };
    let mut cursor = WalCursor::new(file, Path::new("wal.log"), start)?;
    cursor.capture_control(true);
    let mut out = WalRead::default();
    while let Some((seq, records)) = cursor.next()? {
        let records = records.to_vec();
        out.commits.push((seq, records));
        if !cursor.control_payload().is_empty() {
            out.frames
                .push(control::Frame::from_chunks(cursor.control_payload())?);
        }
    }
    out.end = cursor.position().offset;
    Ok(out)
}

/// Whether damage at record `at` of a log, in commit `seq`, can be a torn tail.
pub fn wal_torn_from(bytes: &[u8], at: usize, seq: u64) -> bool {
    crate::store::wal_torn_from(bytes, at, seq)
}

/// One transaction of a log to encode.
pub struct WalTxn<'a> {
    /// inserted or deleted (`false`) quads
    pub quads: &'a [(bool, [Id; 4])],
    /// an encoded control frame, or nothing
    pub frame: &'a [u8],
}

/// A log of `version` with the transactions `txns`, numbered from 1.
pub fn encode_wal(version: u32, txns: &[WalTxn<'_>]) -> Result<Vec<u8>> {
    let mut out = wal::header_record_of(version).to_vec();
    for (seq, txn) in (1..).zip(txns) {
        let ops: Vec<(u8, [Id; 4])> = txn
            .quads
            .iter()
            .map(|(insert, q)| {
                let op = if *insert {
                    crate::store::WAL_INSERT
                } else {
                    crate::store::WAL_DELETE
                };
                (op, *q)
            })
            .collect();
        let seal = wal::Seal {
            seq,
            timestamp_ms: 1_700_000_000_000 + seq as i64,
            kind: commit::CommitKind::Update,
            flags: 0,
            unfenced: 0,
        };
        out.extend(wal::encode_txn_with_control(
            &ops,
            txn.frame,
            ConfigurationBinding::LegacyUnbound,
            1,
            seal,
            || Ok(()),
        )?);
    }
    Ok(out)
}

/// Whether `error` refuses a version that this build does not read.
pub fn is_unsupported(error: &Error) -> bool {
    matches!(error, Error::Unsupported(_))
}
