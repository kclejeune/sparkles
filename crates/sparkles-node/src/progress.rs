//! Latest-only coalescing progress bridge from Rust engine workers to JavaScript.
//!
//! Intermediate progress updates received while the JavaScript thread is busy overwrite a
//! single slot so the queue stays O(1) bounded and only the latest monotonic update is
//! delivered. On failure or cancellation, dropping [`ProgressGuard`] clears pending ticks
//! so stale updates never fire. On success, [`ProgressGuard::succeed`] preserves any
//! undelivered final update so [`spawn`] flushes it on the JavaScript thread immediately
//! before resolving the returned promise.

use napi::Env;
use napi::bindgen_prelude::{FnArgs, Function, FunctionRef, PromiseRaw, ToNapiValue};
use napi::threadsafe_function::{ThreadsafeFunction, ThreadsafeFunctionCallMode};
use parking_lot::Mutex;
use sparkles::task::Progress;
use std::future::Future;
use std::sync::Arc;

pub(crate) type SharedSlot = Arc<Mutex<Slot>>;

pub(crate) struct Slot {
    latest: Option<(f64, String)>,
    scheduled: bool,
    closed: bool,
    last_fraction: f64,
}

impl Slot {
    fn new() -> Arc<Mutex<Self>> {
        Arc::new(Mutex::new(Self {
            latest: None,
            scheduled: false,
            closed: false,
            last_fraction: 0.0,
        }))
    }

    /// Take any undelivered final progress event and mark the slot closed.
    pub(crate) fn take_final(&mut self) -> Option<(f64, String)> {
        self.closed = true;
        self.latest.take()
    }

    /// Mark closed and discard any pending update (used on error/cancellation).
    pub(crate) fn discard(&mut self) {
        self.closed = true;
        self.latest = None;
    }

    /// Mark closed to stop further updates while keeping any pending final update intact.
    pub(crate) fn succeed(&mut self) {
        self.closed = true;
    }
}

/// RAII handle that closes the progress bridge when an operation finishes, fails or cancels.
pub(crate) struct ProgressGuard {
    slot: Option<Arc<Mutex<Slot>>>,
    succeeded: bool,
}

impl ProgressGuard {
    pub(crate) fn none() -> Self {
        Self {
            slot: None,
            succeeded: false,
        }
    }

    /// Mark the operation successful: stop further reports while preserving any pending
    /// final update so the JS completion callback can deliver it before settling the promise.
    pub(crate) fn succeed(mut self) {
        self.succeeded = true;
        if let Some(slot) = &self.slot {
            slot.lock().succeed();
        }
    }

    /// Discard any pending update and close the bridge (for failure/cancellation).
    pub(crate) fn close(&self) {
        if let Some(slot) = &self.slot {
            slot.lock().discard();
        }
    }
}

impl Drop for ProgressGuard {
    fn drop(&mut self) {
        if !self.succeeded {
            self.close();
        }
    }
}

type ProgressTsfn = ThreadsafeFunction<(), (), FnArgs<(f64, String)>, napi::Status, false, true, 1>;

/// Build a [`Progress`] sink, its [`ProgressGuard`], and the shared slot from an optional JS
/// callback. The JavaScript callback receives `(fraction: number, message: string)` and
/// ignores `NaN` fractions (sent as a no-op sentinel when the slot was drained or closed).
pub(crate) fn bridge_with_slot(
    on_progress: Option<&Function<'_, FnArgs<(f64, String)>, ()>>,
) -> napi::Result<(Progress, ProgressGuard, Option<SharedSlot>)> {
    let Some(cb) = on_progress else {
        return Ok((Progress::default(), ProgressGuard::none(), None));
    };
    let slot = Slot::new();
    let read_slot = slot.clone();
    let tsfn: ProgressTsfn = cb
        .build_threadsafe_function::<()>()
        .callee_handled::<false>()
        .weak::<true>()
        .max_queue_size::<1>()
        .build_callback(move |_| {
            let mut st = read_slot.lock();
            st.scheduled = false;
            if st.closed || st.last_fraction == 1.0 {
                return Ok(FnArgs::from((f64::NAN, String::new())));
            }
            match st.latest.take() {
                Some((f, m)) => Ok(FnArgs::from((f, m))),
                None => Ok(FnArgs::from((f64::NAN, String::new()))),
            }
        })?;
    let write_slot = slot.clone();
    let progress = Progress::new(move |fraction, message| {
        let mut st = write_slot.lock();
        if st.closed {
            return;
        }
        let f = if fraction.is_finite() {
            f64::from(fraction).clamp(0.0, 1.0).max(st.last_fraction)
        } else {
            st.last_fraction
        };
        st.last_fraction = f;
        st.latest = Some((f, message.to_owned()));
        // Even a successful engine phase can be followed by a failed
        // operation. Release 1.0 only from the JS success continuation.
        if f < 1.0 && !st.scheduled {
            st.scheduled = true;
            drop(st);
            if tsfn.call((), ThreadsafeFunctionCallMode::NonBlocking) != napi::Status::Ok {
                write_slot.lock().scheduled = false;
            }
        }
    });
    Ok((
        progress,
        ProgressGuard {
            slot: Some(slot.clone()),
            succeeded: false,
        },
        Some(slot),
    ))
}

/// Flush any undelivered final progress event onto the JS callback before resolving a promise.
pub(crate) fn flush_on_js(
    env: &Env,
    slot: Option<&Arc<Mutex<Slot>>>,
    cb_ref: Option<&FunctionRef<FnArgs<(f64, String)>, ()>>,
) {
    let Some(slot) = slot else {
        return;
    };
    let pending = slot.lock().take_final();
    if let (Some((f, msg)), Some(cb_ref)) = (pending, cb_ref)
        && let Ok(func) = cb_ref.borrow_back(env)
    {
        let _ = func.call(FnArgs::from((f, msg)));
    }
}

/// Run an async native operation with optional progress reporting, guaranteeing that any
/// undelivered final progress event on success is delivered on the JS thread before the
/// returned promise settles, while discarding stale updates on error or cancellation.
pub(crate) fn spawn<'env, T, Fut>(
    env: &'env Env,
    on_progress: Option<Function<'env, FnArgs<(f64, String)>, ()>>,
    build: impl FnOnce(Progress) -> Fut,
) -> napi::Result<PromiseRaw<'env, T>>
where
    T: ToNapiValue + Send + 'static,
    Fut: Future<Output = napi::Result<T>> + Send + 'static,
{
    let Some(cb) = on_progress else {
        return env.spawn_future(build(Progress::default()));
    };
    let cb_ref = cb.create_ref()?;
    let (progress, guard, slot) = bridge_with_slot(Some(&cb))?;
    let fut = build(progress);
    env.spawn_future_with_callback(
        async move {
            let res = fut.await;
            if res.is_ok() {
                guard.succeed();
            } else {
                drop(guard);
            }
            res
        },
        move |env, val| {
            flush_on_js(env, slot.as_ref(), Some(&cb_ref));
            Ok(val)
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slot_coalesces_monotonically_preserves_success_and_discards_failure() {
        let slot = Slot::new();
        let guard = ProgressGuard {
            slot: Some(slot.clone()),
            succeeded: false,
        };
        {
            let mut st = slot.lock();
            st.last_fraction = 0.4;
            st.latest = Some((0.4, "a".into()));
            let f = 0.2_f64.clamp(0.0, 1.0).max(st.last_fraction);
            st.last_fraction = f;
            st.latest = Some((f, "b".into()));
        }
        assert_eq!(slot.lock().latest, Some((0.4, "b".into())));
        // On success, guard preserves latest for JS-thread flush before promise resolution
        guard.succeed();
        assert!(slot.lock().closed);
        assert_eq!(slot.lock().take_final(), Some((0.4, "b".into())));
        assert!(slot.lock().latest.is_none());

        // On failure/cancellation (Drop without succeed), latest is discarded
        let slot2 = Slot::new();
        let guard2 = ProgressGuard {
            slot: Some(slot2.clone()),
            succeeded: false,
        };
        slot2.lock().latest = Some((0.5, "stale".into()));
        drop(guard2);
        let st2 = slot2.lock();
        assert!(st2.closed);
        assert!(st2.latest.is_none());
    }
}
