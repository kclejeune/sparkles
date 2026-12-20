//! `sparkles clone`: copy a database into a new, independent database.

use super::branch;
use crate::clone;
use anyhow::{Context, Result, bail};
use sparkles::store::StoreOptions;
use std::path::PathBuf;
use std::time::Instant;

#[derive(clap::Args)]
pub struct CloneArgs {
    /// Source database directory
    #[arg(long)]
    pub loc: PathBuf,
    /// Destination directory (must not exist, or be empty)
    #[arg(long)]
    pub to: PathBuf,
    /// `copy` the materialized inferences and reasoning status, or `drop` them
    #[arg(long, default_value = "copy")]
    pub inferences: String,
    /// clone a past state: N, commit:N, time:<RFC 3339>, snapshot:NAME
    #[arg(long)]
    pub at: Option<String>,
    /// Copy only this graph (repeatable): `default`, a graph IRI, or an IRI pattern
    /// with `*`; the inferred graph is copied only when named
    #[arg(long = "graph", value_name = "GRAPH")]
    pub graphs: Vec<String>,
    /// `auto` shares the source's index files by reflink or copy when it has no
    /// changes since its last compaction, `link` uses hard links first, `rebuild`
    /// always rebuilds
    #[arg(long, default_value = "auto")]
    pub mode: String,
}

pub fn run(args: CloneArgs, opts: StoreOptions) -> Result<()> {
    let CloneArgs {
        loc,
        to,
        inferences,
        at,
        graphs,
        mode,
    } = args;
    let at: Option<sparkles::history::At> = at.as_deref().map(str::parse).transpose()?;
    let inferences = clone::Inferences::parse(&inferences)
        .with_context(|| format!("--inferences must be copy or drop, not '{inferences}'"))?;
    let mode = sparkles::store::CloneMode::parse(&mode)
        .with_context(|| format!("--mode must be auto, link or rebuild, not '{mode}'"))?;
    if let Some(g) = graphs.iter().find(|g| !clone::valid_graph_name(g)) {
        bail!("--graph '{g}' is not default, an absolute IRI or an IRI pattern");
    }
    let spec = clone::Spec {
        inferences,
        graphs: (!graphs.is_empty()).then_some(graphs),
        mode,
        at,
        ..Default::default()
    };
    if !loc.join("CURRENT").exists() {
        bail!("{} is not a Sparkles database (no CURRENT)", loc.display());
    }
    if to.exists() && std::fs::read_dir(&to)?.next().is_some() {
        bail!("{} exists and is not empty", to.display());
    }
    let (dataset, _main) = branch::open_db(&loc, opts)?.into_dataset();
    let t = Instant::now();
    let r = dataset.clone_to_with(&to, &spec, &sparkles::task::Control::none())?;
    eprintln!(
        "cloned {} (commit {}, {} quads, {} graph{}) to {} by {} in {:.2}s",
        loc.display(),
        r.forked_from.seq,
        r.quads,
        r.graphs,
        if r.graphs == 1 { "" } else { "s" },
        to.display(),
        r.method.name(),
        t.elapsed().as_secs_f64()
    );
    Ok(())
}
