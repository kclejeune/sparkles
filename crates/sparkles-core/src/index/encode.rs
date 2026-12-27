//! The encoding of one permutation block, in the writer's thread or ahead of it in a pool.

use super::{SEG_ROWS, append_lz4_column, bp128, encode_column, encode_deltas, patch, ranges};
use crate::error::{Error, Result};
use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, sync_channel};

/// The rows of a block and their encoded form.
#[derive(Default)]
pub(super) struct Block {
    pub cols: [Vec<u64>; 4],
    /// the encoded columns one after another
    pub enc: Vec<u8>,
    /// the bytes of each column in `enc`
    pub col_len: [u32; 4],
    /// the bytes of each frame of a column
    pub lens: [Vec<u32>; 4],
    pub scratch: Vec<u8>,
}

impl Block {
    /// Encode the columns as frames of [`SEG_ROWS`] rows. The frames in the mask of
    /// `reuse` are copied from its source.
    pub fn encode(
        &mut self,
        shift: u8,
        packed: bool,
        reuse: Option<patch::Reuse<'_>>,
    ) -> Result<()> {
        self.enc.clear();
        for (c, (col, lens)) in self.cols.iter().zip(&mut self.lens).enumerate() {
            let start = self.enc.len();
            lens.clear();
            for (s, frame) in col.chunks(SEG_ROWS).enumerate() {
                let from = self.enc.len();
                if let Some(r) = &reuse
                    && r.mask & (1 << s) != 0
                {
                    let bytes = r.source.bounded_frame(&r.data, r.block, c, s, || Ok(()))?;
                    // A directory length is untrusted. Keep a raw
                    // copy inside the ordinary writer's frame bound.
                    if bytes.len() > 4 + lz4_flex::block::get_maximum_output_size(SEG_ROWS * 10) {
                        return Err(Error::Corrupt("oversized patch frame".into()));
                    }
                    self.enc.extend_from_slice(bytes);
                } else if shift != 0 && packed {
                    bp128::encode(frame, shift, &mut self.enc);
                } else {
                    self.scratch.clear();
                    if shift != 0 {
                        encode_deltas(
                            frame.iter().map(|&v| ranges::rotate(v, shift)),
                            &mut self.scratch,
                        );
                    } else {
                        encode_deltas(frame.iter().copied(), &mut self.scratch);
                    }
                    append_lz4_column(&self.scratch, &mut self.enc);
                }
                lens.push((self.enc.len() - from) as u32);
            }
            self.col_len[c] = (self.enc.len() - start) as u32;
        }
        Ok(())
    }

    /// Encode each column as one frame, the layout of format 2.
    pub fn encode_whole(&mut self) {
        self.enc.clear();
        for (col, len) in self.cols.iter().zip(&mut self.col_len) {
            let bytes = encode_column(col, &mut self.scratch);
            *len = bytes.len() as u32;
            self.enc.extend_from_slice(&bytes);
        }
    }

    /// Drop the rows and keep the memory.
    pub fn clear(&mut self) {
        for col in &mut self.cols {
            col.clear();
        }
    }
}

/// Blocks that the threads of a pool encode while their writer collects the next one.
pub(super) struct Ahead {
    pool: Arc<rayon::ThreadPool>,
    /// one channel per block, in the order of the blocks
    blocks: VecDeque<Receiver<Result<Block>>>,
    spare: Vec<Block>,
}

impl Ahead {
    /// Blocks submitted and not yet written. Each holds 1 MiB of rows and at most about
    /// as much of encoded columns.
    const DEPTH: usize = 4;

    pub fn new(pool: Arc<rayon::ThreadPool>) -> Self {
        Ahead {
            pool,
            blocks: VecDeque::with_capacity(Self::DEPTH),
            spare: Vec::new(),
        }
    }

    /// Hand over `block`, which is empty afterwards. Returns the oldest block, encoded,
    /// once [`Self::DEPTH`] of them are ahead.
    pub fn submit(&mut self, block: &mut Block, shift: u8, packed: bool) -> Result<Option<Block>> {
        let done = if self.blocks.len() == Self::DEPTH {
            self.next().transpose()?
        } else {
            None
        };
        let mut full = std::mem::replace(block, self.spare.pop().unwrap_or_default());
        let (tx, rx) = sync_channel(1);
        self.pool.spawn(move || {
            // A panic that left the task would abort the process.
            let encode = std::panic::AssertUnwindSafe(|| full.encode(shift, packed, None));
            let encoded = std::panic::catch_unwind(encode).unwrap_or_else(|_| Err(panicked()));
            // The writer stopped early when nothing receives the block.
            let _ = tx.send(encoded.map(|()| full));
        });
        self.blocks.push_back(rx);
        Ok(done)
    }

    /// Wait for the oldest block.
    pub fn next(&mut self) -> Option<Result<Block>> {
        let block = self.blocks.pop_front()?;
        Some(block.recv().unwrap_or_else(|_| Err(panicked())))
    }

    /// Keep the memory of a written block for a later one.
    pub fn recycle(&mut self, mut block: Block) {
        block.clear();
        self.spare.push(block);
    }
}

fn panicked() -> Error {
    Error::Corrupt("a thread that encodes permutation blocks panicked".into())
}
