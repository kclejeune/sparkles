//! Shared counting global allocator for `caller_allocations` integration tests.
//!
//! Tracks both per-thread caller metrics (peak live, largest allocation, cumulative
//! allocation) and process-wide metrics (live, peak, large-block >= 16 KiB live/peak,
//! global largest, outside-caller cumulative bytes). Tests that inspect process-wide
//! counters hold [`serial`] so both `cargo-nextest` and single-process `cargo test`
//! stay deterministic.

#![allow(dead_code)]

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU64, AtomicUsize, Ordering};

/// Allocations of at least this size are tracked in `LARGE_LIVE` / `LARGE_PEAK`.
pub const LARGE_BLOCK_BYTES: usize = 16 << 10;

#[derive(Clone, Copy)]
struct Counts {
    active: bool,
    live: i64,
    base: i64,
    peak: i64,
    largest: usize,
    allocated: usize,
    cumulative: u64,
}

thread_local! {
    static COUNTS: std::cell::Cell<Counts> = const {
        std::cell::Cell::new(Counts {
            active: false,
            live: 0,
            base: 0,
            peak: 0,
            largest: 0,
            allocated: 0,
            cumulative: 0,
        })
    };
}

static GLOBAL_LIVE: AtomicIsize = AtomicIsize::new(0);
static GLOBAL_PEAK: AtomicIsize = AtomicIsize::new(0);
static LARGE_LIVE: AtomicIsize = AtomicIsize::new(0);
static LARGE_PEAK: AtomicIsize = AtomicIsize::new(0);
static GLOBAL_ALLOCATED: AtomicU64 = AtomicU64::new(0);
static WINDOW_ENABLED: AtomicBool = AtomicBool::new(false);
static GLOBAL_LARGEST: AtomicUsize = AtomicUsize::new(0);
static OUTSIDE: AtomicUsize = AtomicUsize::new(0);
static FORCE_MOVE_REALLOC: AtomicBool = AtomicBool::new(false);

struct Counting;

fn record_alloc_tls(bytes: usize) -> bool {
    COUNTS
        .try_with(|cell| {
            let mut counts = cell.get();
            counts.live = counts.live.saturating_add(bytes as i64);
            counts.cumulative = counts.cumulative.saturating_add(bytes as u64);
            if counts.active {
                counts.peak = counts.peak.max(counts.live);
                counts.largest = counts.largest.max(bytes);
                counts.allocated = counts.allocated.saturating_add(bytes);
            }
            cell.set(counts);
            counts.active
        })
        .unwrap_or(false)
}

fn record_release_tls(bytes: usize) {
    let _ = COUNTS.try_with(|cell| {
        let mut counts = cell.get();
        counts.live = counts.live.saturating_sub(bytes as i64);
        cell.set(counts);
    });
}

fn record_alloc(bytes: usize) {
    let caller_active = record_alloc_tls(bytes);
    GLOBAL_ALLOCATED.fetch_add(bytes as u64, Ordering::Relaxed);
    let live = GLOBAL_LIVE.fetch_add(bytes as isize, Ordering::SeqCst) + bytes as isize;
    GLOBAL_PEAK.fetch_max(live, Ordering::SeqCst);
    if bytes >= LARGE_BLOCK_BYTES {
        let large = LARGE_LIVE.fetch_add(bytes as isize, Ordering::SeqCst) + bytes as isize;
        LARGE_PEAK.fetch_max(large, Ordering::SeqCst);
    }
    if WINDOW_ENABLED.load(Ordering::SeqCst) {
        GLOBAL_LARGEST.fetch_max(bytes, Ordering::SeqCst);
        if !caller_active {
            OUTSIDE.fetch_add(bytes, Ordering::SeqCst);
        }
    }
}

fn record_dealloc(bytes: usize) {
    record_release_tls(bytes);
    GLOBAL_LIVE.fetch_sub(bytes as isize, Ordering::SeqCst);
    if bytes >= LARGE_BLOCK_BYTES {
        LARGE_LIVE.fetch_sub(bytes as isize, Ordering::SeqCst);
    }
}

// SAFETY: every operation delegates to System with the caller's layout (or an explicit
// move via alloc + copy + dealloc when `FORCE_MOVE_REALLOC` is enabled). Only const TLS
// cells and atomics are touched; no allocation, locking, or tracing occurs inside hooks.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: caller upholds `GlobalAlloc::alloc` layout preconditions.
        let pointer = unsafe { System.alloc(layout) };
        if !pointer.is_null() {
            record_alloc(layout.size());
        }
        pointer
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        // SAFETY: caller upholds `GlobalAlloc::alloc_zeroed` layout preconditions.
        let pointer = unsafe { System.alloc_zeroed(layout) };
        if !pointer.is_null() {
            record_alloc(layout.size());
        }
        pointer
    }

    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        // SAFETY: caller upholds `GlobalAlloc::dealloc` preconditions (`pointer` from `System` with `layout`).
        unsafe { System.dealloc(pointer, layout) };
        record_dealloc(layout.size());
    }

    unsafe fn realloc(&self, pointer: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        if FORCE_MOVE_REALLOC.load(Ordering::Acquire) {
            let Ok(replacement) = Layout::from_size_align(size, layout.align()) else {
                return std::ptr::null_mut();
            };
            // SAFETY: caller guarantees `size > 0` for `GlobalAlloc::realloc`, so `replacement`
            // is a valid non-zero layout.
            let moved = unsafe { System.alloc(replacement) };
            if !moved.is_null() {
                record_alloc(size);
                // SAFETY: `pointer` and `moved` are distinct live allocations of at least
                // `layout.size().min(size)` bytes; `pointer` was allocated via `System` with `layout`.
                unsafe {
                    std::ptr::copy_nonoverlapping(pointer, moved, layout.size().min(size));
                    System.dealloc(pointer, layout);
                }
                record_dealloc(layout.size());
            }
            return moved;
        }
        // Account both old and new blocks live together while `System.realloc` may move bytes.
        let live = GLOBAL_LIVE.fetch_add(size as isize, Ordering::SeqCst) + size as isize;
        GLOBAL_PEAK.fetch_max(live, Ordering::SeqCst);
        // SAFETY: caller upholds `GlobalAlloc::realloc` preconditions (`pointer` from `System` with `layout`).
        let q = unsafe { System.realloc(pointer, layout, size) };
        if q.is_null() {
            GLOBAL_LIVE.fetch_sub(size as isize, Ordering::SeqCst);
            return q;
        }
        GLOBAL_LIVE.fetch_sub(layout.size() as isize, Ordering::SeqCst);
        if layout.size() >= LARGE_BLOCK_BYTES {
            LARGE_LIVE.fetch_sub(layout.size() as isize, Ordering::SeqCst);
        }
        if size >= LARGE_BLOCK_BYTES {
            let large = LARGE_LIVE.fetch_add(size as isize, Ordering::SeqCst) + size as isize;
            LARGE_PEAK.fetch_max(large, Ordering::SeqCst);
        }
        record_release_tls(layout.size());
        let caller_active = record_alloc_tls(size);
        GLOBAL_ALLOCATED.fetch_add(size as u64, Ordering::Relaxed);
        if WINDOW_ENABLED.load(Ordering::SeqCst) {
            GLOBAL_LARGEST.fetch_max(size, Ordering::SeqCst);
            if !caller_active {
                OUTSIDE.fetch_add(size, Ordering::SeqCst);
            }
        }
        q
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

/// Process-wide serialization lock for tests that read global allocation counters.
pub fn serial() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    LOCK.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

pub struct Measurement {
    pub largest: usize,
    pub peak: usize,
}

/// Measure peak live and largest single allocation on the calling thread.
pub fn measure<T>(operation: impl FnOnce() -> T) -> (T, Measurement) {
    COUNTS.with(|cell| {
        let mut c = cell.get();
        c.active = true;
        c.base = c.live;
        c.peak = c.live;
        c.largest = 0;
        c.allocated = 0;
        cell.set(c);
    });
    struct Measuring;
    impl Drop for Measuring {
        fn drop(&mut self) {
            let _ = COUNTS.try_with(|cell| {
                let mut c = cell.get();
                c.active = false;
                cell.set(c);
            });
        }
    }
    let measuring = Measuring;
    let result = operation();
    drop(measuring);
    let counts = COUNTS.with(std::cell::Cell::get);
    (
        result,
        Measurement {
            largest: counts.largest,
            peak: counts.peak.saturating_sub(counts.base) as usize,
        },
    )
}

/// Current live allocated bytes on the calling thread.
pub fn thread_live() -> i64 {
    COUNTS.with(|c| c.get().live)
}

/// Enable calling-thread peak tracking, reset the calling thread's peak to its current
/// live bytes, and return that baseline.
pub fn reset_thread_peak() -> i64 {
    COUNTS.with(|cell| {
        let mut c = cell.get();
        c.active = true;
        c.peak = c.live;
        cell.set(c);
        c.live
    })
}

/// Peak live allocated bytes on the calling thread since the last [`reset_thread_peak`].
pub fn thread_peak() -> i64 {
    COUNTS.with(|c| c.get().peak)
}

/// Cumulative bytes allocated on the calling thread since thread start.
pub fn thread_allocated_total() -> u64 {
    COUNTS.with(|c| c.get().cumulative)
}

/// Cumulative bytes allocated across all threads since process start.
pub fn global_allocated_total() -> u64 {
    GLOBAL_ALLOCATED.load(Ordering::Relaxed)
}

/// Current process-wide live allocated bytes.
pub fn global_live() -> isize {
    GLOBAL_LIVE.load(Ordering::SeqCst)
}

/// Reset the process-wide peak counter to the current live bytes and return that baseline.
pub fn reset_global_peak() -> isize {
    let base = GLOBAL_LIVE.load(Ordering::SeqCst);
    GLOBAL_PEAK.store(base, Ordering::SeqCst);
    base
}

/// Process-wide peak live bytes since the last [`reset_global_peak`].
pub fn global_peak() -> isize {
    GLOBAL_PEAK.load(Ordering::SeqCst)
}

/// Reset the large-block (>= 16 KiB) peak counter to current large live bytes and return it.
pub fn reset_large_peak() -> isize {
    let base = LARGE_LIVE.load(Ordering::SeqCst);
    LARGE_PEAK.store(base, Ordering::SeqCst);
    base
}

/// Large-block (>= 16 KiB) peak live bytes since the last [`reset_large_peak`].
pub fn large_peak() -> isize {
    LARGE_PEAK.load(Ordering::SeqCst)
}

/// Measure process-wide `(largest, peak_delta)` across an operation (caller holds [`serial`]).
pub fn measure_global<T>(operation: impl FnOnce() -> T) -> (T, usize, usize) {
    let base = GLOBAL_LIVE.load(Ordering::SeqCst);
    GLOBAL_LARGEST.store(0, Ordering::SeqCst);
    GLOBAL_PEAK.store(base, Ordering::SeqCst);
    struct Measuring;
    impl Drop for Measuring {
        fn drop(&mut self) {
            WINDOW_ENABLED.store(false, Ordering::SeqCst);
        }
    }
    WINDOW_ENABLED.store(true, Ordering::SeqCst);
    let measuring = Measuring;
    let result = operation();
    drop(measuring);
    let peak = (GLOBAL_PEAK.load(Ordering::SeqCst) - base).max(0) as usize;
    (result, GLOBAL_LARGEST.load(Ordering::SeqCst), peak)
}

#[derive(Clone, Copy, Default)]
pub struct CallerAllocations {
    pub largest: usize,
    pub total: usize,
}

/// Measure caller-thread `(largest, total)` and non-caller-thread `outside` bytes
/// (caller holds [`serial`]).
pub fn measure_caller_and_outside<T>(
    operation: impl FnOnce() -> T,
) -> (T, CallerAllocations, usize) {
    struct Measuring;
    impl Drop for Measuring {
        fn drop(&mut self) {
            WINDOW_ENABLED.store(false, Ordering::SeqCst);
            let _ = COUNTS.try_with(|cell| {
                let mut counts = cell.get();
                counts.active = false;
                cell.set(counts);
            });
        }
    }
    COUNTS.with(|cell| {
        let mut c = cell.get();
        c.active = true;
        c.base = c.live;
        c.peak = c.live;
        c.largest = 0;
        c.allocated = 0;
        cell.set(c);
    });
    OUTSIDE.store(0, Ordering::SeqCst);
    GLOBAL_LARGEST.store(0, Ordering::SeqCst);
    WINDOW_ENABLED.store(true, Ordering::SeqCst);
    let measuring = Measuring;
    let result = operation();
    drop(measuring);
    let counts = COUNTS.with(std::cell::Cell::get);
    (
        result,
        CallerAllocations {
            largest: counts.largest,
            total: counts.allocated,
        },
        OUTSIDE.load(Ordering::SeqCst),
    )
}

#[derive(Clone, Copy, Debug)]
pub struct MovingReallocWindow {
    pub caller_largest: usize,
    pub caller_allocated: usize,
    pub global_largest: usize,
    pub global_peak_delta: usize,
}

/// Measure caller and global allocations with forced moving `realloc` (caller holds [`serial`]).
pub fn measure_caller_moving_realloc<T>(operation: impl FnOnce() -> T) -> (T, MovingReallocWindow) {
    COUNTS.with(|cell| {
        let mut c = cell.get();
        c.active = true;
        c.base = c.live;
        c.peak = c.live;
        c.largest = 0;
        c.allocated = 0;
        cell.set(c);
    });
    let base = GLOBAL_LIVE.load(Ordering::SeqCst);
    GLOBAL_LARGEST.store(0, Ordering::SeqCst);
    GLOBAL_PEAK.store(base, Ordering::SeqCst);
    struct Measuring;
    impl Drop for Measuring {
        fn drop(&mut self) {
            WINDOW_ENABLED.store(false, Ordering::SeqCst);
            FORCE_MOVE_REALLOC.store(false, Ordering::Release);
            let _ = COUNTS.try_with(|cell| {
                let mut counts = cell.get();
                counts.active = false;
                cell.set(counts);
            });
        }
    }
    FORCE_MOVE_REALLOC.store(true, Ordering::Release);
    WINDOW_ENABLED.store(true, Ordering::SeqCst);
    let measuring = Measuring;
    let result = operation();
    drop(measuring);
    let counts = COUNTS.with(std::cell::Cell::get);
    let global_largest = GLOBAL_LARGEST.load(Ordering::SeqCst);
    let global_peak_delta = (GLOBAL_PEAK.load(Ordering::SeqCst) - base).max(0) as usize;
    eprintln!(
        "allocation attribution: global_largest={global_largest}, global_peak={global_peak_delta}, caller_largest={}, caller_total={}",
        counts.largest, counts.allocated
    );
    (
        result,
        MovingReallocWindow {
            caller_largest: counts.largest,
            caller_allocated: counts.allocated,
            global_largest,
            global_peak_delta,
        },
    )
}
