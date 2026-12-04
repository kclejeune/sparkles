//! Latest-only coalescing progress bridge from Rust engine workers to JavaScript.
//!
//! Intermediate progress updates received while the JavaScript thread is busy overwrite a
//! single slot so the queue stays O(1) bounded and only the latest monotonic update is
//! delivered. Closing the guard suppresses any callback that has not yet been delivered.

use napi::bindgen_prelude::{FnArgs, Function};
use napi::threadsafe_function::{ThreadsafeFunction, ThreadsafeFunctionCallMode};
use parking_lot::Mutex;
use sparkles::task::Progress;
use std::sync::Arc;

struct Slot {
    latest: Option<(f64, String)>,
    scheduled: bool,
    closed: bool,
    last_fraction: f64,
}

/// RAII handle that closes the progress bridge when an operation finishes, fails or cancels.
pub(crate) struct ProgressGuard {
    slot: Option<Arc<Mutex<Slot>>>,
}

impl ProgressGuard {
    pub(crate) fn none() -> Self {
        Self { slot: None }
    }

    pub(crate) fn close(&self) {
        if let Some(slot) = &self.slot {
            let mut st = slot.lock();
            st.closed = true;
            st.latest = None;
        }
    }
}

impl Drop for ProgressGuard {
    fn drop(&mut self) {
        self.close();
    }
}

type ProgressTsfn = ThreadsafeFunction<(), (), FnArgs<(f64, String)>, napi::Status, false, true, 1>;

/// Build a [`Progress`] sink and its closing [`ProgressGuard`] from an optional JS callback.
///
/// The JavaScript callback receives `(fraction: number, message: string)` and must ignore
/// `NaN` fractions (sent as a no-op sentinel if the guard closed before the queued tick ran).
pub(crate) fn bridge(
    on_progress: Option<Function<'_, FnArgs<(f64, String)>, ()>>,
) -> napi::Result<(Progress, ProgressGuard)> {
    let Some(cb) = on_progress else {
        return Ok((Progress::default(), ProgressGuard::none()));
    };
    let slot = Arc::new(Mutex::new(Slot {
        latest: None,
        scheduled: false,
        closed: false,
        last_fraction: 0.0,
    }));
    let read_slot = slot.clone();
    let tsfn: ProgressTsfn = cb
        .build_threadsafe_function::<()>()
        .callee_handled::<false>()
        .weak::<true>()
        .max_queue_size::<1>()
        .build_callback(move |_| {
            let mut st = read_slot.lock();
            st.scheduled = false;
            if st.closed {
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
        if !st.scheduled {
            st.scheduled = true;
            drop(st);
            if tsfn.call((), ThreadsafeFunctionCallMode::NonBlocking) != napi::Status::Ok {
                write_slot.lock().scheduled = false;
            }
        }
    });
    Ok((progress, ProgressGuard { slot: Some(slot) }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slot_coalesces_monotonically_and_stops_on_close() {
        let slot = Arc::new(Mutex::new(Slot {
            latest: None,
            scheduled: false,
            closed: false,
            last_fraction: 0.0,
        }));
        let guard = ProgressGuard {
            slot: Some(slot.clone()),
        };
        {
            let mut st = slot.lock();
            st.last_fraction = 0.4;
            st.latest = Some((0.4, "a".into()));
            // non-monotonic update clamps up to last_fraction
            let f = 0.2_f64.clamp(0.0, 1.0).max(st.last_fraction);
            st.last_fraction = f;
            st.latest = Some((f, "b".into()));
        }
        assert_eq!(slot.lock().latest, Some((0.4, "b".into())));
        drop(guard);
        let st = slot.lock();
        assert!(st.closed);
        assert!(st.latest.is_none());
    }
}
