//! HTTP request draining around the catalog's restore publication.
use crate::state::{AppState, Dataset, DbType, Reservation};
use sparkles_backup::{BackupError, Code};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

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
    let replaced = result.map_err(super::ops::library_error)?;
    let new_dataset_id = replaced.dataset_id();
    crate::governance::enforce_store_locked(st, replaced.store())
        .map_err(|e| BackupError::new(Code::Internal, e.to_string()))?;
    if let Some(old_id) = old_dataset_id
        && old_id != new_dataset_id
        && let Err(e) = st.governance.forget(old_id)
    {
        tracing::warn!(
            dataset = %name,
            error = ?e,
            "the governance records of a replaced dataset identity were kept"
        );
    }
    Ok(ds.expect("replaced"))
}
