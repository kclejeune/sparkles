//! Stream body abort signal shared between `sparkles-runtime` middleware (`obs`, `ratelimit`)
//! and `sparkles-http` finite-body streaming.

use parking_lot::Mutex;
use std::sync::Arc;

type Callback = Box<dyn FnOnce() + Send + 'static>;

pub fn finalize_callback(kind: &'static str, callback: Callback) {
    if std::panic::catch_unwind(std::panic::AssertUnwindSafe(callback)).is_err() {
        // These are the two fixed internal finalizers, not engine work or
        // public pool-waker callbacks. The abort's earlier real cause stays
        // primary; this secondary fault must not skip another finalizer or
        // body wake/notify, including during producer unwinding or late binding.
        tracing::error!(target: "sparkles::http::stream::lifetime", callback = kind, "stream body abort finalizer panicked");
    }
}

#[derive(Default)]
struct SignalState {
    aborted: bool,
    admission_bound: bool,
    observation_bound: bool,
    admission: Option<Callback>,
    observation: Option<Callback>,
}

/// Retains the abort fact for middleware registration races, without retaining a body.
#[derive(Clone, Default)]
pub struct Abort(Arc<Mutex<SignalState>>);

impl Abort {
    pub fn is_aborted(&self) -> bool {
        self.0.lock().aborted
    }

    pub fn bind_admission(&self, callback: impl FnOnce() + Send + 'static) {
        self.bind(true, Box::new(callback));
    }

    pub fn bind_observation(&self, callback: impl FnOnce() + Send + 'static) {
        self.bind(false, Box::new(callback));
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

    pub fn fire(&self) {
        let callbacks = {
            let mut state = self.0.lock();
            if state.aborted {
                return;
            }
            state.aborted = true;
            [state.admission.take(), state.observation.take()]
        };
        for (kind, callback) in ["admission", "observation"].into_iter().zip(callbacks) {
            if let Some(callback) = callback {
                finalize_callback(kind, callback);
            }
        }
    }
}
