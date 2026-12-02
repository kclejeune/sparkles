//! Thread-local deferred cleanup scope for incremental view runtime operations.
//!
//! Kept in `sparkles-core` so both `sparkles-core` (`terms`, `viewsvc`) and
//! `sparkles-incremental` (`runtime::worker`) share one thread-local queue without a
//! dependency cycle.

use sparkles_budget::MemoryLease;
use std::cell::RefCell;
use std::mem::ManuallyDrop;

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
pub struct Operation;

impl Operation {
    pub fn enter() -> Self {
        OPERATIONS.with(|s| s.borrow_mut().depth += 1);
        Operation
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
