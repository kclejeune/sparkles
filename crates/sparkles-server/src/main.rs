//! Thin binary entrypoint for the `sparkles` server and CLI.

#[cfg(feature = "mimalloc")]
#[global_allocator]
static GLOBAL: sparkles_alloc::Mimalloc = sparkles_alloc::Mimalloc;

fn main() -> anyhow::Result<std::process::ExitCode> {
    // SAFETY: this binary entrypoint runs during single-threaded process startup,
    // before any runtime or worker threads exist to read or write the environment.
    unsafe { sparkles_server::main() }
}
