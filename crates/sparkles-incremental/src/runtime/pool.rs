//! The lazy default pool is shared across datasets. A server with a specific
//! thread count passes the same handle to each runtime through RuntimeOptions.
use super::*;
use std::{cell::Cell as Local, num::NonZeroUsize, sync::OnceLock};

#[derive(Clone, Debug)]
pub struct ViewPool {
    threads: NonZeroUsize,
    pool: Arc<OnceLock<Option<rayon::ThreadPool>>>,
}

impl Default for ViewPool {
    fn default() -> Self {
        static DEFAULT: OnceLock<ViewPool> = OnceLock::new();
        DEFAULT
            .get_or_init(|| {
                Self::new(std::thread::available_parallelism().unwrap_or(NonZeroUsize::MIN))
            })
            .clone()
    }
}

impl ViewPool {
    pub fn new(threads: NonZeroUsize) -> Self {
        Self {
            threads,
            pool: Arc::default(),
        }
    }

    pub(super) fn get(&self) -> Option<&rayon::ThreadPool> {
        self.pool
            .get_or_init(|| {
                rayon::ThreadPoolBuilder::new()
                    .num_threads(self.threads.get())
                    .thread_name(|i| format!("sparkles-view-pass-{i}"))
                    .start_handler(|_| sparkles_core::threads::started())
                    .build()
                    .map_err(|e| tracing::warn!("running view passes serially: {e}"))
                    .ok()
            })
            .as_ref()
    }
}

thread_local! {
    static ACTIVE: Local<*const Runtime> = const { Local::new(std::ptr::null()) };
}

impl Runtime {
    // A release callback may synchronously close the dataset. The coordinator
    // holds the worker gate until every child returns, so defer that close too.
    pub(super) fn on_pass_thread(&self) -> bool {
        std::ptr::eq(ACTIVE.get(), self)
    }

    pub(super) fn in_pass<T>(&self, run: impl FnOnce() -> T) -> T {
        struct Restore(*const Runtime);
        impl Drop for Restore {
            fn drop(&mut self) {
                ACTIVE.set(self.0);
            }
        }
        let _restore = Restore(ACTIVE.replace(self));
        let _operation = Operation::enter();
        run()
    }
}
