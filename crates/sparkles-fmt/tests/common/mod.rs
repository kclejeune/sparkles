//! Shared streaming test doubles and memory-bound harness helpers for the
//! `lines_stream` and `turtle_stream` integration tests.

#![allow(dead_code)]

use std::alloc::{GlobalAlloc, Layout, System};
use std::io::{self, Read, Write};
use std::sync::atomic::{AtomicUsize, Ordering};

/// The system allocator, counting the bytes in use and their peak.
pub struct Counting;

static CURRENT: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

fn grew(by: usize) {
    let now = CURRENT.fetch_add(by, Ordering::Relaxed) + by;
    PEAK.fetch_max(now, Ordering::Relaxed);
}

// SAFETY: delegates every operation to `System` with the caller's exact layout and pointer,
// updating only atomic counters without re-entering the allocator.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: caller upholds `GlobalAlloc::alloc` layout preconditions.
        let p = unsafe { System.alloc(layout) };
        if !p.is_null() {
            grew(layout.size());
        }
        p
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: caller upholds `GlobalAlloc::dealloc` preconditions (`ptr` from `System` with `layout`).
        unsafe { System.dealloc(ptr, layout) };
        CURRENT.fetch_sub(layout.size(), Ordering::Relaxed);
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        // SAFETY: caller upholds `GlobalAlloc::realloc` preconditions (`ptr` from `System` with `layout`).
        let p = unsafe { System.realloc(ptr, layout, new_size) };
        if !p.is_null() {
            CURRENT.fetch_sub(layout.size(), Ordering::Relaxed);
            grew(new_size);
        }
        p
    }
}

/// Measure the peak heap delta above baseline while running `f`.
pub fn measure_peak<T>(f: impl FnOnce() -> T) -> (T, usize) {
    let base = CURRENT.load(Ordering::Relaxed);
    PEAK.store(base, Ordering::Relaxed);
    let out = f();
    (out, PEAK.load(Ordering::Relaxed) - base)
}

/// Drain `reader` in 64 KiB chunks and return the total byte count.
pub fn read_len(mut reader: impl Read) -> usize {
    let mut total = 0usize;
    let mut buf = [0u8; 1 << 16];
    while let Ok(n @ 1..) = reader.read(&mut buf) {
        total += n;
    }
    total
}

/// Re-execute the current test binary for its isolated `memory_child` test,
/// forwarding its `input ...` summary line to stderr.
pub fn run_memory_child(env_var: &str) {
    let out = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "memory_child",
            "--exact",
            "--include-ignored",
            "--nocapture",
            "--test-threads=1",
        ])
        .env(env_var, "1")
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "{stdout}\n{stderr}");
    assert!(stdout.contains("1 passed"), "{stdout}\n{stderr}");
    eprintln!(
        "{}",
        stderr
            .lines()
            .find(|l| l.starts_with("input"))
            .unwrap_or("")
    );
}

/// A reader that yields at most `fail_after` bytes from `data`, invokes `on_fail`
/// when the boundary is reached, and then fails with `message`.
pub struct FailingReader<'a, F = fn()> {
    data: &'a [u8],
    at: usize,
    fail_after: usize,
    message: &'static str,
    on_fail: F,
}

impl<'a> FailingReader<'a, fn()> {
    pub fn new(data: &'a [u8], fail_after: usize, message: &'static str) -> Self {
        Self::with_hook(data, fail_after, message, || {})
    }
}

impl<'a, F: FnMut()> FailingReader<'a, F> {
    pub fn with_hook(data: &'a [u8], fail_after: usize, message: &'static str, on_fail: F) -> Self {
        Self {
            data,
            at: 0,
            fail_after,
            message,
            on_fail,
        }
    }
}

impl<F: FnMut()> Read for FailingReader<'_, F> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if self.at >= self.fail_after {
            (self.on_fail)();
            return Err(io::Error::other(self.message));
        }
        let n = out
            .len()
            .min(self.fail_after - self.at)
            .min(self.data.len() - self.at);
        out[..n].copy_from_slice(&self.data[self.at..self.at + n]);
        self.at += n;
        Ok(n)
    }
}

/// A writer whose `write` always fails with the configured I/O error.
pub struct FailingWriter {
    kind: io::ErrorKind,
    message: Option<&'static str>,
}

impl FailingWriter {
    pub fn from_kind(kind: io::ErrorKind) -> Self {
        Self {
            kind,
            message: None,
        }
    }

    pub fn other(message: &'static str) -> Self {
        Self {
            kind: io::ErrorKind::Other,
            message: Some(message),
        }
    }
}

impl Write for FailingWriter {
    fn write(&mut self, _: &[u8]) -> io::Result<usize> {
        Err(match self.message {
            Some(msg) => io::Error::new(self.kind, msg),
            None => self.kind.into(),
        })
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
