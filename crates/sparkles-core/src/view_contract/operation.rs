//! Thread-local deferred cleanup scope for incremental view runtime operations.
//!
//! Kept in `sparkles-core` so both `sparkles-core` (`terms`, `viewsvc`) and
//! `sparkles-incremental` (`runtime::worker`) share one thread-local queue without a
//! dependency cycle.

use sparkles_budget::MemoryLease;
use std::cell::RefCell;
use std::marker::PhantomData;
use std::mem::ManuallyDrop;
use std::rc::Rc;

struct Operations {
    depth: usize,
    close: Vec<Box<dyn FnOnce()>>,
}

type OperationStorage = ManuallyDrop<RefCell<Operations>>;

// A TLS owner can call views after other TLS destructors have run. This key must
// never register a destructor or become inaccessible during thread teardown.
const _: () = assert!(!std::mem::needs_drop::<OperationStorage>());

thread_local! {
    // Nesting can cross runtimes. No cleanup runs while any caller's metadata
    // locks or worker gate remain held on this thread. Every outer drain takes
    // and frees the pending Vec, leaving this destruction-free storage empty.
    static OPERATIONS: OperationStorage = const {
        ManuallyDrop::new(RefCell::new(Operations { depth: 0, close: Vec::new() }))
    };
}

/// Declare before operation-local guards, so cleanup runs after their locks drop.
#[must_use]
pub struct Operation {
    _not_send: PhantomData<Rc<()>>,
}

impl Operation {
    pub fn enter() -> Self {
        OPERATIONS.with(|s| s.borrow_mut().depth += 1);
        Operation {
            _not_send: PhantomData,
        }
    }

    /// Whether an operation is open on this thread.
    pub(crate) fn active() -> bool {
        OPERATIONS.with(|s| s.borrow().depth != 0)
    }

    pub fn release_publication(credit: MemoryLease) {
        Self::after(move || drop(credit));
    }

    pub fn after(f: impl FnOnce() + 'static) {
        let mut f = Some(f);
        let _ = OPERATIONS.try_with(|s| {
            let mut s = s.borrow_mut();
            if s.depth != 0 {
                s.close.push(Box::new(f.take().unwrap()));
            }
        });
        if let Some(f) = f {
            f();
        }
    }
}

impl Drop for Operation {
    fn drop(&mut self) {
        let close = OPERATIONS.with(|s| {
            let mut s = s.borrow_mut();
            s.depth -= 1;
            if s.depth == 0 {
                std::mem::take(&mut s.close)
            } else {
                Vec::new()
            }
        });
        // Never retain a TLS borrow while cleanup can call another runtime.
        for close in close {
            close();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    #[test]
    fn operation_guard_is_not_send_or_sync() {
        struct Probe<T>(PhantomData<T>);
        trait Fallback {
            fn is_send(&self) -> bool {
                false
            }
            fn is_sync(&self) -> bool {
                false
            }
        }
        impl<T> Fallback for &Probe<T> {}
        impl<T: Send> Probe<T> {
            fn is_send(&self) -> bool {
                true
            }
        }
        impl<T: Sync> Probe<T> {
            fn is_sync(&self) -> bool {
                true
            }
        }

        let send_probe = &Probe::<usize>(PhantomData);
        assert!(send_probe.is_send());
        assert!(send_probe.is_sync());

        let op_probe = &Probe::<Operation>(PhantomData);
        assert!(!op_probe.is_send());
        assert!(!op_probe.is_sync());
    }

    #[test]
    fn nested_guards_drain_only_when_outer_exits_including_unwind() {
        let log: Arc<Mutex<Vec<&'static str>>> = Arc::new(Mutex::new(Vec::new()));
        let push = |label: &'static str| {
            let log = log.clone();
            move || log.lock().unwrap().push(label)
        };

        // Outside any active guard, callbacks execute immediately.
        Operation::after(push("immediate"));
        assert_eq!(*log.lock().unwrap(), vec!["immediate"]);
        log.lock().unwrap().clear();

        // Nested guards defer cleanup until the outermost guard drops, including across
        // an inner panic caught inside the outer scope.
        {
            let _outer = Operation::enter();
            Operation::after(push("outer-1"));
            {
                let _inner = Operation::enter();
                Operation::after(push("inner-1"));
            }
            assert!(
                log.lock().unwrap().is_empty(),
                "inner exit must not drain outer queue"
            );

            let inner_unwind = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let _inner_panic = Operation::enter();
                Operation::after(push("inner-panic"));
                panic!("inner failure");
            }));
            assert!(inner_unwind.is_err());
            assert!(
                log.lock().unwrap().is_empty(),
                "inner unwind must not drain while outer guard is active"
            );

            let nested_log = log.clone();
            Operation::after(move || {
                nested_log.lock().unwrap().push("reentrant-start");
                let _reentered = Operation::enter();
                let nested_log_inner = nested_log.clone();
                Operation::after(move || nested_log_inner.lock().unwrap().push("reentrant-end"));
            });
        }
        assert_eq!(
            *log.lock().unwrap(),
            vec![
                "outer-1",
                "inner-1",
                "inner-panic",
                "reentrant-start",
                "reentrant-end",
            ]
        );
        log.lock().unwrap().clear();

        // Unwinding past the outermost guard drains the queue and resets depth to zero.
        let outer_unwind = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _outer = Operation::enter();
            Operation::after(push("unwind-outer"));
            let _inner = Operation::enter();
            Operation::after(push("unwind-inner"));
            panic!("outer failure");
        }));
        assert!(outer_unwind.is_err());
        assert_eq!(*log.lock().unwrap(), vec!["unwind-outer", "unwind-inner"]);
        log.lock().unwrap().clear();

        Operation::after(push("after-unwind"));
        assert_eq!(*log.lock().unwrap(), vec!["after-unwind"]);
    }
}
