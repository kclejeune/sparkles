//! A counting allocator for this crate's unit tests. It counts the bytes each thread
//! allocates, so that a test can compare what a piece of code allocates at its peak
//! with what it charged to its memory budget, while other tests run on other threads.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

struct Counting;

thread_local! {
    static NOW: Cell<isize> = const { Cell::new(0) };
    static PEAK: Cell<isize> = const { Cell::new(0) };
    static LARGEST: Cell<usize> = const { Cell::new(0) };
    static PAUSED: Cell<usize> = const { Cell::new(0) };
}

fn is_paused() -> bool {
    PAUSED.try_with(|p| p.get() > 0).unwrap_or(false)
}

fn note_size(size: usize) {
    if is_paused() {
        return;
    }
    let _ = LARGEST.try_with(|largest| {
        if size > largest.get() {
            largest.set(size);
        }
    });
}

fn add(n: isize) {
    if is_paused() {
        return;
    }
    let _ = NOW.try_with(|now| {
        let v = now.get() + n;
        now.set(v);
        let _ = PEAK.try_with(|peak| {
            if v > peak.get() {
                peak.set(v);
            }
        });
    });
}

/// Suspend allocation counting on the current thread while `f` runs (for example,
/// when constructing an `anyhow::Error` whose backtrace capture allocates depending
/// on `RUST_BACKTRACE` and call-stack depth).
pub(crate) fn without_counting<R>(f: impl FnOnce() -> R) -> R {
    struct Resume;
    impl Drop for Resume {
        fn drop(&mut self) {
            let _ = PAUSED.try_with(|p| p.set(p.get().saturating_sub(1)));
        }
    }
    let _ = PAUSED.try_with(|p| p.set(p.get() + 1));
    let _guard = Resume;
    f()
}

// SAFETY: delegates every operation to `System` with the caller's exact layout and pointer,
// updating only atomics/const TLS counters without re-entering the allocator.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        // SAFETY: caller upholds `GlobalAlloc::alloc` layout preconditions.
        let p = unsafe { System.alloc(l) };
        if !p.is_null() {
            note_size(l.size());
            add(l.size() as isize);
        }
        p
    }

    unsafe fn alloc_zeroed(&self, l: Layout) -> *mut u8 {
        // SAFETY: caller upholds `GlobalAlloc::alloc_zeroed` layout preconditions.
        let p = unsafe { System.alloc_zeroed(l) };
        if !p.is_null() {
            note_size(l.size());
            add(l.size() as isize);
        }
        p
    }

    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        // SAFETY: caller upholds `GlobalAlloc::dealloc` preconditions (`p` from `System` with `l`).
        unsafe { System.dealloc(p, l) };
        add(-(l.size() as isize));
    }

    unsafe fn realloc(&self, p: *mut u8, l: Layout, size: usize) -> *mut u8 {
        // SAFETY: caller upholds `GlobalAlloc::realloc` preconditions (`p` from `System` with `l`).
        let q = unsafe { System.realloc(p, l, size) };
        if !q.is_null() {
            note_size(size);
            add(size as isize - l.size() as isize);
        }
        q
    }
}

#[global_allocator]
static ALLOC: Counting = Counting;

/// This thread's live allocation balance. Only differences on the same thread
/// are meaningful.
pub(crate) fn live_bytes() -> isize {
    NOW.with(Cell::get)
}

/// The result of `f` and the most bytes this thread held allocated at once while it
/// ran, beyond what it held when `f` started.
pub(crate) fn peak_of<R>(f: impl FnOnce() -> R) -> (R, usize) {
    let (r, peak, _) = peak_and_largest_of(f);
    (r, peak)
}

/// The result of `f`, the peak live bytes beyond the start of `f`, and the largest single
/// allocation or reallocation made on this thread while `f` ran.
pub(crate) fn peak_and_largest_of<R>(f: impl FnOnce() -> R) -> (R, usize, usize) {
    // Initialize the process-global Rayon pool before measuring so one-time worker
    // setup in a fresh test process does not contaminate per-operation heap peaks.
    let _ = rayon::current_num_threads();
    let start = NOW.with(Cell::get);
    PEAK.with(|p| p.set(start));
    LARGEST.with(|l| l.set(0));
    let r = f();
    let peak = PEAK.with(Cell::get);
    let largest = LARGEST.with(Cell::get);
    (r, (peak - start).max(0) as usize, largest)
}
