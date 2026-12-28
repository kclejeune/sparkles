//! Explicit command paths for the existing search index operations.

use anyhow::Result;
use clap::{Args, Subcommand};
use sparkles::store::StoreOptions;
use std::path::PathBuf;
#[cfg(feature = "text")]
use std::time::Instant;

use super::{geo_index, vector};
use crate::cli::progress::QuietArg;

#[derive(Subcommand)]
#[allow(clippy::large_enum_variant)]
pub enum IndexCmd {
    /// Manage a local database's full-text index
    Text {
        #[command(subcommand)]
        cmd: TextCmd,
    },
    /// Manage a local database's spatial index (GeoSPARQL)
    Geo {
        #[command(subcommand)]
        cmd: geo_index::GeoCmd,
    },
    /// Manage named vector indexes and their embeddings
    Vector(vector::VectorArgs),
    /// Fetch, install, and list dictionaries for CJK text analyzers
    #[cfg(feature = "text-cjk-dict")]
    Dict(super::text_dict::TextDictArgs),
}

pub fn run(cmd: IndexCmd, opts: StoreOptions) -> Result<()> {
    match cmd {
        IndexCmd::Text { cmd } => run_text(cmd.into(), opts),
        IndexCmd::Geo { cmd } => geo_index::run(cmd.into(), opts),
        IndexCmd::Vector(args) => vector::cli(args, opts),
        #[cfg(feature = "text-cjk-dict")]
        IndexCmd::Dict(args) => super::text_dict::run(args),
    }
}

#[derive(Args)]
#[group(skip)]
pub struct TextIndexArgs {
    #[arg(long)]
    loc: PathBuf,
    #[command(flatten)]
    config: TextConfigArgs,
    /// rebuild even if the index is current
    #[arg(long)]
    rebuild: bool,
    /// print the status as JSON (a database that does not exist is an error)
    ///
    /// Opening recovers index state, which can promote pending text settings.
    #[arg(long)]
    status: bool,
    /// turn full-text search off and delete the index
    #[arg(long)]
    disable: bool,
    #[command(flatten)]
    dicts: TextDictsArg,
    #[command(flatten)]
    quiet: QuietArg,
}

#[derive(Args, Default)]
#[group(skip)]
struct TextConfigArgs {
    /// index only these predicates (default: every predicate)
    #[arg(long)]
    predicate: Vec<String>,
    /// do not index these graphs (IRIs; urn:x-arq:DefaultGraph for the default graph)
    #[arg(long)]
    exclude_graph: Vec<String>,
    /// also index the literals of this language stemmed, for lang: searches (a
    /// primary tag such as en, all, or a tag with an analyzer, as in fr=french-light)
    #[arg(long)]
    language: Vec<String>,
}

#[derive(Args)]
#[group(skip)]
struct TextDictsArg {
    /// the directory of the dictionaries of ja-dict, zh-dict and ko-dict (default
    /// $SPARKLES_TEXT_DICTS, else ./data/text-dicts)
    #[arg(long, value_name = "DIR")]
    text_dicts: Option<PathBuf>,
}

#[derive(Args)]
pub struct TextTarget {
    /// Database directory
    #[arg(long)]
    loc: PathBuf,
    #[command(flatten)]
    dicts: TextDictsArg,
}

#[derive(Args)]
pub struct TextBuildArgs {
    #[command(flatten)]
    target: TextTarget,
    #[command(flatten)]
    config: TextConfigArgs,
    #[command(flatten)]
    quiet: QuietArg,
}

#[derive(Subcommand)]
pub enum TextCmd {
    /// Enable or reconfigure the full-text index, or finish a pending rebuild
    Build(TextBuildArgs),
    /// Force a full-text rebuild using the saved settings
    ///
    /// A missing index is enabled with defaults. Configuration flags have the
    /// same effect as on build.
    Rebuild(TextBuildArgs),
    /// Open the database and print the full-text index status as JSON
    ///
    /// A database that does not exist is an error. Opening recovers index state, which
    /// can promote pending text settings.
    Status(TextTarget),
    /// Remove the full-text index and its saved settings
    Disable(TextTarget),
}

impl From<TextCmd> for TextIndexArgs {
    fn from(cmd: TextCmd) -> Self {
        let rebuild = matches!(&cmd, TextCmd::Rebuild(_));
        let status = matches!(&cmd, TextCmd::Status(_));
        let disable = matches!(&cmd, TextCmd::Disable(_));
        let (target, config, quiet) = match cmd {
            TextCmd::Build(args) | TextCmd::Rebuild(args) => (args.target, args.config, args.quiet),
            TextCmd::Status(target) | TextCmd::Disable(target) => {
                (target, TextConfigArgs::default(), QuietArg::default())
            }
        };
        Self {
            loc: target.loc,
            config,
            rebuild,
            status,
            disable,
            dicts: target.dicts,
            quiet,
        }
    }
}

/// Run the legacy full-text command and its explicit subcommand equivalents.
#[cfg(feature = "text")]
pub fn run_text(args: TextIndexArgs, opts: StoreOptions) -> Result<()> {
    use crate::cli::progress::Bar;
    use sparkles::progress::observed;
    use sparkles::text::{Languages, PredicateSet, TextConfig};

    let TextIndexArgs {
        loc,
        config:
            TextConfigArgs {
                predicate: predicates,
                exclude_graph,
                language: languages,
            },
        rebuild,
        status,
        disable,
        dicts: TextDictsArg { text_dicts },
        quiet,
    } = args;
    let configured = !predicates.is_empty() || !exclude_graph.is_empty() || !languages.is_empty();
    let languages = if disable || status {
        Languages::default()
    } else {
        Languages::from_args(&languages).map_err(anyhow::Error::msg)?
    };
    #[cfg(feature = "text-cjk-dict")]
    if let Some(d) = text_dicts {
        sparkles::text::dict::set_dir(d);
    }
    #[cfg(not(feature = "text-cjk-dict"))]
    let _ = text_dicts;
    let store = crate::cli::common::open_store(&loc, opts)?;
    if disable {
        store.disable_text()?;
        eprintln!("full-text search disabled");
        return Ok(());
    }
    if status {
        let s = store.text_status();
        println!(
            "{}",
            match s {
                Some(s) => serde_json::to_string_pretty(&s)?,
                None => r#"{ "enabled": false }"#.to_string(),
            }
        );
        return Ok(());
    }
    let t = Instant::now();
    let bar = Bar::new(quiet.quiet);
    let sample = || store.text_build_progress();
    let report = |f| {
        bar.measured(
            f,
            sparkles::task::TEXT_INDEX_COUNTED,
            "building the full-text index",
        )
    };
    let s = match store.text_status() {
        Some(_) if !configured && rebuild => observed(|| store.rebuild_text(), sample, report)?,
        Some(s)
            if !configured
                && (s.pending_config.is_some()
                    || matches!(s.state.as_str(), "rebuilding" | "failed")) =>
        {
            // This command completes recovery before dropping the store.
            observed(|| store.rebuild_text(), sample, report)?
        }
        Some(s) if !configured => s,
        _ => {
            let mut cfg = TextConfig::default();
            if !predicates.is_empty() {
                cfg.predicates = PredicateSet::Only(predicates);
            }
            cfg.graphs.exclude = exclude_graph;
            cfg.languages = languages;
            observed(|| store.enable_text(cfg), sample, report)?
        }
    };
    bar.finish();
    let preds = match &s.config.predicates {
        PredicateSet::All => "all predicates".to_string(),
        PredicateSet::Only(v) => format!("{} predicates", v.len()),
    };
    eprintln!(
        "text index: {} docs ({preds}), seq {}, {} in {:.0} ms",
        s.docs,
        s.seq,
        s.state,
        t.elapsed().as_secs_f64() * 1000.0
    );
    Ok(())
}

#[cfg(not(feature = "text"))]
pub fn run_text(_: TextIndexArgs, _: StoreOptions) -> Result<()> {
    eprintln!("built without full-text search (cargo feature \"text\")");
    std::process::exit(2)
}
