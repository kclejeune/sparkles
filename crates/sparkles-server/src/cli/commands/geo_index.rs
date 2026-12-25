//! Build, rebuild or inspect a local spatial index through the dataset's index handle.

use crate::cli::progress::{Bar, QuietArg};
use anyhow::{Context, Result};
use clap::{Args, Subcommand};
use serde_json::Value as J;
use sparkles::progress::observed;
use sparkles::store::StoreOptions;
use std::path::PathBuf;

#[derive(Args)]
#[group(skip)]
pub struct IndexArgs {
    #[arg(long)]
    loc: PathBuf,
    #[command(flatten)]
    config: GeoConfigArgs,
    /// rebuild even if the index is current
    #[arg(long, conflicts_with_all = ["status", "disable"])]
    rebuild: bool,
    /// print the status as JSON (a database that does not exist is an error)
    ///
    /// Opening recovers index state, which can promote pending text settings.
    #[arg(long, conflicts_with = "disable")]
    status: bool,
    /// turn the spatial index off
    #[arg(long)]
    disable: bool,
    #[command(flatten)]
    quiet: QuietArg,
}

#[derive(Args, Default)]
#[group(skip)]
struct GeoConfigArgs {
    /// index the geometry literals of these predicates (default: geo:asWKT,
    /// geo:asGeoJSON, geo:asGML, geo:asKML, geo:hasSerialization)
    #[arg(long)]
    predicate: Vec<String>,
    /// feature → geometry links of the spatial: functions (default:
    /// geo:hasDefaultGeometry, geo:hasGeometry)
    #[arg(long)]
    feature_link: Vec<String>,
    /// do not index these graphs (IRIs; urn:x-arq:DefaultGraph for the default graph)
    #[arg(long)]
    exclude_graph: Vec<String>,
    /// distances on geographic coordinates: geodesic (default) or haversine
    #[arg(long)]
    distance: Option<String>,
    /// also index W3C Basic Geo (wgs84_pos:lat / wgs84_pos:long) pairs as points (the
    /// default of a new index)
    #[arg(long, conflicts_with = "no_wgs84")]
    wgs84: bool,
    /// do not index W3C Basic Geo pairs
    #[arg(long)]
    no_wgs84: bool,
}

#[derive(Args)]
pub struct GeoBuildArgs {
    /// Database directory
    #[arg(long)]
    loc: PathBuf,
    #[command(flatten)]
    config: GeoConfigArgs,
    #[command(flatten)]
    quiet: QuietArg,
}

#[derive(Subcommand)]
pub enum GeoCmd {
    /// Enable, reconfigure, or open the spatial index and report its status
    Build(GeoBuildArgs),
    /// Force a spatial rebuild using the saved settings
    ///
    /// A missing index is enabled with defaults. Configuration flags have the
    /// same effect as on build.
    Rebuild(GeoBuildArgs),
    /// Open the database, wait for the spatial index, and print its status as JSON
    ///
    /// A database that does not exist is an error. Opening recovers index state, which
    /// can promote pending text settings.
    Status {
        /// Database directory
        #[arg(long)]
        loc: PathBuf,
        #[command(flatten)]
        quiet: QuietArg,
    },
    /// Turn the spatial index off and remove its saved settings and index files
    Disable {
        /// Database directory
        #[arg(long)]
        loc: PathBuf,
    },
}

impl From<GeoCmd> for IndexArgs {
    fn from(cmd: GeoCmd) -> Self {
        let rebuild = matches!(&cmd, GeoCmd::Rebuild(_));
        let status = matches!(&cmd, GeoCmd::Status { .. });
        let disable = matches!(&cmd, GeoCmd::Disable { .. });
        let (loc, config, quiet) = match cmd {
            GeoCmd::Build(args) | GeoCmd::Rebuild(args) => (args.loc, args.config, args.quiet),
            GeoCmd::Status { loc, quiet } => (loc, GeoConfigArgs::default(), quiet),
            GeoCmd::Disable { loc } => (loc, GeoConfigArgs::default(), QuietArg::default()),
        };
        Self {
            loc,
            config,
            rebuild,
            status,
            disable,
            quiet,
        }
    }
}

/// Enable the index (with the defaults, if needed), build it and print the status.
/// `--status` waits for the index after opening the store and prints its status as JSON.
pub fn run(a: IndexArgs, opts: StoreOptions) -> Result<()> {
    if !cfg!(feature = "geo") {
        eprintln!("built without GeoSPARQL (cargo feature \"geo\")");
        std::process::exit(2)
    }
    let distance = if a.disable || a.status {
        None
    } else {
        a.config
            .distance
            .map(|d| {
                serde_json::from_value(J::String(d.clone()))
                    .with_context(|| format!("--distance {d}: geodesic or haversine"))
            })
            .transpose()?
    };
    let ds = crate::cli::common::open_dataset(&a.loc, opts)?;
    let geo = ds.indexes().geo();
    if a.disable {
        geo.disable()?;
        eprintln!("spatial index disabled");
        return Ok(());
    }
    // the index is built in memory when the store opens: report it once built
    let bar = Bar::new(a.quiet.quiet);
    let sample = || geo.build_progress();
    let report = |f| {
        bar.measured(
            f,
            sparkles::task::GEO_INDEX_COUNTED,
            "building the spatial index",
        )
    };
    let current = observed(|| geo.wait(), sample, report);
    if a.status {
        println!(
            "{}",
            match current {
                Some(s) => serde_json::to_string_pretty(&s)?,
                None => r#"{ "enabled": false }"#.to_string(),
            }
        );
        return Ok(());
    }
    let t = std::time::Instant::now();
    let configured = !a.config.predicate.is_empty()
        || !a.config.feature_link.is_empty()
        || !a.config.exclude_graph.is_empty()
        || distance.is_some()
        || a.config.wgs84
        || a.config.no_wgs84;
    let s = match current {
        Some(_) if !configured && a.rebuild => observed(|| geo.rebuild(), sample, report)?,
        Some(s) if !configured => s,
        current => {
            let mut cfg = current.map(|s| s.config).unwrap_or_default();
            if !a.config.predicate.is_empty() {
                cfg.predicates = a.config.predicate;
            }
            if !a.config.feature_link.is_empty() {
                cfg.feature_links = a.config.feature_link;
            }
            if !a.config.exclude_graph.is_empty() {
                cfg.graphs.exclude = a.config.exclude_graph;
            }
            if a.config.wgs84 {
                cfg.wgs84 = true;
            }
            if a.config.no_wgs84 {
                cfg.wgs84 = false;
            }
            if let Some(distance) = distance {
                cfg.distance = distance;
            }
            crate::cli::common::prepare_index_base(&ds)?;
            observed(|| geo.enable(cfg), sample, report)?
        }
    };
    bar.finish();
    eprintln!(
        "spatial index: {} rows ({} base, {} overlay, {} tail), {} literals, {} in {:.0} ms",
        s.rows.base + s.rows.overlay + s.rows.tail,
        s.rows.base,
        s.rows.overlay,
        s.rows.tail,
        s.literals,
        s.state,
        t.elapsed().as_secs_f64() * 1000.0
    );
    Ok(())
}
