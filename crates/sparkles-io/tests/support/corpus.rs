//! Replays the tracked seeds of a fuzz target in the normal test suite. The decoder tests of
//! `sparkles-io`, `sparkles-core`, `sparkles-backup` and `sparkles-ffi` include this file.
//!
//! The name of a seed says what its check has to answer:
//!
//! - `valid-*` is accepted;
//! - `refused-*` is refused with an error;
//! - `crash-*` is a past finding, which only has to return.
//!
//! The replay then damages each seed at a bounded number of positions, by cutting it short
//! and by changing single bytes, and calls the check again. Everything runs on a thread with
//! the 2 MiB stack that Rust gives a thread, so recursion without a bound ends the test.
//!
//! After each call the replay compares the largest single allocation of that thread with
//! [`MAX_ALLOCATION`], so a length that sizes a buffer before it is checked against the input
//! is reported when the system grants the memory. The comparison comes after the allocation
//! and does not prevent it, and the allocations of other threads are not measured.

#![allow(dead_code)]

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::path::Path;

/// A decoder check: the reason of a refusal, or a panic when the decoder broke a promise.
pub type Check = fn(&[u8]) -> Result<(), String>;

/// The largest single allocation that a check may make on its own thread. The seeds are a few KiB at most, and
/// the decoders keep some buffers of a fixed size.
pub const MAX_ALLOCATION: usize = 32 << 20;

const STACK: usize = 2 << 20;

/// Records the largest allocation of each thread. A test that includes this file makes it the global
/// allocator, unless the crate under test has one already, and nothing is then measured.
pub struct Measured;

thread_local! {
    static LARGEST: Cell<usize> = const { Cell::new(0) };
}

fn note(size: usize) {
    // a thread that is ending has no counter any more
    let _ = LARGEST.try_with(|l| l.set(l.get().max(size)));
}

// SAFETY: every call goes to `System` with the arguments of the caller, and `note` neither
// allocates nor unwinds.
unsafe impl GlobalAlloc for Measured {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        note(layout.size());
        // SAFETY: the caller upholds the contract of `alloc`.
        unsafe { System.alloc(layout) }
    }
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        note(layout.size());
        // SAFETY: the caller upholds the contract of `alloc_zeroed`.
        unsafe { System.alloc_zeroed(layout) }
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        note(size);
        // SAFETY: the caller upholds the contract of `realloc`.
        unsafe { System.realloc(ptr, layout, size) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: the caller upholds the contract of `dealloc`.
        unsafe { System.dealloc(ptr, layout) }
    }
}

/// Replay the seeds in `dir`, each damaged at up to `positions` places.
pub fn replay(dir: &Path, check: Check, positions: usize) {
    let mut seeds: Vec<_> = std::fs::read_dir(dir)
        .unwrap_or_else(|e| panic!("{}: {e}", dir.display()))
        .map(|e| e.unwrap().path())
        .collect();
    seeds.sort();
    let names: Vec<String> = seeds
        .iter()
        .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
        .collect();
    for prefix in ["valid-", "refused-"] {
        assert!(
            names.iter().any(|n| n.starts_with(prefix)),
            "{} holds no {prefix}* seed",
            dir.display()
        );
    }
    on_small_stack(move || {
        for (path, name) in seeds.iter().zip(&names) {
            let seed = std::fs::read(path).unwrap();
            let answer = run(check, &seed, name, "as stored");
            match name.split('-').next() {
                Some("valid") => assert_eq!(answer, Ok(()), "{name} is refused"),
                Some("refused") => assert!(answer.is_err(), "{name} is accepted"),
                Some("crash") => {}
                _ => panic!("{name}: a seed is named valid-*, refused-* or crash-*"),
            }
            damage(check, &seed, name, positions);
        }
    });
}

/// Run `f` on a thread with a stack of 2 MiB, whatever `RUST_MIN_STACK` says.
pub fn on_small_stack(f: impl FnOnce() + Send + 'static) {
    let thread = std::thread::Builder::new().stack_size(STACK).spawn(f);
    if let Err(panic) = thread.unwrap().join() {
        resume_unwind(panic);
    }
}

fn damage(check: Check, seed: &[u8], name: &str, positions: usize) {
    let step = seed.len().div_ceil(positions).max(1);
    let mut bytes = seed.to_vec();
    for at in (0..seed.len()).step_by(step) {
        let _ = run(check, &seed[..at], name, &format!("cut to {at} bytes"));
        let original = seed[at];
        for new in [0x00, 0x7f, 0xff, original ^ 0x01, original ^ 0x80] {
            bytes[at] = new;
            let _ = run(
                check,
                &bytes,
                name,
                &format!("with byte {at} set to {new:#04x}"),
            );
        }
        bytes[at] = original;
    }
}

fn run(check: Check, input: &[u8], name: &str, how: &str) -> Result<(), String> {
    LARGEST.with(|l| l.set(0));
    let answer = catch_unwind(AssertUnwindSafe(|| check(input))).unwrap_or_else(|panic| {
        eprintln!("the check panicked on the seed {name} {how}");
        resume_unwind(panic)
    });
    let largest = LARGEST.with(Cell::get);
    assert!(
        largest <= MAX_ALLOCATION,
        "{name} {how}: an allocation of {largest} bytes for {} bytes of input",
        input.len()
    );
    answer
}

/// Write one seed, for the ignored tests that rebuild the binary ones.
pub fn write_seed(dir: &Path, name: &str, bytes: &[u8]) {
    std::fs::create_dir_all(dir).unwrap();
    std::fs::write(dir.join(name), bytes).unwrap();
}
