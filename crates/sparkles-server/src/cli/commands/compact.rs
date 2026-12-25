//! `sparkles compact`: merge updates into a freshly built index generation.

use super::branch;
use crate::cli::common::report_index_overrides;
use crate::cli::progress::{Bar, QuietArg};
use crate::compaction;
use anyhow::{Context, Result};
use sparkles::store::StoreOptions;
use std::path::PathBuf;
use std::time::Instant;

#[derive(clap::Args)]
pub struct CompactArgs {
    #[arg(long)]
    pub loc: PathBuf,
    /// Compact only when the dataset's compaction policy (its compaction.json and
    /// the defaults) says a compaction is due
    #[arg(long)]
    pub if_due: bool,
    /// Whether to rewrite only the index blocks the delta touches: auto, off or
    /// always (default: the dataset's partial setting, else auto)
    #[arg(long, value_name = "MODE")]
    pub partial: Option<String>,
    #[command(flatten)]
    pub quiet: QuietArg,
}

pub fn run(
    args: CompactArgs,
    opts: StoreOptions,
    vocab_codec: Option<sparkles::builder::VocabCodec>,
    no_patterns: bool,
) -> Result<()> {
    let CompactArgs {
        loc,
        if_due,
        partial,
        quiet,
    } = args;
    let partial = partial
        .map(|p| {
            sparkles::store::PartialMode::parse(&p)
                .with_context(|| format!("--partial expects auto, off or always, not {p:?}"))
        })
        .transpose()?;
    let store = branch::open_db(&loc, opts)?;
    if if_due {
        let policy =
            sparkles::store::CompactionPolicy::default().with(&store.compaction_settings());
        match policy.verdict(&store.compaction_measures()) {
            Some(t) if policy.enabled => eprintln!("due: {}", t.detail),
            Some(_) => {
                eprintln!("not compacted: automatic compaction is off for this dataset");
                return Ok(());
            }
            None => {
                eprintln!("not compacted: the compaction policy says nothing is due");
                return Ok(());
            }
        }
    }
    report_index_overrides(&store, vocab_codec, no_patterns);
    let t = Instant::now();
    let bar = Bar::new(quiet.quiet);
    let options = sparkles::store::CompactOptions {
        partial,
        ..Default::default()
    };
    let rep = store.compact_controlled(&options, &bar.control())?;
    bar.finish();
    eprintln!(
        "compacted into {} in {:.2}s{}",
        store.snapshot().generation.name,
        t.elapsed().as_secs_f64(),
        match &rep.full_reason {
            Some(why) if rep.mode == "full" => format!(" (full: {why})"),
            _ => compaction::partial_note(&rep),
        }
    );
    Ok(())
}
