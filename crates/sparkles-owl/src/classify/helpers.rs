//! The threads that run the helpers of a saturation on several threads (roadmap item 819).
//!
//! A saturation used to start its helpers with [`std::thread::scope`], so that each
//! saturation created and joined its own threads. Starting seven threads takes the first
//! worker about 0.1 ms on a warm process, which is a sixth of the saturation of a small
//! ontology. The helpers now run on threads that the process keeps between saturations.
//! A thread that has had no work for [`IDLE`] ends, so a process that stops classifying
//! holds no thread for long, and a waiting thread sleeps on a condition variable and uses
//! no processor time.
//!
//! [`scope`] has the contract of [`std::thread::scope`]. Every helper that a scope starts
//! has ended, and the closure it ran has been dropped, before the scope returns or
//! unwinds, so a helper may borrow what the caller holds. Each helper gets a thread of
//! its own, taken from those that wait or started for it, so a helper never waits for
//! another to end. A panic of the caller's closure passes on once the helpers have ended,
//! and a panic of a helper makes the scope panic, as `std::thread::scope` does.

use parking_lot::{Condvar, Mutex};
use std::collections::VecDeque;
use std::marker::PhantomData;
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::sync::Arc;
use std::time::Duration;

/// How long a kept thread waits for work before it ends. A process that classifies
/// again within this time finds its threads, and one that does not keeps none of them.
pub(super) const IDLE: Duration = Duration::from_millis(if cfg!(test) { 200 } else { 2000 });

type Task = Box<dyn FnOnce() + Send + 'static>;

/// What a scope still waits for.
struct Latch {
    state: Mutex<LatchState>,
    ended: Condvar,
}

struct LatchState {
    /// the helpers that have not ended
    left: usize,
    /// whether a helper panicked
    panicked: bool,
}

impl Latch {
    fn wait(&self) -> bool {
        let mut s = self.state.lock();
        while s.left > 0 {
            self.ended.wait(&mut s);
        }
        s.panicked
    }
}

/// A helper's closure with the latch of its scope. The latch counts the helper as ended
/// only once the closure has run or been dropped, so that nothing the closure borrows is
/// touched after the scope stops waiting. A job that no thread runs, such as one whose
/// thread failed to start, still releases its scope when it is dropped.
struct Job {
    task: Option<Task>,
    latch: Arc<Latch>,
}

impl Job {
    fn run(mut self) {
        if let Some(task) = self.task.take()
            && catch_unwind(AssertUnwindSafe(task)).is_err()
        {
            self.latch.state.lock().panicked = true;
        }
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        drop(self.task.take());
        let mut s = self.latch.state.lock();
        s.left -= 1;
        if s.left == 0 {
            self.latch.ended.notify_all();
        }
    }
}

/// Threads kept between scopes.
pub(super) struct Pool {
    state: Mutex<PoolState>,
    work: Condvar,
}

#[derive(Default)]
struct PoolState {
    /// jobs given to waiting threads that have not taken them
    jobs: VecDeque<Job>,
    /// the threads that wait for a job
    idle: usize,
    /// the threads that run or wait
    threads: usize,
}

impl Pool {
    pub(super) fn new() -> Arc<Pool> {
        Arc::new(Pool {
            state: Mutex::new(PoolState::default()),
            work: Condvar::new(),
        })
    }

    /// The threads that run a job or wait for one.
    #[cfg(test)]
    pub(super) fn threads(&self) -> usize {
        self.state.lock().threads
    }

    /// Gives `job` to a waiting thread that no other job has claimed, or to a new one.
    fn submit(self: &Arc<Self>, job: Job) {
        let mut s = self.state.lock();
        if s.idle > s.jobs.len() {
            s.jobs.push_back(job);
            drop(s);
            self.work.notify_one();
            return;
        }
        s.threads += 1;
        drop(s);
        let pool = Arc::clone(self);
        let spawned = std::thread::Builder::new()
            .name("sparkles-owl-helper".into())
            .spawn(move || pool.serve(job));
        if let Err(e) = spawned {
            // the job went with the closure, which released its scope
            self.state.lock().threads -= 1;
            panic!("failed to spawn thread: {e:?}");
        }
    }

    /// A kept thread: it runs `first`, then the jobs given to it, until it has waited
    /// [`IDLE`] for one.
    fn serve(&self, first: Job) {
        first.run();
        loop {
            let job = {
                let mut s = self.state.lock();
                loop {
                    if let Some(j) = s.jobs.pop_front() {
                        break j;
                    }
                    s.idle += 1;
                    let timed_out = self.work.wait_for(&mut s, IDLE).timed_out();
                    s.idle -= 1;
                    if timed_out && s.jobs.is_empty() {
                        s.threads -= 1;
                        return;
                    }
                }
            };
            job.run();
        }
    }
}

/// The pool of the process. A forked child holds a copy of the parent's state but none of
/// its threads, so a pool belongs to the process that made it.
fn pool() -> Arc<Pool> {
    static POOL: Mutex<Option<(u32, Arc<Pool>)>> = Mutex::new(None);
    let pid = std::process::id();
    let mut p = POOL.lock();
    match &*p {
        Some((at, pool)) if *at == pid => Arc::clone(pool),
        _ => {
            let pool = Pool::new();
            *p = Some((pid, Arc::clone(&pool)));
            pool
        }
    }
}

/// The helpers of one [`scope`].
pub(super) struct Scope<'scope, 'env: 'scope> {
    pool: Arc<Pool>,
    latch: Arc<Latch>,
    scope: PhantomData<&'scope mut &'scope ()>,
    env: PhantomData<&'env mut &'env ()>,
}

impl<'scope> Scope<'scope, '_> {
    /// Runs `f` on a kept thread. The scope waits for it before it returns.
    pub(super) fn spawn<F>(&'scope self, f: F)
    where
        F: FnOnce() + Send + 'scope,
    {
        self.latch.state.lock().left += 1;
        let task: Box<dyn FnOnce() + Send + 'scope> = Box::new(f);
        // SAFETY: the types differ only in the lifetime. `scope_in` does not return or
        // unwind until the latch counts every job of the scope as ended, and a job counts
        // as ended only after its task has run or been dropped, so the task does not
        // outlive the borrows of 'scope.
        let task: Task =
            unsafe { std::mem::transmute::<Box<dyn FnOnce() + Send + 'scope>, Task>(task) };
        self.pool.submit(Job {
            task: Some(task),
            latch: Arc::clone(&self.latch),
        });
    }
}

/// [`std::thread::scope`] on the threads of the process's pool.
pub(super) fn scope<'env, F, T>(f: F) -> T
where
    F: for<'scope> FnOnce(&'scope Scope<'scope, 'env>) -> T,
{
    scope_in(pool(), f)
}

/// [`scope`] on the threads of `pool`.
pub(super) fn scope_in<'env, F, T>(pool: Arc<Pool>, f: F) -> T
where
    F: for<'scope> FnOnce(&'scope Scope<'scope, 'env>) -> T,
{
    let s = Scope {
        pool,
        latch: Arc::new(Latch {
            state: Mutex::new(LatchState {
                left: 0,
                panicked: false,
            }),
            ended: Condvar::new(),
        }),
        scope: PhantomData,
        env: PhantomData,
    };
    let out = catch_unwind(AssertUnwindSafe(|| f(&s)));
    let panicked = s.latch.wait();
    match out {
        Err(e) => resume_unwind(e),
        Ok(_) if panicked => panic!("a scoped thread panicked"),
        Ok(v) => v,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Barrier;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Instant;

    /// Waits until `pool` has `n` threads, for at most `limit`.
    fn wait_threads(pool: &Pool, n: usize, limit: Duration) -> usize {
        let until = Instant::now() + limit;
        loop {
            let t = pool.threads();
            if t == n || Instant::now() >= until {
                return t;
            }
            std::thread::yield_now();
        }
    }

    #[test]
    fn helpers_borrow_and_end_before_the_scope_returns() {
        let pool = Pool::new();
        let mut seen = vec![0usize; 8];
        let ran = AtomicUsize::new(0);
        scope_in(Arc::clone(&pool), |s| {
            for (i, slot) in seen.iter_mut().enumerate() {
                let ran = &ran;
                s.spawn(move || {
                    std::thread::sleep(Duration::from_millis(2));
                    *slot = i + 1;
                    ran.fetch_add(1, Ordering::SeqCst);
                });
            }
        });
        assert_eq!(ran.load(Ordering::SeqCst), 8);
        assert_eq!(seen, (1..=8).collect::<Vec<_>>());
    }

    /// Every helper of a scope runs at once: eight helpers that each wait for the others
    /// would never end if one waited for another's thread.
    #[test]
    fn each_helper_has_a_thread_of_its_own() {
        let pool = Pool::new();
        for _ in 0..3 {
            let b = Barrier::new(8);
            scope_in(Arc::clone(&pool), |s| {
                for _ in 0..8 {
                    s.spawn(|| {
                        b.wait();
                    });
                }
            });
        }
        assert!(pool.threads() >= 8);
    }

    #[test]
    fn a_later_scope_reuses_the_waiting_threads() {
        let pool = Pool::new();
        // four helpers that wait for each other run on four threads at once
        let run = || {
            let b = Barrier::new(4);
            let ids = Mutex::new(Vec::new());
            scope_in(Arc::clone(&pool), |s| {
                for _ in 0..4 {
                    s.spawn(|| {
                        b.wait();
                        ids.lock().push(std::thread::current().id());
                    });
                }
            });
            ids.into_inner()
        };
        let first = run();
        assert_eq!(pool.threads(), 4);
        // the four threads wait once they have run their jobs
        let until = Instant::now() + Duration::from_secs(5);
        while pool.state.lock().idle < 4 && Instant::now() < until {
            std::thread::yield_now();
        }
        assert_eq!(pool.state.lock().idle, 4);
        let second = run();
        assert!(
            second.iter().all(|t| first.contains(t)),
            "the second scope ran on the first scope's threads: {first:?} {second:?}"
        );
        assert_eq!(pool.threads(), 4);
    }

    /// A thread with no work ends after [`IDLE`], so the pool keeps no thread for long.
    #[test]
    fn waiting_threads_end_after_the_idle_time() {
        let pool = Pool::new();
        scope_in(Arc::clone(&pool), |s| {
            for _ in 0..6 {
                s.spawn(|| ());
            }
        });
        assert!(pool.threads() <= 6);
        assert_eq!(wait_threads(&pool, 0, IDLE * 20), 0);
        // and a scope after that starts threads again
        let ran = AtomicUsize::new(0);
        scope_in(Arc::clone(&pool), |s| {
            for _ in 0..3 {
                s.spawn(|| {
                    ran.fetch_add(1, Ordering::SeqCst);
                });
            }
        });
        assert_eq!(ran.load(Ordering::SeqCst), 3);
        assert_eq!(wait_threads(&pool, 0, IDLE * 20), 0);
    }

    #[test]
    fn a_helper_panic_waits_for_the_others_and_passes_on() {
        let pool = Pool::new();
        let ended = AtomicUsize::new(0);
        let caught = catch_unwind(AssertUnwindSafe(|| {
            scope_in(Arc::clone(&pool), |s| {
                s.spawn(|| panic!("helper"));
                for _ in 0..3 {
                    s.spawn(|| {
                        std::thread::sleep(Duration::from_millis(20));
                        ended.fetch_add(1, Ordering::SeqCst);
                    });
                }
            })
        }));
        let e = caught.expect_err("the scope panics");
        assert_eq!(e.downcast_ref::<&str>(), Some(&"a scoped thread panicked"));
        assert_eq!(ended.load(Ordering::SeqCst), 3);
        // the thread that panicked is kept and still runs jobs
        let ran = AtomicUsize::new(0);
        scope_in(Arc::clone(&pool), |s| {
            for _ in 0..4 {
                s.spawn(|| {
                    ran.fetch_add(1, Ordering::SeqCst);
                });
            }
        });
        assert_eq!(ran.load(Ordering::SeqCst), 4);
    }

    #[test]
    fn a_caller_panic_keeps_its_payload_and_waits_for_the_helpers() {
        let pool = Pool::new();
        let ended = AtomicUsize::new(0);
        let caught = catch_unwind(AssertUnwindSafe(|| {
            scope_in(Arc::clone(&pool), |s| {
                for _ in 0..3 {
                    s.spawn(|| {
                        std::thread::sleep(Duration::from_millis(20));
                        ended.fetch_add(1, Ordering::SeqCst);
                    });
                }
                std::panic::panic_any(17u32);
            })
        }));
        assert_eq!(caught.expect_err("caller").downcast_ref::<u32>(), Some(&17));
        assert_eq!(ended.load(Ordering::SeqCst), 3);
    }

    /// Scopes on many threads at once share the pool, and each gets all of its helpers.
    #[test]
    fn concurrent_scopes_share_the_pool() {
        let pool = Pool::new();
        let total = AtomicUsize::new(0);
        std::thread::scope(|outer| {
            for _ in 0..6 {
                let pool = Arc::clone(&pool);
                let total = &total;
                outer.spawn(move || {
                    for _ in 0..20 {
                        let b = Barrier::new(4);
                        scope_in(Arc::clone(&pool), |s| {
                            for _ in 0..4 {
                                s.spawn(|| {
                                    b.wait();
                                    total.fetch_add(1, Ordering::SeqCst);
                                });
                            }
                        });
                    }
                });
            }
        });
        assert_eq!(total.load(Ordering::SeqCst), 6 * 20 * 4);
        // a thread that has ended its job but not yet come back to wait counts as busy,
        // so the pool may hold more threads than the scopes ever ran at once
        assert_eq!(wait_threads(&pool, 0, IDLE * 20), 0);
    }

    /// A helper may start a scope of its own.
    #[test]
    fn a_helper_can_open_a_scope() {
        let pool = Pool::new();
        let ran = AtomicUsize::new(0);
        scope_in(Arc::clone(&pool), |s| {
            for _ in 0..2 {
                let pool = Arc::clone(&pool);
                let ran = &ran;
                s.spawn(move || {
                    scope_in(pool, |inner| {
                        for _ in 0..2 {
                            inner.spawn(|| {
                                ran.fetch_add(1, Ordering::SeqCst);
                            });
                        }
                    })
                });
            }
        });
        assert_eq!(ran.load(Ordering::SeqCst), 4);
    }

    #[test]
    fn the_process_pool_is_one_per_process() {
        assert!(Arc::ptr_eq(&pool(), &pool()));
    }
}
