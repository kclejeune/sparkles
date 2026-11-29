//! HTTP request draining around the catalog's restore publication.
use crate::state::{AppState, Dataset, DbType, Reservation};
use sparkles_backup::{BackupError, Code};
use std::path::Path;
use std::sync::Arc;
#[cfg(test)]
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

#[cfg(test)]
static SKIP_GOVERNANCE_FORGET_AFTER_SWAP: AtomicBool = AtomicBool::new(false);

/// Test helper: simulate a shutdown right after catalog publication and before the
/// replaced identity's governance records are forgotten.
#[cfg(test)]
pub(crate) fn skip_governance_forget_after_swap_for_tests(on: bool) {
    SKIP_GOVERNANCE_FORGET_AFTER_SWAP.store(on, Ordering::SeqCst);
}

pub fn publish_new(
    st: &Arc<AppState>,
    reservation: Reservation,
    restored: &Path,
) -> Result<Arc<Dataset>, BackupError> {
    let name = reservation.name().to_string();
    let _req = st.governance.lock_requirement();
    crate::governance::enforce_staged_locked(st, restored)
        .map_err(|e| BackupError::new(Code::Internal, e.to_string()))?;
    let dataset = st
        .catalog
        .publish_restored(reservation, restored)
        .map_err(super::ops::library_error)?;
    crate::governance::enforce_store_locked(st, dataset.store())
        .map_err(|e| BackupError::new(Code::Internal, e.to_string()))?;
    Ok(st.cache_published(&name, DbType::Persistent, dataset))
}

pub fn replace_in_place(
    st: &Arc<AppState>,
    name: &str,
    restored: &Path,
    task: &str,
    keep: bool,
) -> Result<Arc<Dataset>, BackupError> {
    let r = st
        .reserve_restore(name, task)
        .map_err(|e| BackupError::new(Code::DatasetBusy, e.to_string()))?;
    #[cfg(all(test, feature = "otel"))]
    st.lifecycle_hooks
        .run(crate::state::tests::HookPoint::SwapReserved, name);
    crate::compaction::cancel(st, name);
    #[cfg(feature = "mcp")]
    st.graphrag.cancel_auto_refresh(st, name);
    let start = Instant::now();
    loop {
        let busy = st.get(name).is_some_and(|ds| Arc::strong_count(&ds) > 2);
        if !busy {
            break;
        }
        if start.elapsed() >= Duration::from_secs(30) {
            return Err(BackupError::new(
                Code::DatasetBusy,
                format!("requests to /{name} did not finish within 30 s; the dataset is unchanged"),
            ));
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    // Serialize with vocabulary PUT/DELETE across the swap and governance enforcement.
    // PUT/DELETE take this lock before `main_dataset`, so waiters hold no `Arc<Dataset>`
    // and never stall the drain above.
    let _req = st.governance.lock_requirement();
    crate::governance::enforce_staged_locked(st, restored)
        .map_err(|e| BackupError::new(Code::Internal, e.to_string()))?;
    // When replacing dataset identity (`!keep`), durably journal the predecessor's
    // identity before catalog publication so cleanup replays on startup if this process
    // stops before `forget` completes.
    let pending_old_id = if !keep {
        match st.catalog.get(name).map(|d| d.dataset_id()) {
            Some(old_id)
                if st
                    .governance
                    .has_records_for(old_id)
                    .map_err(|e| BackupError::new(Code::Internal, format!("{e:?}")))? =>
            {
                st.governance
                    .record_pending_forget(name, old_id)
                    .map_err(|e| BackupError::new(Code::Internal, format!("{e:?}")))?;
                Some(old_id)
            }
            _ => None,
        }
    } else {
        None
    };
    // Keep the predecessor's `$other` counters pending until the catalog closes the
    // opening or the swap refuses it.
    let mut swapping = st.begin_swap(name);
    #[cfg(feature = "mcp")]
    st.graphrag.detach_circuit(name);
    #[cfg(all(test, feature = "otel"))]
    st.lifecycle_hooks
        .run(crate::state::tests::HookPoint::SwapPending, name);
    let mut old_dataset_id = None;
    let result =
        st.catalog
            .replace_restored_reserved_observed(r, restored, task, keep, |id, store| {
                old_dataset_id = Some(store.dataset_id());
                swapping.observe_close(name, id, store)
            });
    drop(swapping);
    // Recreate the HTTP observers on success and on rollback.
    let ds = st.get(name);
    let replaced = match result {
        Ok(replaced) => replaced,
        Err(err) => {
            if let Some(old_id) = pending_old_id {
                let _ = st.governance.clear_pending_forget(old_id);
            }
            return Err(super::ops::library_error(err));
        }
    };
    let new_dataset_id = replaced.dataset_id();
    crate::governance::enforce_store_locked(st, replaced.store())
        .map_err(|e| BackupError::new(Code::Internal, e.to_string()))?;
    if let Some(old_id) = old_dataset_id.or(pending_old_id) {
        if old_id == new_dataset_id {
            if pending_old_id.is_some() {
                let _ = st.governance.clear_pending_forget(old_id);
            }
        } else {
            #[cfg(test)]
            let skip = SKIP_GOVERNANCE_FORGET_AFTER_SWAP.load(Ordering::SeqCst);
            #[cfg(not(test))]
            let skip = false;
            if !skip && let Err(e) = st.governance.forget(old_id) {
                tracing::warn!(
                    dataset = %name,
                    error = ?e,
                    "the governance records of a replaced dataset identity were kept; cleanup will replay at startup"
                );
            }
        }
    }
    Ok(ds.expect("replaced"))
}
