//! Minimal unit-test-only allocation observer for `sparkles-incremental` unit tests.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::marker::PhantomData;
use std::rc::Rc;

thread_local! {
    static LARGEST: Cell<(bool, usize)> = const { Cell::new((false, 0)) };
    static PEAK_LIVE: Cell<(bool, isize, usize)> = const { Cell::new((false, 0, 0)) };
    // (watched_ptr, freed_count)
    static FREE_WATCH: Cell<(usize, usize)> = const { Cell::new((0, 0)) };
}

pub(crate) fn record_largest(f: impl FnOnce()) -> usize {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            LARGEST.with(|c| c.set((false, 0)));
        }
    }
    let _reset = Reset;
    LARGEST.with(|c| c.set((true, 0)));
    f();
    LARGEST.with(|c| c.get().1)
}

pub(crate) fn record_peak_live(f: impl FnOnce()) -> usize {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            PEAK_LIVE.with(|c| c.set((false, 0, 0)));
        }
    }
    let _reset = Reset;
    PEAK_LIVE.with(|c| c.set((true, 0, 0)));
    f();
    PEAK_LIVE.with(|c| c.get().2)
}

pub(crate) fn record_peak(f: impl FnOnce()) -> u64 {
    record_peak_live(f) as u64
}

pub(crate) struct FreeWatch {
    _thread: PhantomData<Rc<()>>,
}

impl FreeWatch {
    pub(crate) fn new() -> Self {
        FREE_WATCH.with(|w| {
            assert_eq!(w.get(), (0, 0), "one free watch per test thread");
        });
        Self {
            _thread: PhantomData,
        }
    }

    pub(crate) fn arm(&self, pointer: *const u8) {
        assert!(!pointer.is_null());
        FREE_WATCH.with(|w| {
            assert_eq!(w.get(), (0, 0));
            w.set((pointer as usize, 0));
        });
    }

    pub(crate) fn live() -> bool {
        FREE_WATCH.with(|w| w.get().0 != 0)
    }

    pub(crate) fn freed() -> bool {
        FREE_WATCH.with(|w| w.get().1 != 0)
    }
}

impl Drop for FreeWatch {
    fn drop(&mut self) {
        FREE_WATCH.with(|w| w.set((0, 0)));
    }
}

struct Observer;

// SAFETY: every allocation, deallocation, and reallocation is delegated unchanged to
// `System`; the thread-local observers only inspect sizes and pointer addresses.
unsafe impl GlobalAlloc for Observer {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let s = layout.size();
        let _ = LARGEST.try_with(|c| {
            let (on, largest) = c.get();
            if on && s > largest {
                c.set((on, s));
            }
        });
        let _ = PEAK_LIVE.try_with(|c| {
            let (on, live, peak) = c.get();
            if on {
                let next = live + s as isize;
                let peak = if next > 0 {
                    peak.max(next as usize)
                } else {
                    peak
                };
                c.set((on, next, peak));
            }
        });
        // SAFETY: caller upholds `GlobalAlloc::alloc`'s preconditions (`layout.size() > 0`),
        // delegated directly to `System`.
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        let _ = PEAK_LIVE.try_with(|c| {
            let (on, live, peak) = c.get();
            if on {
                c.set((on, live - layout.size() as isize, peak));
            }
        });
        let _ = FREE_WATCH.try_with(|w| {
            let (watched, count) = w.get();
            if watched != 0 && watched == ptr as usize {
                w.set((0, count + 1));
            }
        });
        // SAFETY: caller upholds `GlobalAlloc::dealloc`'s preconditions that `ptr` was
        // allocated by `System` with `layout`.
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        let _ = LARGEST.try_with(|c| {
            let (on, largest) = c.get();
            if on && new_size > largest {
                c.set((on, new_size));
            }
        });
        let _ = PEAK_LIVE.try_with(|c| {
            let (on, live, peak) = c.get();
            if on {
                let next = live + new_size as isize - layout.size() as isize;
                let peak = if next > 0 {
                    peak.max(next as usize)
                } else {
                    peak
                };
                c.set((on, next, peak));
            }
        });
        // SAFETY: caller upholds `GlobalAlloc::realloc`'s preconditions for `ptr`, `layout`,
        // and `new_size`, delegated directly to `System`.
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static ALLOCATION_OBSERVER: Observer = Observer;
