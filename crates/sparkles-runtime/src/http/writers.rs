//! Persistent HTTP writes wait for disk fences independently of query workers.
//! Only running jobs take a blocking stack. Waiting requests stay cancellable.
use super::{ApiResult, AppState, Dataset, Error, blocking, errors::request_job, internal_error};
use parking_lot::Mutex;
use sparkles::guard::WriteOptions;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::runtime::{Builder, Handle, Runtime};
use tokio::sync::Semaphore;

// X09 A6 admits 32 concurrent HTTP writes to one group. Each waiting on a
// fence needs its own stack. Tokio starts them on demand and retires idle ones.
const WRITERS: usize = 32;

pub(crate) struct Pool {
    slots: Arc<Semaphore>,
    runtime: Mutex<Option<Runtime>>,
}

impl Default for Pool {
    fn default() -> Self {
        Self {
            slots: Arc::new(Semaphore::new(WRITERS)),
            runtime: Mutex::new(None),
        }
    }
}

impl Pool {
    fn handle(&self) -> ApiResult<Handle> {
        let mut runtime = self.runtime.lock();
        if self.slots.is_closed() {
            return Err(Error::Cancelled.into());
        }
        if let Some(rt) = &*runtime {
            return Ok(rt.handle().clone());
        }
        let rt = Builder::new_current_thread()
            .thread_name("http-update")
            .thread_stack_size(crate::THREAD_STACK)
            .on_thread_start(crate::cpus::thread_started)
            .max_blocking_threads(WRITERS)
            .build()
            .map_err(|e| internal_error(format_args!("starting write pool: {e}")))?;
        let handle = rt.handle().clone();
        *runtime = Some(rt);
        Ok(handle)
    }
}

impl Drop for Pool {
    fn drop(&mut self) {
        // An embedded router can release its last state inside an async task.
        if let Some(rt) = self.runtime.get_mut().take() {
            rt.shutdown_background();
        }
    }
}

pub struct WriteExecutor {
    pool: Option<Arc<Pool>>,
    deadline: Option<Instant>,
}

impl AppState {
    pub fn write_executor(&self, ds: &Dataset, opts: &WriteOptions) -> WriteExecutor {
        WriteExecutor {
            pool: (ds.store.is_persistent() && opts.dry_run.is_none())
                .then(|| self.writers.clone()),
            deadline: opts.deadline,
        }
    }

    /// Called outside the request runtime, after dropping outstanding handlers
    /// has signalled their cancellation. Allow a fence already in progress to finish.
    pub fn shutdown_writers(&self, wait: Duration) {
        self.writers.slots.close();
        let runtime = self.writers.runtime.lock().take();
        if let Some(rt) = runtime {
            rt.shutdown_timeout(wait);
        }
    }
}

impl WriteExecutor {
    pub async fn run<T: Send + 'static>(
        self,
        f: impl FnOnce() -> ApiResult<T> + Send + 'static,
    ) -> ApiResult<T> {
        let Some(pool) = self.pool else {
            return blocking(f).await;
        };
        let acquire = pool.slots.clone().acquire_owned();
        let slot = match self.deadline {
            Some(end) => tokio::time::timeout_at(end.into(), acquire)
                .await
                .map_err(|_| Error::Timeout)?,
            None => acquire.await,
        }
        .map_err(|_| Error::Cancelled)?;
        let job = request_job(crate::reload::pin(f));
        let caller = Handle::current();
        pool.handle()?
            .spawn_blocking(move || {
                let _slot = slot;
                // Nested async work (including SERVICE) uses the server's I/O driver.
                let _entered = caller.enter();
                if self.deadline.is_some_and(|end| end <= Instant::now()) {
                    return Err(Error::Timeout.into());
                }
                // After dispatch the engine owns the commit boundary. Never report
                // an early timeout while a durable publication can still succeed.
                job()
            })
            .await
            .map_err(|e| internal_error(format_args!("a write task failed: {e}")))?
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::StatusCode;

    fn executor(pool: &Arc<Pool>, deadline: Option<Instant>) -> WriteExecutor {
        WriteExecutor {
            pool: Some(pool.clone()),
            deadline,
        }
    }

    #[test]
    fn writes_bypass_busy_readers_and_survive_a_job_panic() {
        let rt = Builder::new_current_thread()
            .enable_all()
            .max_blocking_threads(1)
            .build()
            .unwrap();
        let pool = Arc::new(Pool::default());
        rt.block_on(async {
            let (release, reader) = std::sync::mpsc::channel();
            let (started, ready) = tokio::sync::oneshot::channel();
            let busy = tokio::task::spawn_blocking(move || {
                started.send(()).unwrap();
                reader.recv_timeout(Duration::from_secs(5)).unwrap();
            });
            ready.await.unwrap();
            let id = Handle::current().id();
            let job = executor(&pool, None).run(move || {
                assert_eq!(Handle::current().id(), id);
                assert_eq!(std::thread::current().name(), Some("http-update"));
                Ok(())
            });
            tokio::time::timeout(Duration::from_secs(3), job)
                .await
                .unwrap()
                .unwrap_or_else(|e| panic!("{}", e.message()));
            release.send(()).unwrap();
            busy.await.unwrap();
            let error = executor(&pool, None)
                .run::<()>(|| panic!("test panic"))
                .await
                .unwrap_err();
            assert_eq!(error.status(), StatusCode::INTERNAL_SERVER_ERROR);
            executor(&pool, None)
                .run(|| Ok(()))
                .await
                .unwrap_or_else(|e| panic!("{}", e.message()));
        });
    }

    #[tokio::test]
    async fn expired_and_dropped_waiters_never_start() {
        let pool = Arc::new(Pool::default());
        let slots = pool.slots.acquire_many(WRITERS as u32).await.unwrap();
        let job = || -> ApiResult<()> { panic!("dispatched cancelled job") };
        let error = executor(&pool, Some(Instant::now()))
            .run(job)
            .await
            .unwrap_err();
        assert_eq!(error.status(), StatusCode::REQUEST_TIMEOUT);
        let waiting = executor(&pool, None).run(job);
        tokio::select! {
            biased;
            _ = waiting => panic!("no slot available"),
            _ = tokio::task::yield_now() => {}
        }
        drop(slots);
        assert!(pool.runtime.lock().is_none());
        assert_eq!(pool.slots.available_permits(), WRITERS);
        pool.slots.close();
        let error = executor(&pool, None).run(job).await.unwrap_err();
        assert_eq!(error.status(), StatusCode::SERVICE_UNAVAILABLE);
    }
}
