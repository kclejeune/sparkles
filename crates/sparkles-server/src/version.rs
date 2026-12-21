//! Version reporting uses the same registry as migration and /$/server.
use crate::cli_docs::write_stdout;
use anyhow::Result;
use sparkles::formats;
use std::fmt::Write;

pub(crate) const BUILD: sparkles_http::BuildInfo = sparkles_http::BuildInfo {
    commit: env!("SPARKLES_BUILD_COMMIT"),
    target: env!("SPARKLES_TARGET"),
};

const VERSION: &str = env!("CARGO_PKG_VERSION");
const PROFILE: &str = env!("SPARKLES_PROFILE");
const FEATURES: &str = env!("SPARKLES_FEATURES");
const ALLOCATOR: &str = if cfg!(feature = "mimalloc") {
    "mimalloc"
} else {
    "system"
};

pub(crate) fn print(verbose: bool, json: bool) -> Result<()> {
    let mut text = format!("sparkles {VERSION}\n");
    if verbose || json {
        let parallelism = std::thread::available_parallelism().ok().map(usize::from);
        if json {
            let report = serde_json::json!({
                "version": VERSION,
                "commit": BUILD.commit,
                "target": BUILD.target,
                "profile": PROFILE,
                "features": FEATURES.split_terminator(',').collect::<Vec<_>>(),
                "allocator": ALLOCATOR,
                "availableParallelism": parallelism,
                "formats": formats::report(),
            });
            return write_stdout(format!("{report}\n").as_bytes());
        }
        writeln!(text, "commit: {}", BUILD.commit)?;
        writeln!(text, "target: {}", BUILD.target)?;
        writeln!(text, "profile: {PROFILE}")?;
        writeln!(text, "features: {FEATURES}")?;
        writeln!(text, "allocator: {ALLOCATOR}")?;
        if let Some(n) = parallelism {
            writeln!(text, "available parallelism: {n}")?;
        }
        writeln!(text, "formats:")?;
        for kind in formats::KINDS {
            writeln!(
                text,
                "  {}: reads {}, writes {}",
                kind.id,
                kind.readable(),
                kind.writes
            )?;
        }
        writeln!(text, "settings:")?;
        for file in formats::SETTINGS {
            writeln!(
                text,
                "  {}: reads 1..={}, writes {}",
                file.name, file.writes, file.writes
            )?;
        }
    }
    write_stdout(text.as_bytes())
}
