//! HTTP request draining around the catalog's restore publication.
use crate::state::{AppState, Dataset, DbType, Reservation};
use sparkles_backup::{BackupError, Code};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Read a staged restore directory's dataset identity from `dataset.json`, if present.
fn staged_dataset_id(dir: &Path) -> Option<uuid::Uuid> {
    let bytes = std::fs::read(dir.join("dataset.json")).ok()?;
    let value: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
    serde_json::from_value(value.get("id")?.clone()).ok()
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
    #[cfg(all(any(test, feature = "failpoints"), feature = "otel"))]
    st.lifecycle_hooks
        .run(crate::state::tests::HookPoint::SwapReserved, name);
    crate::compaction::cancel(st, name);
    crate::tiering::cancel(st, name);
    if let Some(f) = st.mcp_hooks().on_restore_cancel {
        f(st, name);
    }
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
    // When replacing dataset identity (regardless of whether `keep` retains the replaced
    // directory on disk), durably journal the predecessor's identity before catalog
    // publication so cleanup replays on startup if this process stops before `forget`
    // completes or if the registry commit is indeterminate.
    let pending_old_id = match st.catalog.get(name).map(|d| d.dataset_id()) {
        Some(old_id)
            if st
                .governance
                .has_records_for(old_id)
                .map_err(|e| BackupError::new(Code::Internal, format!("{e:?}")))?
                && staged_dataset_id(restored) != Some(old_id) =>
        {
            st.governance
                .record_pending_forget(name, old_id)
                .map_err(|e| BackupError::new(Code::Internal, format!("{e:?}")))?;
            Some(old_id)
        }
        _ => None,
    };
    // Keep the predecessor's `$other` counters pending until the catalog closes the
    // opening or the swap refuses it.
    let mut swapping = st.begin_swap(name);
    if let Some(f) = st.mcp_hooks().on_restore_detach {
        f(st, name);
    }
    #[cfg(all(any(test, feature = "failpoints"), feature = "otel"))]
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
            // Only clear the journal when rollback to the predecessor is established;
            // on an indeterminate registry commit or failed rollback, retain the journal
            // so startup replay resolves whichever identity recovery selects.
            if let Some(old_id) = pending_old_id
                && st
                    .catalog
                    .get(name)
                    .is_some_and(|d| d.dataset_id() == old_id)
            {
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
            #[cfg(any(test, feature = "failpoints"))]
            let skip = st.governance.skip_forget_after_swap();
            #[cfg(not(any(test, feature = "failpoints")))]
            let skip = false;
            if !skip && let Err(e) = st.governance.forget(old_id) {
                tracing::warn!(
                    target: "sparkles::backup::swap",
                    dataset = %name,
                    error = ?e,
                    "the governance records of a replaced dataset identity were kept; cleanup will replay at startup"
                );
            }
        }
    }
    Ok(ds.expect("replaced"))
}
