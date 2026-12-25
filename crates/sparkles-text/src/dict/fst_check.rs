//! Opens the word FST of a compiled dictionary and checks every node a lookup can reach.
//!
//! `tantivy_fst` checks only the version and the length of an FST. It computes a node's
//! layout from the node's own bytes and panics when they are not what its builder writes,
//! so a damaged or crafted FST has to be refused before the first lookup.

use super::{Result, bad};
use std::collections::BTreeMap;
use tantivy_fst::raw::{Fst, Node};

/// The version and the type, before the first node.
const HEADER: usize = 16;
/// The number of keys and the root's address, after the last node.
const FOOTER: usize = 16;
/// The address of the final node without transitions, which has no bytes.
const EMPTY: usize = 0;

/// Opens `bytes` as an FST whose keys map to indexes below `words`.
pub(super) fn open(bytes: &[u8], words: usize) -> Result<Fst<Vec<u8>>> {
    let fst = Fst::new(bytes.to_vec()).map_err(bad)?;
    let root = u64::from_le_bytes(*bytes.last_chunk().ok_or_else(damaged)?);
    let root = usize::try_from(root).map_err(|_| damaged())?;
    // The largest sum of outputs on a path to each node still to visit. The builder
    // writes a node after the nodes it leads to, so taking the highest address first
    // visits each node once, after every path to it is known.
    let mut reached = BTreeMap::from([(root, 0u64)]);
    while let Some((addr, sum)) = reached.pop_last() {
        let node = node_at(&fst, bytes, addr)?;
        let add = |out: u64| {
            sum.checked_add(out)
                .filter(|&w| w < words as u64)
                .ok_or_else(|| bad("the word index names a word past the end of its table"))
        };
        // a lookup reads no output before its first byte
        if node.is_final() && addr != root {
            add(node.final_output().value())?;
        }
        for t in node.transitions() {
            let sum = add(t.out.value())?;
            if t.addr >= addr {
                return Err(damaged());
            }
            let known = reached.entry(t.addr).or_default();
            *known = sum.max(*known);
        }
    }
    Ok(fst)
}

fn damaged() -> crate::DictError {
    bad("the word index is damaged")
}

/// The node at `addr`, once its bytes are known to lie between the header and the footer
/// and its transitions to lead to addresses below it.
///
/// A node is read backwards from its address: a state byte, and then the fields that the
/// state calls for. The layout is that of FST versions 1 and 2, the ones [`Fst::new`]
/// accepts.
fn node_at<'f>(fst: &'f Fst<Vec<u8>>, bytes: &[u8], addr: usize) -> Result<Node<'f>> {
    if addr == EMPTY {
        return Ok(fst.node(addr));
    }
    let nodes = &bytes[..bytes.len() - FOOTER];
    let mut rest = Back {
        bytes: nodes.get(HEADER..=addr).ok_or_else(damaged)?,
    };
    let state = rest.byte()?;
    let low = state & 0b0011_1111;
    match state >> 6 {
        // one transition to the node just below, which the state byte or the next one
        // gives the input of
        0b11 => {
            rest.take(usize::from(low == 0))?;
        }
        // one transition, with its output and the distance to its node
        0b10 => {
            rest.take(usize::from(low == 0))?;
            let (delta, out) = pack_sizes(rest.byte()?)?;
            let deltas = rest.take(delta)?;
            rest.take(out)?;
            check_deltas(deltas, delta, 1, HEADER + rest.bytes.len())?;
        }
        // any number of transitions, and an output when the node is final
        kind => {
            let count = match low {
                0 => Some(rest.byte()?),
                _ => None,
            };
            let count = match count {
                None => usize::from(low),
                // a node with one transition is never written with a count byte, so 1
                // stands for 256
                Some(1) => 256,
                Some(n) => usize::from(n),
            };
            let (delta, out) = pack_sizes(rest.byte()?)?;
            // a node with many transitions has an index by input byte, from version 2
            if count > 32 && bytes[..8] != 1u64.to_le_bytes() {
                rest.take(256)?;
            }
            rest.take(count)?;
            let deltas = rest.take(count * delta)?;
            rest.take((count + usize::from(kind == 0b01)) * out)?;
            check_deltas(deltas, delta, count, HEADER + rest.bytes.len())?;
        }
    }
    Ok(fst.node(addr))
}

/// The bytes of a node not read so far, taken from their end.
struct Back<'a> {
    bytes: &'a [u8],
}

impl<'a> Back<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        let at = self.bytes.len().checked_sub(n).ok_or_else(damaged)?;
        let (rest, taken) = self.bytes.split_at(at);
        self.bytes = rest;
        Ok(taken)
    }

    fn byte(&mut self) -> Result<u8> {
        Ok(self.take(1)?[0])
    }
}

/// The bytes of each distance and of each output of a node.
fn pack_sizes(b: u8) -> Result<(usize, usize)> {
    let (delta, out) = (usize::from(b >> 4), usize::from(b & 0xF));
    if delta > 8 || out > 8 {
        return Err(damaged());
    }
    Ok((delta, out))
}

/// Checks that `count` distances of `size` bytes each lead from the node that starts at
/// `start` to an address in the file. A distance of 0 stands for the empty final node.
fn check_deltas(deltas: &[u8], size: usize, count: usize, start: usize) -> Result<()> {
    if count > 0 && size == 0 {
        return Err(damaged());
    }
    let ok = deltas.chunks(size.max(1)).all(|d| {
        let mut b = [0u8; 8];
        b[..d.len()].copy_from_slice(d);
        u64::from_le_bytes(b) <= start as u64
    });
    if ok { Ok(()) } else { Err(damaged()) }
}
