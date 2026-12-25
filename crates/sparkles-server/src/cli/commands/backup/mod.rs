//! `sparkles backup` and `sparkles repo`: compressed N-Quads dump backups and
//! backup repository management.

#[cfg(feature = "backup")]
pub mod repo;

#[cfg(feature = "backup")]
pub use repo::{BackupCmd, RepoCmd, run_backup, run_repo};

use crate::cli::progress::{Bar, QuietArg};
use crate::resources;
use anyhow::{Context, Result, bail};
use sparkles::store::{Store, StoreOptions};
use std::path::PathBuf;
use std::time::Instant;

/// Compression of a dump or backup.
#[derive(clap::Args, Clone, Debug)]
pub struct CompressArgs {
    /// none, gzip, xz, bzip2, zstd, brotli or lz4 (default: from the file extension, or the
    /// command's default)
    #[arg(long)]
    pub compress: Option<String>,
    /// Level of the codec: gzip 0-9, zstd 1-22, brotli 0-11
    #[arg(long)]
    pub level: Option<i32>,
    /// zstd worker threads (default: up to 8)
    #[arg(long)]
    pub threads: Option<usize>,
}

impl CompressArgs {
    pub fn codec(&self, default: sparkles::codec::Codec) -> Result<sparkles::codec::Codec> {
        let c = match &self.compress {
            Some(c) => sparkles::codec::Codec::parse(c)?,
            None => default,
        };
        if !c.supported() {
            bail!("built without {c}");
        }
        Ok(c)
    }

    pub fn level(&self) -> Option<sparkles::codec::Level> {
        self.level.map(sparkles::codec::Level)
    }

    pub fn threads(&self) -> usize {
        self.threads.unwrap_or_else(|| {
            std::thread::available_parallelism()
                .map_or(1, |n| n.get())
                .min(8)
        })
    }
}

#[derive(clap::Args)]
pub struct BackupArgs {
    #[arg(long, required = true)]
    pub loc: Option<PathBuf>,
    #[arg(long, default_value = "./backups")]
    pub out: PathBuf,
    #[command(flatten)]
    pub compress: CompressArgs,
    #[command(flatten)]
    pub license: resources::export::LocalArgs,
    #[command(flatten)]
    pub quiet: QuietArg,
    #[cfg(feature = "backup")]
    #[command(subcommand)]
    pub cmd: Option<BackupCmd>,
}

pub fn run(args: BackupArgs, opts: StoreOptions) -> Result<()> {
    #[cfg(feature = "backup")]
    if let Some(cmd) = args.cmd {
        return run_backup(cmd, opts);
    }
    let BackupArgs {
        loc,
        out,
        compress,
        license,
        quiet,
        ..
    } = args;
    // clap requires --loc without a subcommand
    let loc = loc.context("--loc is required")?;
    if out
        .join(sparkles::formats::BACKUP_REPOSITORY_MARKER)
        .exists()
    {
        bail!("--out is a backup repository. Use backup create --repo for repository backups");
    }
    let store = Store::open_existing(&loc, opts, None)?;
    let (resources, catalog_name) = license.catalog(&loc)?;
    let catalog = resources::export::read(&resources);
    let snap = store.snapshot();
    let cut = resources::export::DatasetCut {
        name: &catalog_name,
        main: &store,
        selected: &store,
        commit: snap.commit,
        versions: resources::export::Versions::Current,
    };
    license.check(cut.blocked(
        &resources,
        catalog.as_deref(),
        &mut resources::export::snapshot_coverage(
            &snap,
            None,
            resources::export::GraphSelection::All,
        ),
    )?)?;
    let name = loc
        .file_name()
        .map(|f| f.to_string_lossy().into_owned())
        .unwrap_or_else(|| "db".into());
    let codec = compress.codec(sparkles::codec::Codec::dump_default())?;
    let t = Instant::now();
    let bar = Bar::new(quiet.quiet);
    let p = store.backup_controlled(
        &out,
        &name,
        codec,
        compress.level(),
        compress.threads(),
        &bar.control(),
    )?;
    bar.finish();
    let size = std::fs::metadata(&p).map_or(0, |m| m.len());
    eprintln!(
        "N-Quads archive written to {} ({}, {:.1}s)",
        p.display(),
        sparkles::error::human_bytes(size),
        t.elapsed().as_secs_f64()
    );
    Ok(())
}
