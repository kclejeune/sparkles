//! Thin binary entrypoint for the `sparkles` server and CLI.

#[cfg(feature = "mimalloc")]
#[global_allocator]
static GLOBAL: sparkles_alloc::Mimalloc = sparkles_alloc::Mimalloc;

fn main() -> anyhow::Result<std::process::ExitCode> {
    sparkles_server::main()
}
