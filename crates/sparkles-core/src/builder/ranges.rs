//! Bounded parallel merge of the final runs of one primary order.
//! Only the current block of each run participates. The smallest block
//! maximum is a fence through which every run has supplied all its rows.
//! Split that prefix by full keys, merge the disjoint slices in parallel,
//! then feed them in order to the existing deduplicator and writers.

use super::{
    Key, Perm, Result, codec,
    runs::{RUN_BLOCK, RunReader},
    sort::Row,
};
use std::sync::mpsc::{Receiver, sync_channel};
use tempfile::TempPath;

pub(super) const MAX_RUNS: usize = 16;

struct Input<R> {
    rx: Receiver<Result<Vec<R>>>,
    block: Vec<R>,
    pos: usize,
}

pub(super) fn merge<R: Row>(
    pool: &rayon::ThreadPool,
    files: &[TempPath],
    order: Perm,
    shift: Option<u8>,
    emit: &mut dyn FnMut(Key) -> Result<()>,
) -> Result<()> {
    debug_assert!((2..=MAX_RUNS).contains(&files.len()));
    std::thread::scope(|scope| {
        let mut inputs = Vec::with_capacity(files.len());
        for path in files {
            // One queued block, one being decoded and one in the merger.
            let (tx, rx) = sync_channel(1);
            scope.spawn(move || {
                let read = || -> Result<()> {
                    let mut reader = RunReader::open_with_bounds(path, 64 << 10, RUN_BLOCK, None)?;
                    let mut decoder = codec::BlockDecoder::new()?;
                    let mut keys = Vec::new();
                    while reader.next_block_into_with_decoder(&mut keys, &mut decoder)? {
                        let mut block = Vec::with_capacity(keys.len());
                        for &key in &keys {
                            block.push(R::from_run(key, shift, order)?);
                        }
                        if tx.send(Ok(block)).is_err() {
                            return Ok(());
                        }
                    }
                    Ok(())
                };
                if let Err(error) = read() {
                    let _ = tx.send(Err(error));
                }
            });
            inputs.push(Input {
                rx,
                block: Vec::new(),
                pos: 0,
            });
        }
        let mut merged = Vec::with_capacity(files.len() * RUN_BLOCK);
        loop {
            for input in &mut inputs {
                if input.pos == input.block.len() {
                    input.pos = 0;
                    input.block = Vec::new();
                    input.block = input.rx.recv().ok().transpose()?.unwrap_or_default();
                }
            }
            inputs.retain(|input| !input.block.is_empty());
            let Some(&upper) = inputs.iter().filter_map(|i| i.block.last()).min() else {
                return Ok(());
            };
            let count = inputs.len();
            let mut parts = [&[][..]; MAX_RUNS];
            let mut size = 0;
            for (input, part) in inputs.iter_mut().zip(&mut parts) {
                let rows = &input.block[input.pos..];
                let n = rows.partition_point(|&row| row <= upper);
                *part = &rows[..n];
                input.pos += n;
                size += n;
            }
            let parts = &parts[..count];
            if merged.len() < size {
                merged.resize(size, R::default());
            }
            let dst = &mut merged[..size];
            if size >= 8192 && count > 1 {
                pool.install(|| split(parts, dst));
            } else {
                merge_slices(parts, dst);
            }
            // Blocking on writer queues must never occupy the compute pool.
            for row in dst {
                emit(row.expand(shift, order))?;
            }
        }
    })
}

fn split<R: Row>(parts: &[&[R]], dst: &mut [R]) {
    let largest = parts.iter().max_by_key(|p| p.len()).unwrap();
    let pivot = largest[largest.len() / 2];
    let mut left = [&[][..]; MAX_RUNS];
    let mut right = [&[][..]; MAX_RUNS];
    let mut offset = 0;
    for (i, part) in parts.iter().enumerate() {
        let n = part.partition_point(|&row| row < pivot);
        (left[i], right[i]) = part.split_at(n);
        offset += n;
    }
    let (a, b) = dst.split_at_mut(offset);
    rayon::join(
        || merge_slices(&left[..parts.len()], a),
        || merge_slices(&right[..parts.len()], b),
    );
}

// A fixed tournament over borrowed slices. Only the winning leaf and
// its ancestors change when a row is consumed.
fn merge_slices<R: Row>(parts: &[&[R]], dst: &mut [R]) {
    let mut rows = [&[][..]; MAX_RUNS];
    rows[..parts.len()].copy_from_slice(parts);
    let leaves = parts.len().next_power_of_two();
    let mut tree = [0usize; MAX_RUNS * 2];
    for i in 0..leaves {
        tree[leaves + i] = i;
    }
    let winner =
        |rows: &[&[R]; MAX_RUNS], a: usize, b: usize| match (rows[a].first(), rows[b].first()) {
            (None, _) => b,
            (Some(x), Some(y)) if y < x => b,
            _ => a,
        };
    for i in (1..leaves).rev() {
        tree[i] = winner(&rows, tree[i * 2], tree[i * 2 + 1]);
    }
    for row in dst {
        let i = tree[1];
        *row = rows[i][0];
        rows[i] = &rows[i][1..];
        let mut node = (leaves + i) / 2;
        while node != 0 {
            tree[node] = winner(&rows, tree[node * 2], tree[node * 2 + 1]);
            node /= 2;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Error;
    use crate::{
        builder::{
            runs,
            sort::{Compact, Triple},
        },
        id::{Id, Tag},
    };

    #[test]
    fn ranges_preserve_skew_ties_and_short_runs() {
        let mut all = Vec::new();
        let mut files = Vec::new();
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(4)
            .build()
            .unwrap();
        let vocab = |rank| Id::new(Tag::Vocab, (rank + 1) << 24).0;
        pool.install(|| {
            let sizes = [
                0,
                1,
                17,
                RUN_BLOCK,
                RUN_BLOCK + 1,
                2 * RUN_BLOCK,
                3 * RUN_BLOCK,
            ];
            for (i, len) in sizes.into_iter().enumerate() {
                let file = tempfile::NamedTempFile::new().unwrap().into_temp_path();
                let mut rows: Vec<Key> = (0..len)
                    .map(|j| {
                        [
                            vocab(if i == 5 { 0 } else { j as u64 % 5 }),
                            Id::bnode(j as u64 % 1037).0,
                            vocab(8),
                            Id::DEFAULT_GRAPH.0,
                        ]
                    })
                    .collect();
                rows.sort_unstable();
                runs::write_run(&file, &rows, 2).unwrap();
                files.push(file);
                all.extend(rows);
            }
        });
        all.sort_unstable();
        for order in [Perm::Spo, Perm::Pso, Perm::Osp] {
            let mut got = Vec::new();
            merge::<Triple>(&pool, &files, order, Some(24), &mut |k| {
                got.push(k);
                Ok(())
            })
            .unwrap();
            assert_eq!(got, all);
        }
        let mut got = Vec::new();
        merge::<Compact>(&pool, &files, Perm::Gspo, Some(24), &mut |k| {
            got.push(k);
            Ok(())
        })
        .unwrap();
        assert_eq!(got, all);
        assert!(matches!(
            merge::<Key>(&pool, &files, Perm::Spo, None, &mut |_| Err(
                Error::Cancelled
            )),
            Err(Error::Cancelled)
        ));
        std::fs::OpenOptions::new()
            .write(true)
            .open(files.last().unwrap())
            .unwrap()
            .set_len(17)
            .unwrap();
        assert!(merge::<Key>(&pool, &files, Perm::Spo, None, &mut |_| Ok(())).is_err());
    }
}
