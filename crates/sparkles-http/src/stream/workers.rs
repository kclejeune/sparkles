//! Synchronous result writers can pause inside a single term. Keep their
//! stacks off Tokio's general blocking pool and lend the execution slot back
//! for the entire wait on the receiver. The request's rate-limit permits
//! continue to cover the lifetime of the transfer.
use std::sync::LazyLock;
use tokio::runtime::{Builder, Handle, Runtime};
use tokio::sync::{Semaphore, SemaphorePermit};

static STACKS: LazyLock<Runtime> = LazyLock::new(|| {
    Builder::new_current_thread()
        .thread_name("response-writer")
        .thread_stack_size(sparkles_runtime::THREAD_STACK)
        .max_blocking_threads(128)
        .build()
        .expect("response writer pool")
});

static ACTIVE: Semaphore = Semaphore::const_new(64);

thread_local! {
    static SLOT: std::cell::RefCell<Option<SemaphorePermit<'static>>> = const { std::cell::RefCell::new(None) };
}

fn acquire() -> SemaphorePermit<'static> {
    ACTIVE.try_acquire().unwrap_or_else(|_| {
        Handle::current()
            .block_on(ACTIVE.acquire())
            .expect("open writer semaphore")
    })
}

pub(super) fn spawn(f: impl FnOnce() + Send + 'static) {
    let runtime = Handle::current();
    STACKS.spawn_blocking(move || {
        let _entered = runtime.enter();
        struct Release;
        impl Drop for Release {
            fn drop(&mut self) {
                SLOT.take();
            }
        }
        let _release = Release;
        SLOT.set(Some(acquire()));
        f();
    });
}

pub(super) fn release() {
    SLOT.take();
}

pub(super) fn stalled<T>(wait: impl FnOnce() -> T) -> T {
    let owned = SLOT.take().is_some();
    let result = wait();
    if owned {
        SLOT.set(Some(acquire()));
    }
    result
}
