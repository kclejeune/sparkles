//! The join kernels that both executors call.
//!
//! Each kernel knows one algorithm over column batches and nothing about the mode that
//! runs it. The eager executor hands a kernel its whole input tables as one batch and
//! runs the probe in parallel pieces, and the cursor hands it the batches it pulls. The
//! galloping search here is the one that merge joins, lower-bound zippers and the index
//! join step with.

pub(crate) mod gallop;
pub(crate) mod hash;
pub(crate) mod inequality;
pub(crate) mod leapfrog;
pub(crate) mod merge;
pub(crate) mod zipper;

pub(crate) use gallop::{gallop, gallop_to, search};

/// Count a matching pair of runs without forming its Cartesian product.
pub(super) fn add_product(total: u64, left: u64, right: u64) -> crate::error::Result<u64> {
    left.checked_mul(right)
        .and_then(|n| total.checked_add(n))
        .ok_or_else(|| crate::Error::invalid("join count overflow"))
}
