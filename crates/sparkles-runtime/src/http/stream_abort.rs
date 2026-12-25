//! Stream body abort signal shared between `sparkles-runtime` middleware (`obs`, `ratelimit`)
//! and `sparkles-http` finite-body streaming.

use parking_lot::Mutex;
use sparkles::sparql::progress::Outcome;
use std::sync::Arc;

type Callback = Box<dyn FnOnce() + Send + 'static>;
type EndCallback = Box<dyn FnOnce(Outcome) + Send + 'static>;

pub fn finalize_callback(kind: &'static str, callback: Callback) {
    if std::panic::catch_unwind(std::panic::AssertUnwindSafe(callback)).is_err() {
        // These are the fixed internal finalizers, not engine work or
        // public pool-waker callbacks. The abort's earlier real cause stays
        // primary; this secondary fault must not skip another finalizer or
        // body wake/notify, including during producer unwinding or late binding.
        tracing::error!(target: "sparkles::http::stream::lifetime", callback = kind, "stream body abort finalizer panicked");
    }
}

/// What ended a body first.
#[derive(Clone, Copy, PartialEq, Eq)]
enum End {
    /// a limit or the producer
    Failed,
    /// the client, by dropping it unread
    Dropped,
}

#[derive(Default)]
struct SignalState {
    /// Recorded before the callbacks run, so that a drop between the two finds it.
    end: Option<End>,
    /// The outcome of the body's first failure, from the moment that the abort is decided.
    cause: Option<Outcome>,
    /// The abort is announced, which is after the body gave up its buffers.
    aborted: bool,
    admission_bound: bool,
    observation_bound: bool,
    admission: Option<Callback>,
    observation: Option<Callback>,
    registration: Option<EndCallback>,
}

/// Retains the abort fact for middleware registration races, without retaining a body.
#[derive(Clone, Default)]
pub struct Abort(Arc<Mutex<SignalState>>);

impl Abort {
    pub fn is_aborted(&self) -> bool {
        self.0.lock().aborted
    }

    /// Why the body is aborted, also while the abort is still being announced.
    pub fn cause(&self) -> Option<Outcome> {
        self.0.lock().cause
    }

    /// Record that the body failed and why, before [`fire`](Self::fire) announces it. The
    /// cause is `outcome`, or `after_drop` when the client dropped the body first. The first
    /// end and the first cause stay. Both are settled in one step, so whoever finds the
    /// failure finds its cause. Returns whether the body failed before the client dropped it.
    pub fn latch_failure(&self, outcome: Outcome, after_drop: Outcome) -> bool {
        let mut state = self.0.lock();
        let failed = *state.end.get_or_insert(End::Failed) == End::Failed;
        state
            .cause
            .get_or_insert(if failed { outcome } else { after_drop });
        failed
    }

    /// Record that the client dropped the body. Returns whether it did so before the body
    /// failed.
    pub fn latch_drop(&self) -> bool {
        *self.0.lock().end.get_or_insert(End::Dropped) == End::Dropped
    }

    pub fn bind_admission(&self, callback: impl FnOnce() + Send + 'static) {
        self.bind(true, Box::new(callback));
    }

    pub fn bind_observation(&self, callback: impl FnOnce() + Send + 'static) {
        self.bind(false, Box::new(callback));
    }

    /// Bind an observation that is told whether the client's drop was the first end of
    /// the body. The callback can run between the latch and the body's own report, so it
    /// reads the latch when it runs instead of assuming a failure.
    pub fn bind_end_observation(&self, callback: impl FnOnce(bool) + Send + 'static) {
        // The signal holds the callback, so the callback must not hold the signal.
        let signal = Arc::downgrade(&self.0);
        self.bind_observation(move || {
            callback(
                signal
                    .upgrade()
                    .is_some_and(|s| s.lock().end == Some(End::Dropped)),
            );
        });
    }

    /// Call `callback` with the outcome of the body's first failure when it is aborted, or
    /// now if it already was.
    pub fn bind_registration(&self, callback: impl FnOnce(Outcome) + Send + 'static) {
        let mut state = self.0.lock();
        if let Some(outcome) = state.cause.filter(|_| state.aborted) {
            drop(state);
            finalize_callback("registration", Box::new(move || callback(outcome)));
            return;
        }
        assert!(
            state.registration.is_none(),
            "body lifetime callback registered twice"
        );
        state.registration = Some(Box::new(callback));
    }

    #[cfg(any(test, feature = "failpoints"))]
    pub fn try_lock_free(&self) -> bool {
        self.0.try_lock().is_some()
    }

    #[cfg(any(test, feature = "failpoints"))]
    pub fn both_bound(&self) -> bool {
        let s = self.0.lock();
        s.admission_bound && s.observation_bound
    }

    #[doc(hidden)]
    pub fn bind(&self, admission: bool, callback: Callback) {
        let immediate = {
            let mut state = self.0.lock();
            let bound = if admission {
                &mut state.admission_bound
            } else {
                &mut state.observation_bound
            };
            assert!(!*bound, "body lifetime callback registered twice");
            *bound = true;
            if state.aborted {
                Some(callback)
            } else {
                let slot = if admission {
                    &mut state.admission
                } else {
                    &mut state.observation
                };
                assert!(slot.is_none(), "body lifetime callback registered twice");
                *slot = Some(callback);
                None
            }
        };
        if let Some(callback) = immediate {
            finalize_callback(
                if admission {
                    "admission"
                } else {
                    "observation"
                },
                callback,
            );
        }
    }

    /// Announce that the body was aborted, with `outcome` as the cause unless one was
    /// [latched](Self::latch_failure). Only the first call has an effect.
    pub fn fire(&self, outcome: Outcome) {
        let (callbacks, registration, outcome) = {
            let mut state = self.0.lock();
            if state.aborted {
                return;
            }
            state.aborted = true;
            let outcome = *state.cause.get_or_insert(outcome);
            (
                [state.admission.take(), state.observation.take()],
                state.registration.take(),
                outcome,
            )
        };
        for (kind, callback) in ["admission", "observation"].into_iter().zip(callbacks) {
            if let Some(callback) = callback {
                finalize_callback(kind, callback);
            }
        }
        if let Some(callback) = registration {
            finalize_callback("registration", Box::new(move || callback(outcome)));
        }
    }
}
