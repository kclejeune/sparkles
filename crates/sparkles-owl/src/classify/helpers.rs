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
//! and a panic of a helper makes the scope panic, as `std::thread::scope` does. A kept
//! thread whose helper panicked goes on to run later helpers.
//!
//! Three cases end the process. A panic payload of a helper whose drop panics aborts, as
//! it does with `std::thread::scope`, and so does a failure to allocate. A scope whose
//! wait for its helpers fails aborts too, since a helper may still borrow what the
//! caller holds and the caller's frame must not unwind under it.
//!
//! A child forked from a process with a single thread has none of the pool's threads, and
//! the pool's check of the process id gives it a pool of its own. A process that has
//! classified on several threads keeps the pool's threads for up to [`IDLE`] after their
//! last work, and a child forked from a process with threads may call only
//! async-signal-safe functions until it calls `exec`, as POSIX requires, so such a child
//! does not classify. A child forked while another thread held the lock of the process's
//! pool could not take it at all.

use parking_lot::{Condvar, Mutex};
use std::collections::VecDeque;
use std::marker::PhantomData;
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// How long a kept thread of the process's pool waits for work before it ends, counted
/// from the end of its last job. A process that classifies again within this time finds
/// its threads, and one that does not keeps none of them.
const IDLE: Duration = Duration::from_secs(2);

type Task = Box<dyn FnOnce() + Send + 'static>;

#[cfg(test)]
thread_local! {
    /// Makes the next wait of a scope that this thread opens panic, as a failed park
    /// would, so that a test sees the scope abort.
    static FAIL_WAIT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// The pool that [`scope`] uses on this thread in place of the process's, so that a
    /// test knows which threads wait.
    pub(super) static POOL_IN: std::cell::RefCell<Option<Arc<Pool>>> = const { std::cell::RefCell::new(None) };
}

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
    fn new() -> Self {
        Latch {
            state: Mutex::new(LatchState {
                left: 0,
                panicked: false,
            }),
            ended: Condvar::new(),
        }
    }

    /// Waits until every helper of the scope has ended, and tells whether one panicked.
    /// It does not panic outside tests, and [`scope_in`] aborts if it does.
    fn wait(&self) -> bool {
        #[cfg(test)]
        if FAIL_WAIT.get() {
            panic!("injected failure of a scope's wait");
        }
        let mut s = self.state.lock();
        while s.left > 0 {
            self.ended.wait(&mut s);
        }
        s.panicked
    }

    /// Counts a helper as ended, the last thing a job does with its scope.
    fn end(&self) {
        let mut s = self.state.lock();
        s.left -= 1;
        if s.left == 0 {
            self.ended.notify_all();
        }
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
    /// Counts the helper in its scope. Every count that this adds is taken off by the
    /// drop of the job it returns.
    fn new(task: Task, latch: &Arc<Latch>) -> Job {
        latch.state.lock().left += 1;
        Job {
            task: Some(task),
            latch: Arc::clone(latch),
        }
    }

    fn run(mut self) {
        let Some(task) = self.task.take() else {
            return;
        };
        // the call consumes the closure, so its drop runs inside the catch as well
        if let Err(payload) = catch_unwind(AssertUnwindSafe(task)) {
            self.latch.state.lock().panicked = true;
            // `std::thread::scope` aborts when a payload panics on its drop, and so does
            // this, rather than unwind a kept thread outside any catch. The binding holds
            // the second payload, so that the abort comes before its drop could run.
            if let Err(_second) = catch_unwind(AssertUnwindSafe(move || drop(payload))) {
                std::process::abort();
            }
        }
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        /// Ends the helper also when the drop of a closure that never ran panics.
        struct End<'a>(&'a Latch);
        impl Drop for End<'_> {
            fn drop(&mut self) {
                self.0.end();
            }
        }
        let _end = End(&self.latch);
        drop(self.task.take());
    }
}

/// How [`Scope::spawn`] found a thread for its helper.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Start {
    /// it woke a kept thread that waited for work
    Woke,
    /// it started a new thread
    Spawned,
}

/// Threads kept between scopes.
pub(super) struct Pool {
    state: Mutex<PoolState>,
    work: Condvar,
    /// how long a thread waits for work before it ends
    idle: Duration,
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
    /// A pool whose threads end after waiting `idle` for work.
    pub(super) fn with_idle(idle: Duration) -> Arc<Pool> {
        Arc::new(Pool {
            state: Mutex::new(PoolState::default()),
            work: Condvar::new(),
            idle,
        })
    }

    /// The threads that run a job or wait for one.
    #[cfg(test)]
    pub(super) fn threads(&self) -> usize {
        self.state.lock().threads
    }

    /// The threads that wait for a job and that no job has claimed. A thread that has run
    /// its job and not yet come back to wait counts as busy.
    #[cfg(test)]
    fn waiting(&self) -> usize {
        let s = self.state.lock();
        s.idle.saturating_sub(s.jobs.len())
    }

    /// Gives `job` to a waiting thread that no other job has claimed, or to a new one.
    fn submit(self: &Arc<Self>, job: Job) -> Start {
        let mut s = self.state.lock();
        if s.idle > s.jobs.len() {
            s.jobs.push_back(job);
            drop(s);
            self.work.notify_one();
            return Start::Woke;
        }
        s.threads += 1;
        drop(s);
        /// Takes the thread off the count unless it started, also when the drop of a job
        /// that failed to start panics.
        struct Unstarted<'a>(&'a Pool);
        impl Drop for Unstarted<'_> {
            fn drop(&mut self) {
                self.0.state.lock().threads -= 1;
            }
        }
        let unstarted = Unstarted(self);
        let pool = Arc::clone(self);
        let spawned = std::thread::Builder::new()
            .name("sparkles-owl-helper".into())
            .spawn(move || pool.serve(job));
        match spawned {
            Ok(_) => {
                std::mem::forget(unstarted);
                Start::Spawned
            }
            Err(e) => {
                // the job went with the closure, which released its scope
                drop(unstarted);
                panic!("failed to spawn thread: {e:?}");
            }
        }
    }

    /// Gives `jobs` to waiting threads that no other job has claimed, all of them or none.
    /// It runs `claim` once the threads are claimed and before any of the jobs can run,
    /// and it tells whether it gave the jobs. It drops refused jobs, and those of a claim
    /// that panics, without the pool's lock, since the drop of a closure may run any code.
    fn submit_woken(&self, jobs: Vec<Job>, claim: impl FnOnce()) -> bool {
        let n = jobs.len();
        // declared after `jobs`, so that every early exit releases the lock first
        let mut s = self.state.lock();
        if s.idle.saturating_sub(s.jobs.len()) < n {
            return false;
        }
        claim();
        s.jobs.extend(jobs);
        drop(s);
        for _ in 0..n {
            self.work.notify_one();
        }
        true
    }

    /// A kept thread: it runs `first`, then the jobs given to it, until the pool's idle
    /// time has passed since the end of its last job. A wake that finds no job, because a
    /// thread that came back from its job took it first, keeps that deadline. A job is
    /// queued only while more threads wait than jobs are queued, and a thread ends only
    /// when it timed out with no job queued, so every queued job has a thread that takes
    /// it.
    fn serve(&self, first: Job) {
        first.run();
        loop {
            let job = {
                let until = Instant::now() + self.idle;
                let mut s = self.state.lock();
                loop {
                    if let Some(j) = s.jobs.pop_front() {
                        break j;
                    }
                    s.idle += 1;
                    let timed_out = self.work.wait_until(&mut s, until).timed_out();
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
            let pool = Pool::with_idle(IDLE);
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
    /// Runs `f` on a kept thread, and tells whether the thread waited for work or was
    /// started for it. The scope waits for `f` to end before it returns.
    pub(super) fn spawn<F>(&'scope self, f: F) -> Start
    where
        F: FnOnce() + Send + 'scope,
    {
        self.pool.submit(self.job(f))
    }

    /// Runs `n` helpers that `make` makes on kept threads that wait for work, all of them
    /// or none. It claims the threads under the pool's lock, so that another scope cannot
    /// take them between the count and the wake, and it runs `claim` once they are
    /// claimed and before any helper runs. It tells whether it ran the helpers, and when
    /// fewer threads wait it runs neither `claim` nor a helper and starts no thread.
    pub(super) fn spawn_woken<F>(
        &'scope self,
        n: usize,
        claim: impl FnOnce(),
        mut make: impl FnMut() -> F,
    ) -> bool
    where
        F: FnOnce() + Send + 'scope,
    {
        // Made before the lock, so that a panic in `make` leaves the pool as it was. The
        // jobs made by then drop, which takes them off the scope's count.
        let jobs: Vec<Job> = (0..n).map(|_| self.job(make())).collect();
        self.pool.submit_woken(jobs, claim)
    }

    /// Wraps a helper's closure in a job of this scope, which erases the closure's
    /// lifetime for the pool's threads. The scope waits until the job has dropped, so any
    /// use of the job is sound, and a job that is never dropped blocks the scope forever.
    fn job<F>(&self, f: F) -> Job
    where
        F: FnOnce() + Send + 'scope,
    {
        let task: Box<dyn FnOnce() + Send + 'scope> = Box::new(f);
        // SAFETY: the two types differ only in the lifetime of the closure, which may
        // borrow for 'scope, so the closure must not run or be dropped after 'scope ends.
        // It does not, because of these invariants.
        //
        // 1. A `Scope` exists only on the stack of `scope_in`, which lends `f` a
        //    `&'scope Scope` and never hands out the scope itself, so no caller can leak
        //    or move it. `scope_in` neither returns nor unwinds before `Latch::wait`
        //    returns, since it catches a panic of `f`, including one in the drop of what
        //    `f` captured, and aborts if `Latch::wait` unwinds.
        // 2. `Latch::wait` returns only once the latch's count is 0. The erased closure
        //    goes straight to `Job::new`, which adds 1 to the count and returns the job
        //    that owns that 1, with no step between them that can panic, and only
        //    `Job::drop` takes it off. No closure is erased outside a job.
        // 3. `Job::drop` takes the count off only after it has dropped the closure, and
        //    `Job::run` takes the closure out and consumes it under a catch before the
        //    job drops. A panic in the closure's drop still takes the count off, through
        //    the guard in `Job::drop`, once the closure is gone.
        // 4. Every job is dropped, whatever becomes of it. A queued job stays in the
        //    pool's queue, which a waiting thread empties and whose drop drops it. A job
        //    sent to a new thread is run there, or dropped with the thread's closure
        //    when the thread fails to start. A job that `spawn_woken` makes and the pool
        //    refuses drops there. No path forgets a job, and a forgotten one would keep
        //    its count, so that the scope would wait forever rather than return.
        // 5. After `Latch::end` takes the last count off, the job touches only the latch,
        //    which its own `Arc` keeps alive after the scope has returned.
        // 6. A helper may call `spawn` on the scope it runs in. It counts the new job
        //    while its own job still holds its count, so the count cannot reach 0 in
        //    between, and `'scope` keeps the scope's reference from outliving it.
        let task = unsafe { std::mem::transmute::<Box<dyn FnOnce() + Send + 'scope>, Task>(task) };
        Job::new(task, &self.latch)
    }

    /// The kept threads of the scope's pool that wait for work and that no helper has
    /// claimed, so that a spawn of that many helpers wakes them all.
    #[cfg(test)]
    pub(super) fn waiting(&self) -> usize {
        self.pool.waiting()
    }
}

/// [`std::thread::scope`] on the threads of the process's pool.
pub(super) fn scope<'env, F, T>(f: F) -> T
where
    F: for<'scope> FnOnce(&'scope Scope<'scope, 'env>) -> T,
{
    #[cfg(test)]
    if let Some(p) = POOL_IN.with(|p| p.borrow().clone()) {
        return scope_in(p, f);
    }
    scope_in(pool(), f)
}

/// [`scope`] on the threads of `pool`.
pub(super) fn scope_in<'env, F, T>(pool: Arc<Pool>, f: F) -> T
where
    F: for<'scope> FnOnce(&'scope Scope<'scope, 'env>) -> T,
{
    let s = Scope {
        pool,
        latch: Arc::new(Latch::new()),
        scope: PhantomData,
        env: PhantomData,
    };
    let out = catch_unwind(AssertUnwindSafe(|| f(&s)));
    /// Aborts if the wait unwinds, since the frame that holds what the helpers borrow
    /// must not unwind while one of them runs.
    struct AbortOnUnwind;
    impl Drop for AbortOnUnwind {
        fn drop(&mut self) {
            std::process::abort();
        }
    }
    let guard = AbortOnUnwind;
    let panicked = s.latch.wait();
    std::mem::forget(guard);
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

    /// An idle time that no test outlasts, so that a test's threads stay while it runs.
    const KEEP: Duration = Duration::from_secs(3600);
    /// An idle time short enough for a test to see its threads end.
    const BRIEF: Duration = Duration::from_millis(10);
    /// How long a test waits for what must happen soon. It bounds a failure, and no
    /// passing run comes near it.
    const PATIENCE: Duration = Duration::from_secs(120);

    /// Waits until `ready` holds, for at most [`PATIENCE`], and tells whether it held.
    fn eventually(ready: impl Fn() -> bool) -> bool {
        let until = Instant::now() + PATIENCE;
        while !ready() {
            if Instant::now() >= until {
                return false;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        true
    }

    #[test]
    fn helpers_borrow_and_end_before_the_scope_returns() {
        let pool = Pool::with_idle(KEEP);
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
        let pool = Pool::with_idle(KEEP);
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
        let pool = Pool::with_idle(KEEP);
        // four helpers that wait for each other run on four threads at once
        let run = || {
            let b = Barrier::new(4);
            let ids = Mutex::new(Vec::new());
            let (waiting, starts) = scope_in(Arc::clone(&pool), |s| {
                let waiting = s.waiting();
                let starts: Vec<Start> = (0..4)
                    .map(|_| {
                        s.spawn(|| {
                            b.wait();
                            ids.lock().push(std::thread::current().id());
                        })
                    })
                    .collect();
                (waiting, starts)
            });
            (ids.into_inner(), waiting, starts)
        };
        let (first, waiting, starts) = run();
        assert_eq!(waiting, 0);
        assert_eq!(starts, vec![Start::Spawned; 4]);
        assert_eq!(pool.threads(), 4);
        // the four threads wait once they have run their jobs
        assert!(eventually(|| pool.waiting() == 4));
        let (second, waiting, starts) = run();
        assert_eq!(waiting, 4);
        assert_eq!(starts, vec![Start::Woke; 4]);
        assert!(
            second.iter().all(|t| first.contains(t)),
            "the second scope ran on the first scope's threads: {first:?} {second:?}"
        );
        assert_eq!(pool.threads(), 4);
    }

    /// A thread with no work ends after the pool's idle time, so the pool keeps no thread
    /// for long.
    #[test]
    fn waiting_threads_end_after_the_idle_time() {
        let pool = Pool::with_idle(BRIEF);
        scope_in(Arc::clone(&pool), |s| {
            for _ in 0..6 {
                s.spawn(|| ());
            }
        });
        assert!(pool.threads() <= 6);
        assert!(eventually(|| pool.threads() == 0));
        assert_eq!(pool.waiting(), 0);
        // and a scope after that starts threads again, whose helpers wait for each other so
        // that none comes back to wait for work before the last has been spawned
        let ran = AtomicUsize::new(0);
        let b = Barrier::new(3);
        let starts: Vec<Start> = scope_in(Arc::clone(&pool), |s| {
            (0..3)
                .map(|_| {
                    s.spawn(|| {
                        b.wait();
                        ran.fetch_add(1, Ordering::SeqCst);
                    })
                })
                .collect()
        });
        assert_eq!(starts, vec![Start::Spawned; 3]);
        assert_eq!(ran.load(Ordering::SeqCst), 3);
        assert!(eventually(|| pool.threads() == 0));
    }

    #[test]
    fn a_helper_panic_waits_for_the_others_and_passes_on() {
        let pool = Pool::with_idle(KEEP);
        let ended = AtomicUsize::new(0);
        // the four helpers wait for each other, so that they run on four threads
        let b = Barrier::new(4);
        let caught = catch_unwind(AssertUnwindSafe(|| {
            scope_in(Arc::clone(&pool), |s| {
                s.spawn(|| {
                    b.wait();
                    panic!("helper")
                });
                for _ in 0..3 {
                    s.spawn(|| {
                        b.wait();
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
        assert!(eventually(|| pool.waiting() == 4));
        let ran = AtomicUsize::new(0);
        let starts: Vec<Start> = scope_in(Arc::clone(&pool), |s| {
            (0..4)
                .map(|_| {
                    s.spawn(|| {
                        ran.fetch_add(1, Ordering::SeqCst);
                    })
                })
                .collect()
        });
        assert_eq!(starts, vec![Start::Woke; 4]);
        assert_eq!(ran.load(Ordering::SeqCst), 4);
        assert_eq!(pool.threads(), 4);
    }

    #[test]
    fn a_caller_panic_keeps_its_payload_and_waits_for_the_helpers() {
        let pool = Pool::with_idle(KEEP);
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

    /// A job that no thread runs ends its helper when it drops, also when the drop of its
    /// closure panics, so that its scope does not wait for it forever.
    #[test]
    fn a_job_dropped_unrun_ends_its_helper_even_when_its_closure_panics_on_drop() {
        struct PanicOnDrop;
        impl Drop for PanicOnDrop {
            fn drop(&mut self) {
                panic!("drop");
            }
        }
        let latch = Arc::new(Latch::new());
        let quiet = Job::new(Box::new(|| ()), &latch);
        let loud = {
            let p = PanicOnDrop;
            Job::new(
                Box::new(move || {
                    let _p = &p;
                }),
                &latch,
            )
        };
        assert_eq!(latch.state.lock().left, 2);
        drop(quiet);
        assert_eq!(latch.state.lock().left, 1);
        assert!(catch_unwind(AssertUnwindSafe(move || drop(loud))).is_err());
        assert_eq!(latch.state.lock().left, 0);
        assert!(!latch.wait());
    }

    /// A helper whose closure panics in its drop after it ran makes the scope panic and
    /// leaves its thread usable, as a panic in the closure does.
    #[test]
    fn a_helper_whose_closure_panics_on_drop_makes_the_scope_panic() {
        struct PanicOnDrop;
        impl Drop for PanicOnDrop {
            fn drop(&mut self) {
                panic!("drop");
            }
        }
        let pool = Pool::with_idle(KEEP);
        let caught = catch_unwind(AssertUnwindSafe(|| {
            scope_in(Arc::clone(&pool), |s| {
                let p = PanicOnDrop;
                s.spawn(move || {
                    let _p = p;
                });
            })
        }));
        let e = caught.expect_err("the scope panics");
        assert_eq!(e.downcast_ref::<&str>(), Some(&"a scoped thread panicked"));
        assert!(eventually(|| pool.waiting() == 1));
        let ran = AtomicUsize::new(0);
        scope_in(Arc::clone(&pool), |s| {
            s.spawn(|| {
                ran.fetch_add(1, Ordering::SeqCst);
            })
        });
        assert_eq!(ran.load(Ordering::SeqCst), 1);
        assert_eq!(pool.threads(), 1);
    }

    /// Scopes on many threads at once share the pool, and each gets all of its helpers,
    /// also while the pool's threads end and start again between them.
    #[test]
    fn concurrent_scopes_share_the_pool() {
        for idle in [KEEP, BRIEF, Duration::ZERO] {
            let pool = Pool::with_idle(idle);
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
            assert_eq!(total.load(Ordering::SeqCst), 6 * 20 * 4, "idle {idle:?}");
            if idle != KEEP {
                assert!(eventually(|| pool.threads() == 0), "idle {idle:?}");
            }
        }
    }

    /// A helper may start a scope of its own, and a helper may add helpers to the scope
    /// it runs in.
    #[test]
    fn a_helper_can_open_a_scope_and_spawn_into_its_own() {
        let pool = Pool::with_idle(KEEP);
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
                    });
                    s.spawn(move || {
                        std::thread::sleep(Duration::from_millis(5));
                        ran.fetch_add(10, Ordering::SeqCst);
                    });
                });
            }
        });
        assert_eq!(ran.load(Ordering::SeqCst), 24);
    }

    /// The process has one pool, whose threads wait [`IDLE`] for work.
    #[test]
    fn the_process_pool_is_one_per_process() {
        assert!(Arc::ptr_eq(&pool(), &pool()));
        assert_eq!(pool().idle, IDLE);
    }

    /// A wake of helpers takes all the threads it needs or none, so that a scope that
    /// finds too few waiting threads starts none, claims nothing and leaves the pool as
    /// it was.
    #[test]
    fn a_wake_of_helpers_claims_all_its_threads_or_none() {
        let pool = Pool::with_idle(KEEP);
        // three threads that wait
        let b = Barrier::new(3);
        scope_in(Arc::clone(&pool), |s| {
            for _ in 0..3 {
                s.spawn(|| {
                    b.wait();
                });
            }
        });
        assert!(eventually(|| pool.waiting() == 3));
        let ran = &AtomicUsize::new(0);
        let first_claims = &AtomicUsize::new(0);
        let second_claims = &AtomicUsize::new(0);
        // the first scope's helpers hold the three threads at a gate while a second scope
        // asks for three more. The second scope opens the gate before it waits for its own
        // helpers and before anything is asserted, and the gate's guard opens it during an
        // unwind too, so that a wrong answer ends the test with a failed assertion rather
        // than leave helpers waiting, also when the second scope's jobs wrongly queue
        // behind the first scope's.
        let gate = &Gate::default();
        let (claimed, more, threads) = scope_in(Arc::clone(&pool), |s| {
            let open = gate.opener();
            let claimed = s.spawn_woken(
                3,
                || {
                    first_claims.fetch_add(1, Ordering::SeqCst);
                },
                move || {
                    move || {
                        gate.wait();
                        ran.fetch_add(1, Ordering::SeqCst);
                    }
                },
            );
            let (more, threads) = scope_in(Arc::clone(&pool), |inner| {
                let more = inner.spawn_woken(
                    3,
                    || {
                        second_claims.fetch_add(1, Ordering::SeqCst);
                    },
                    move || {
                        move || {
                            ran.fetch_add(100, Ordering::SeqCst);
                        }
                    },
                );
                let threads = pool.threads();
                drop(open);
                (more, threads)
            });
            (claimed, more, threads)
        });
        assert!(claimed);
        assert!(!more);
        assert_eq!(threads, 3);
        assert_eq!(first_claims.load(Ordering::SeqCst), 1);
        assert_eq!(second_claims.load(Ordering::SeqCst), 0);
        assert_eq!(ran.load(Ordering::SeqCst), 3);
        assert_eq!(pool.threads(), 3);
        // two waiting threads are too few for three helpers
        assert!(eventually(|| pool.waiting() == 3));
        let ran = &AtomicUsize::new(0);
        let gate = &Gate::default();
        let count = move || {
            move || {
                ran.fetch_add(1, Ordering::SeqCst);
            }
        };
        let (two, refused, accepted) = scope_in(Arc::clone(&pool), |s| {
            let open = gate.opener();
            s.spawn(move || gate.wait());
            let two = eventually(|| s.waiting() == 2);
            let refused = s.spawn_woken(3, || (), count);
            let accepted = s.spawn_woken(2, || (), count);
            drop(open);
            (two, refused, accepted)
        });
        assert!(two);
        assert!(!refused);
        assert!(accepted);
        assert_eq!(ran.load(Ordering::SeqCst), 2);
        assert_eq!(pool.threads(), 3);
    }

    /// Closures that a scope wraps in jobs and never runs are dropped before the scope
    /// returns, whether the pool refuses them, `make` panics part way or `claim` panics,
    /// and the scope neither waits for them forever nor leaves the pool changed.
    #[test]
    fn helpers_that_never_run_drop_before_the_scope_returns() {
        /// Counts its drop, which takes the pool's lock to show that nothing holds it.
        struct Counted<'a>(&'a AtomicUsize, &'a Pool);
        impl Drop for Counted<'_> {
            fn drop(&mut self) {
                let _ = self.1.threads();
                self.0.fetch_add(1, Ordering::SeqCst);
            }
        }
        let pool = Pool::with_idle(KEEP);
        let b = Barrier::new(2);
        scope_in(Arc::clone(&pool), |s| {
            for _ in 0..2 {
                s.spawn(|| {
                    b.wait();
                });
            }
        });
        assert!(eventually(|| pool.waiting() == 2));

        let ran = AtomicUsize::new(0);
        let dropped = AtomicUsize::new(0);
        let helper = || {
            let counted = Counted(&dropped, &pool);
            let ran = &ran;
            move || {
                let _counted = counted;
                ran.fetch_add(1, Ordering::SeqCst);
            }
        };

        // the pool refuses three helpers for two waiting threads
        let refused = scope_in(Arc::clone(&pool), |s| {
            !s.spawn_woken(3, || unreachable!("claimed"), helper)
        });
        assert!(refused);
        assert_eq!(dropped.load(Ordering::SeqCst), 3);

        // `make` panics after it made one helper
        let caught = catch_unwind(AssertUnwindSafe(|| {
            scope_in(Arc::clone(&pool), |s| {
                let mut made = 0;
                s.spawn_woken(
                    2,
                    || unreachable!("claimed"),
                    || {
                        made += 1;
                        assert!(made < 2, "make");
                        helper()
                    },
                )
            })
        }));
        assert!(caught.is_err());
        assert_eq!(dropped.load(Ordering::SeqCst), 4);

        // `claim` panics with both helpers made
        let caught = catch_unwind(AssertUnwindSafe(|| {
            scope_in(Arc::clone(&pool), |s| {
                s.spawn_woken(2, || panic!("claim"), helper)
            })
        }));
        assert!(caught.is_err());
        assert_eq!(dropped.load(Ordering::SeqCst), 6);
        assert_eq!(ran.load(Ordering::SeqCst), 0);

        // both threads still wait and take the next helpers
        assert_eq!(pool.waiting(), 2);
        assert!(scope_in(Arc::clone(&pool), |s| s.spawn_woken(
            2,
            || (),
            helper
        )));
        assert_eq!(ran.load(Ordering::SeqCst), 2);
        assert_eq!(dropped.load(Ordering::SeqCst), 8);
        assert_eq!(pool.threads(), 2);
    }

    /// A gate that helpers wait at until it opens. It opens when the guard that
    /// [`Gate::opener`] returns drops, also during an unwind.
    #[derive(Default)]
    struct Gate {
        open: Mutex<bool>,
        opened: Condvar,
    }

    impl Gate {
        fn wait(&self) {
            let mut open = self.open.lock();
            while !*open {
                self.opened.wait(&mut open);
            }
        }

        fn opener(&self) -> impl Drop + '_ {
            struct Opener<'a>(&'a Gate);
            impl Drop for Opener<'_> {
                fn drop(&mut self) {
                    *self.0.open.lock() = true;
                    self.0.opened.notify_all();
                }
            }
            Opener(self)
        }
    }

    /// Runs the test `name` of this binary again in a child process that takes the
    /// branch of the test that `SPARKLES_819_CHILD` names, and returns its status and
    /// what it wrote to stderr.
    #[cfg(unix)]
    fn in_child(name: &str) -> (std::process::ExitStatus, String) {
        let out = std::process::Command::new(std::env::current_exe().expect("the test binary"))
            .args([name, "--exact", "--nocapture", "--test-threads=1"])
            .env("SPARKLES_819_CHILD", name)
            .output()
            .expect("the child runs");
        (
            out.status,
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    }

    /// The signal of `abort` on Linux and macOS.
    #[cfg(unix)]
    const SIGABRT: i32 = 6;

    /// Whether this process is the child that [`in_child`] started for `name`.
    #[cfg(unix)]
    fn is_child(name: &str) -> bool {
        std::env::var("SPARKLES_819_CHILD").is_ok_and(|v| v == name)
    }

    /// A scope whose wait for its helpers fails aborts the process rather than unwind
    /// the frame whose values a running helper borrows.
    #[cfg(unix)]
    #[test]
    fn a_failed_wait_aborts_rather_than_unwind_under_a_helper() {
        use std::os::unix::process::ExitStatusExt;
        const NAME: &str =
            "classify::helpers::tests::a_failed_wait_aborts_rather_than_unwind_under_a_helper";
        if is_child(NAME) {
            use std::sync::mpsc::channel;
            let pool = Pool::with_idle(KEEP);
            let (ready, is_ready) = channel::<()>();
            // never sends, and outlives the scope, so that the helper stays outstanding
            // until the process ends
            let (release, released) = channel::<()>();
            let _ = catch_unwind(AssertUnwindSafe(|| {
                scope_in(pool, |s| {
                    // the helper owns what it holds, so that it touches nothing of the
                    // caller's whichever way the scope ends
                    let owned = String::from("what the helper holds");
                    s.spawn(move || {
                        ready.send(()).expect("the caller waits for the helper");
                        let _ = released.recv();
                        eprintln!("the helper ended with {}", owned.len());
                    });
                    is_ready.recv().expect("the helper runs");
                    FAIL_WAIT.set(true);
                })
            }));
            eprintln!("the scope unwound");
            std::mem::forget(release);
            return;
        }
        let (status, err) = in_child(NAME);
        assert_eq!(status.signal(), Some(SIGABRT), "{status:?}: {err}");
        assert!(!err.contains("the scope unwound"), "{err}");
        assert!(!err.contains("the helper ended"), "{err}");
    }

    /// A helper's panic payload whose drop panics aborts the process while the second
    /// payload is still held, so that the second payload's drop never runs.
    #[cfg(unix)]
    #[test]
    fn a_panicking_payload_drop_aborts_before_the_second_payload_drops() {
        use std::os::unix::process::ExitStatusExt;
        const NAME: &str = "classify::helpers::tests::a_panicking_payload_drop_aborts_before_the_second_payload_drops";
        if is_child(NAME) {
            struct Second;
            impl Drop for Second {
                fn drop(&mut self) {
                    eprintln!("the second payload dropped");
                }
            }
            struct First;
            impl Drop for First {
                fn drop(&mut self) {
                    std::panic::panic_any(Second);
                }
            }
            let pool = Pool::with_idle(KEEP);
            let _ = catch_unwind(AssertUnwindSafe(|| {
                scope_in(pool, |s| {
                    s.spawn(|| std::panic::panic_any(First));
                })
            }));
            eprintln!("the scope returned");
            return;
        }
        let (status, err) = in_child(NAME);
        assert_eq!(status.signal(), Some(SIGABRT), "{status:?}: {err}");
        assert!(!err.contains("the second payload dropped"), "{err}");
        assert!(!err.contains("the scope returned"), "{err}");
    }
}
