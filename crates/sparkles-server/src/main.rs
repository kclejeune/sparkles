//! Thin binary entrypoint for the `sparkles` server and CLI.

#[cfg(feature = "mimalloc")]
#[global_allocator]
static GLOBAL: sparkles_alloc::Mimalloc = sparkles_alloc::Mimalloc;

fn main() -> anyhow::Result<std::process::ExitCode> {
    // Candle's kernels run on the embedding pools only (spec F12 §4.5)
    #[cfg(feature = "embed-local")]
    // SAFETY: this is the first statement of the process's `main`, before any other thread
    // exists to read or write the environment
    unsafe {
        sparkles_embed::confine_candle_threads()
    };
    // SAFETY: the process is still single-threaded here, since the call above starts no
    // thread, so no other thread can allocate while the allocator's option is set
    unsafe { sparkles_server::main() }
}
