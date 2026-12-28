//! `sparkles clone`: copy a database into a new, independent database.

use super::branch;
use crate::cli::progress::{Bar, QuietArg};
use crate::clone;
use anyhow::{Context, Result, bail};
use sparkles::store::StoreOptions;
use std::path::PathBuf;
use std::time::Instant;

#[derive(clap::Args)]
pub struct CloneArgs {
    /// Source database directory
    #[arg(
        long,
        required_unless_present = "from_archive",
        conflicts_with = "from_archive"
    )]
    pub loc: Option<PathBuf>,
    /// Read a complete Sparkles archive instead of opening a local store.
    #[arg(long, conflicts_with_all = ["at", "graphs", "inferences", "mode", "jobs"])]
    pub from_archive: Option<PathBuf>,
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
    /// `copy` the job records under new ids, with unfinished work paused, or `drop` them;
    /// `copy` needs every graph of the head
    #[arg(long, default_value = "drop")]
    pub jobs: String,
    #[command(flatten)]
    pub quiet: QuietArg,
}

pub fn run(args: CloneArgs, opts: StoreOptions) -> Result<()> {
    let CloneArgs {
        loc,
        from_archive,
        to,
        inferences,
        at,
        graphs,
        mode,
        jobs,
        quiet,
    } = args;
    if let Some(path) = from_archive {
        if branch::explicit_branch().is_some() {
            bail!("--branch selects a source and cannot be used with --from-archive");
        }
        let input = std::io::BufReader::new(std::fs::File::open(path)?);
        let bar = Bar::new(quiet.quiet);
        let report = sparkles::cloning::import_archive(input, &to, &opts, &bar.control())?;
        bar.finish();
        eprintln!(
            "cloned commit {} ({} quads) into {}",
            report.forked_from.seq,
            report.quads,
            to.display()
        );
        return Ok(());
    }
    let loc = loc.context("--loc or --from-archive is required")?;
    let at: Option<sparkles::history::At> = at.as_deref().map(str::parse).transpose()?;
    let inferences = clone::Inferences::parse(&inferences)
        .with_context(|| format!("--inferences must be copy or drop, not '{inferences}'"))?;
    let mode = sparkles::store::CloneMode::parse(&mode)
        .with_context(|| format!("--mode must be auto, link or rebuild, not '{mode}'"))?;
    let jobs = clone::JobRecords::parse(&jobs)
        .with_context(|| format!("--jobs must be copy or drop, not '{jobs}'"))?;
    if let Some(g) = graphs.iter().find(|g| !clone::valid_graph_name(g)) {
        bail!("--graph '{g}' is not default, an absolute IRI or an IRI pattern");
    }
    let spec = clone::Spec {
        inferences,
        graphs: (!graphs.is_empty()).then_some(graphs),
        mode,
        at,
        jobs,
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
    let bar = Bar::new(quiet.quiet);
    let r = dataset.clone_to_with(&to, &spec, &bar.control())?;
    bar.finish();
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
    if let Some(jobs) = r.jobs {
        eprintln!(
            "copied {} job runs ({} paused), {} deliveries and {} recurring jobs; {} analysis runs were left out",
            jobs.runs, jobs.paused, jobs.deliveries, jobs.schedules, jobs.skipped
        );
    }
    Ok(())
}

#[derive(clap::Args)]
pub struct ExportArgs {
    #[command(flatten)]
    target: branch::Target,
    #[arg(long)]
    at: Option<String>,
    #[arg(short = 'o', long)]
    out: PathBuf,
}

pub fn export(args: ExportArgs, opts: StoreOptions) -> Result<()> {
    let parent = args
        .out
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(std::path::Path::new("."));
    let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
    if let Some(loc) = args.target.loc.as_ref() {
        let db = branch::open_existing_db(loc, opts)?;
        db.export_archive(
            std::io::BufWriter::new(tmp.as_file_mut()),
            &sparkles::store::CloneOptions {
                at: args.at.as_deref().map(str::parse).transpose()?,
                ..Default::default()
            },
        )?;
    } else {
        #[cfg(feature = "auth")]
        {
            let (remote, ds) = crate::cli::common::open_remote_dataset(
                args.target.server.as_deref(),
                args.target.dataset.as_deref(),
                args.target.insecure_http,
            )?;
            let mut route = format!(
                "/api/v1/datasets/{}/archive",
                crate::cli::common::percent_encode(ds)
            );
            let mut params = Vec::new();
            if let Some(at) = args.at {
                params.push(format!("at={}", crate::cli::common::percent_encode(&at)));
            }
            if let Some(branch) = branch::branch() {
                params.push(format!(
                    "branch={}",
                    crate::cli::common::percent_encode(branch)
                ));
            }
            if !params.is_empty() {
                route.push('?');
                route.push_str(&params.join("&"));
            }
            let request = remote.req(reqwest::Method::GET, &route);
            let mut response = remote.check(request.send(), Some(ds))?;
            if response
                .headers()
                .get("content-type")
                .and_then(|v| v.to_str().ok())
                != Some(sparkles::cloning::ARCHIVE_MEDIA_TYPE)
            {
                bail!("server did not return a Sparkles archive");
            }
            std::io::copy(&mut response, tmp.as_file_mut())?;
        }
        #[cfg(not(feature = "auth"))]
        return crate::cli::common::remote_unavailable();
    }
    tmp.as_file().sync_all()?;
    tmp.persist_noclobber(args.out)?;
    Ok(())
}
