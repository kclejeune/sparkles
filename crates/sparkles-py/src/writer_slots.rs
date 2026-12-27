//! Shared transaction owner slots and stream-write guards across dataset aliases.

use crate::errors::new_err;
use crate::txn::WriterSlot;
use pyo3::prelude::*;
use std::sync::{Arc, Mutex};

/// Dataset aliases share the transaction owner slot while any alias or transaction
/// lives, so an alias cannot wait for a writer lock held by its own Python thread.
/// Keying by `(state_ptr, dataset_id, owner_dataset_id)` prevents an uncollected
/// closed handle at a reused heap address from shadowing a new dataset's family id,
/// and lets family-wide guards detect open transactions on any live or retained
/// deleted branch without taking store or branch-table locks.
type SlotKey = (usize, u128, u128);
type Slots =
    std::collections::HashMap<SlotKey, std::sync::Weak<Mutex<Option<std::thread::ThreadId>>>>;

fn slot_key(ds: &sparkles::Dataset) -> SlotKey {
    (
        ds.state() as *const _ as usize,
        ds.store().dataset_id().as_u128(),
        ds.store().owner_dataset_id().as_u128(),
    )
}

fn writer_slots() -> std::sync::MutexGuard<'static, Slots> {
    static SLOTS: std::sync::OnceLock<Mutex<Slots>> = std::sync::OnceLock::new();
    SLOTS
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

pub(crate) fn writer_slot(ds: &sparkles::Dataset) -> WriterSlot {
    let mut slots = writer_slots();
    slots.retain(|_, v| v.strong_count() > 0);
    let key = slot_key(ds);
    if let Some(slot) = slots.get(&key).and_then(std::sync::Weak::upgrade) {
        return slot;
    }
    let slot = Arc::new(Mutex::new(None));
    slots.insert(key, Arc::downgrade(&slot));
    slot
}

/// The threads with a load or replacement from a file object in flight on each dataset,
/// by `(slot_key, thread_id)`, with how many each has. Kept apart from the transaction
/// owner, which another thread can hold while a stream write waits for it.
type StreamCallers = std::collections::HashMap<(SlotKey, std::thread::ThreadId), usize>;

fn stream_callers() -> std::sync::MutexGuard<'static, StreamCallers> {
    static CALLERS: std::sync::OnceLock<Mutex<StreamCallers>> = std::sync::OnceLock::new();
    CALLERS
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

/// The calling thread registered as a stream caller of the dataset while a load or
/// replacement from a file object runs on its own thread. Its signal handlers run on this
/// thread while the write may hold the writer lock and wait for them, so a write that a
/// handler makes to the same dataset is refused by [`check_transaction`] instead of
/// waiting for that lock. The registration ends when this is dropped, on every path,
/// including an error or a panic.
pub(crate) struct StreamWrite {
    key: (SlotKey, std::thread::ThreadId),
}

impl StreamWrite {
    pub(crate) fn begin(ds: &sparkles::Dataset) -> StreamWrite {
        let key = (slot_key(ds), std::thread::current().id());
        *stream_callers().entry(key).or_insert(0) += 1;
        StreamWrite { key }
    }
}

impl Drop for StreamWrite {
    fn drop(&mut self) {
        let mut callers = stream_callers();
        if let Some(n) = callers.get_mut(&self.key) {
            *n -= 1;
            if *n == 0 {
                callers.remove(&self.key);
            }
        }
    }
}

/// Reject waiting for a store lock owned by this Python thread's transaction.
/// Checking the shared state also covers aliases obtained through a catalog.
pub(crate) fn check_transaction(py: Python<'_>, ds: &sparkles::Dataset) -> PyResult<()> {
    let me = std::thread::current().id();
    let streaming = stream_callers().contains_key(&(slot_key(ds), me));
    if streaming || *writer_slot(ds).lock().unwrap() == Some(me) {
        return Err(new_err(
            py,
            "ConflictError",
            "this thread has an open transaction on the dataset, or a load or replacement from a file object: finish it before this operation",
        ));
    }
    Ok(())
}

/// Reject waiting for any writer lock in `ds`'s dataset family owned by this Python
/// thread (including `main`, live branches, aliases, and retained deleted branches)
/// without acquiring any store or branch-table lock.
pub(crate) fn check_family_transactions(py: Python<'_>, ds: &sparkles::Dataset) -> PyResult<()> {
    let me = std::thread::current().id();
    let owner = ds.store().owner_dataset_id().as_u128();
    let streaming = stream_callers()
        .keys()
        .any(|((_, _, family), tid)| *family == owner && *tid == me);
    if streaming {
        return Err(new_err(
            py,
            "ConflictError",
            "this thread has an open transaction on the dataset family, or a load or replacement from a file object: finish it before this operation",
        ));
    }
    let family_slots: Vec<WriterSlot> = {
        let mut slots = writer_slots();
        slots.retain(|_, v| v.strong_count() > 0);
        slots
            .iter()
            .filter(|((_, _, family), _)| *family == owner)
            .filter_map(|(_, weak)| weak.upgrade())
            .collect()
    };
    for slot in family_slots {
        if *slot.lock().unwrap_or_else(|e| e.into_inner()) == Some(me) {
            return Err(new_err(
                py,
                "ConflictError",
                "this thread has an open transaction on the dataset family, or a load or replacement from a file object: finish it before this operation",
            ));
        }
    }
    Ok(())
}
